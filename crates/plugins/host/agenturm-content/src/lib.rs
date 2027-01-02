//! Shared source proof and fenced private-content delivery.
//!
//! Verified local prompt reads and separately authorized private operation
//! details are available on Linux and macOS. The prompt-only surface for D-005:
//! - [`ResolvedSource`] and [`SourceResolver`] for one pinned configured source;
//! - [`list`] / [`list_for_worker`] for bounded exact retained prompt references;
//! - [`reveal_fenced`] / [`reveal_selected_prompt`] for JSON-escaped prompt text;
//! - [`with_verified_prompt`] / [`with_selected_prompt`] for exact fenced proof;
//! - [`PromptReference`], [`PromptSelection`] and [`VerifiedPrompt`] as its data.
//!
//! No approval grant is needed by these prompt reads. Private operation-detail
//! disclosure (`OperationDetailKind`, `bind`, `reveal_operation_fenced`,
//! `with_verified_edit`, MCP and command routes) requires its own source-scoped
//! grant and exact native occurrence proof on both platforms.
#![cfg(any(target_os = "linux", target_os = "macos"))]

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod command_failure;

use agenturm_jsonl_source::{CursorProof, cursor_proof};
use agenturm_kernel::{ExtensionId, ReadSnapshot};
use agenturm_opencode_harness::PromptSourceStamp;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use agenturm_store::bounded_text_preview;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use agenturm_store::{CodexOperationEvidence, CodexOperationSelection};
use agenturm_store::{
    ContentGrantScope, ContentKind, FileIdentity, RegularFile, Store, UserTextEvidence,
    bounded_local_prompt,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

mod assistant_text;
mod opencode_assistant;
pub use assistant_text::{
    AssistantReplyBounds, AssistantReplyFinality, AssistantReplySelection, AssistantTextProvider,
    ProvenAssistantReply, ProvenAssistantReplyExcerpt, ProvenAssistantReplyWithBounds,
};
pub use opencode_assistant::OpenCodeAssistantText;
const APPROVAL_REQUIRED_SUFFIX: &str = " preview requires approval for the current source";
/// Clear refusal for a provider that has not registered the optional
/// assistant-text capability.
pub const ASSISTANT_TEXT_UNSUPPORTED: &str = "Assistant reply preview requires an optional assistant-text capability for this content provider";
const ASSISTANT_SOURCE_CHANGED: &str =
    "Assistant reply source changed or no longer matches its verified binding";
const ASSISTANT_UNAVAILABLE: &str =
    "The selected assistant reply is unavailable in the current source";
/// Specific surfaced limitation when a provider cannot prove a reply within
/// its exact proof byte bound. Carries no private body or identifiers.
pub const ASSISTANT_TEXT_PROOF_LIMIT: &str = "The selected assistant reply is unavailable: the full reply exceeds the 256 KiB exact proof limit";
const MAX_ASSISTANT_TEXT_BYTES: usize = 8 * 1024;
/// Upper bound accepted from a provider for a verified ending excerpt.
const MAX_ASSISTANT_ENDING_EXCERPT_BYTES: usize = 64 * 1024;

/// Whether a content proof error reports the existing source content approval grant is missing.
pub fn requires_content_approval(error: &str) -> bool {
    error.ends_with(APPROVAL_REQUIRED_SUFFIX)
}

/// Whether an assistant-reply error reports that no capability was registered.
pub fn assistant_text_unsupported(error: &str) -> bool {
    error == ASSISTANT_TEXT_UNSUPPORTED
}

/// Whether an assistant-reply read failed because the selected reference is
/// not a provable visible final response in the current source.
pub fn assistant_text_unavailable(error: &str) -> bool {
    error == ASSISTANT_UNAVAILABLE
}

const PI_PLUGIN_ID: &str = "example.rust-pi-harness";
const CODEX_PLUGIN_ID: &str = "example.rust-codex-harness";
const CLAUDE_PLUGIN_ID: &str = "example.rust-claude-harness";
const KIRO_PLUGIN_ID: &str = "example.rust-kiro-harness";
const OPENCODE_PLUGIN_ID: &str = "example.rust-opencode-harness";
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub enum OperationDetailKind {
    Mcp,
    PiMcp,
    Edit,
    Command,
}
/// Broker-owned resolved source inputs. Clients never supply these paths.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedSource {
    pub source_id: String,
    pub plugin_id: String,
    pub plugin_host: PathBuf,
    pub adapter: PathBuf,
    pub artifact_sha256: Option<String>,
    pub features: Option<Vec<String>>,
    pub source_root: PathBuf,
}
pub type SourceResolver<'a> = dyn Fn(&ExtensionId) -> Result<ResolvedSource, String> + 'a;
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptReference {
    pub event_id: String,
    pub revision: u32,
    pub turn_id: String,
    pub observed_at_unix_ns: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<ReadSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_identity: Option<String>,
}

pub struct PromptSelection<'a> {
    pub session_id: Option<&'a str>,
    pub worker_id: Option<&'a str>,
    pub event_id: &'a str,
    pub revision: u32,
    pub snapshot_id: Option<ReadSnapshot>,
    pub history_identity: Option<&'a str>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedPrompt {
    pub text: String,
    pub session_id: String,
    pub worker_id: Option<String>,
    pub turn_id: String,
    pub observed_at_unix_ns: u64,
    pub source_binding: [u8; 32],
}

/// Proof-eligible metadata for one retained assistant message. Bodies are
/// never included in metadata and require the separate assistant grant.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistantReference {
    pub event_id: String,
    pub revision: u32,
    pub turn_id: String,
    pub observed_at_unix_ns: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<ReadSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_identity: Option<String>,
}

/// Exact locally selected assistant reply coordinates. All components are
/// rechecked before any body is disclosed.
pub struct AssistantSelection<'a> {
    pub session_id: &'a str,
    pub worker_id: Option<&'a str>,
    pub turn_id: &'a str,
    pub event_id: &'a str,
    pub revision: u32,
    pub snapshot_id: Option<ReadSnapshot>,
    pub history_identity: Option<&'a str>,
}

/// One assistant reply proved from the current source under its own grant.
/// The body is transient and never serialized into logs, telemetry, exports or
/// generic copy. Accessors keep struct literals from accidentally exposing it
/// through generic debug formatting.
pub struct VerifiedAssistantReply {
    text: String,
    session_id: String,
    worker_id: Option<String>,
    turn_id: String,
    event_id: String,
    revision: u32,
    observed_at_unix_ns: u64,
    finality: AssistantReplyFinality,
    truncated: bool,
    full_bytes: usize,
    excerpt_bytes: usize,
    beginning_bytes: usize,
    ending_bytes: usize,
    omitted_bytes: usize,
    content_limit_bytes: usize,
    provider_limit_bytes: Option<usize>,
    grant_binding: [u8; 32],
    source_fingerprint: [u8; 32],
}

impl VerifiedAssistantReply {
    /// Verified reply excerpt text. For a truncated reply the text starts with
    /// an explicit `[Truncated excerpt: ...]` notice, followed by the verified
    /// beginning and (when available) an explicit omission marker and the
    /// verified ending. The complete payload fits the 8 KiB content bound.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether `text()` is incomplete relative to the full visible reply.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Exact UTF-8 byte length of the full visible reply when known.
    pub fn full_bytes(&self) -> usize {
        self.full_bytes
    }

    /// Bytes of the verified reply excerpt included in `text()` (beginning
    /// plus ending), excluding notices and omission markers.
    pub fn excerpt_bytes(&self) -> usize {
        self.excerpt_bytes
    }

    /// Bytes of the verified beginning included in `text()`.
    pub fn beginning_bytes(&self) -> usize {
        self.beginning_bytes
    }

    /// Bytes of the verified ending included in `text()`; zero when the
    /// provider could not prove an ending or the reply is complete.
    pub fn ending_bytes(&self) -> usize {
        self.ending_bytes
    }

    /// Full-reply bytes not present in `text()`. Always non-zero when
    /// `truncated()` is true and no excerpt bytes are omitted.
    pub fn omitted_bytes(&self) -> usize {
        self.omitted_bytes
    }

    /// Content-layer byte bound for delivered reply text (8 KiB).
    pub fn content_limit_bytes(&self) -> usize {
        self.content_limit_bytes
    }

    /// Provider-side returned-text byte bound when the provider reported one.
    pub fn provider_limit_bytes(&self) -> Option<usize> {
        self.provider_limit_bytes
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn worker_id(&self) -> Option<&str> {
        self.worker_id.as_deref()
    }

    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }

    pub fn event_id(&self) -> &str {
        &self.event_id
    }

    pub fn revision(&self) -> u32 {
        self.revision
    }

    pub fn observed_at_unix_ns(&self) -> u64 {
        self.observed_at_unix_ns
    }

    pub fn finality(&self) -> AssistantReplyFinality {
        self.finality
    }

    pub fn grant_binding(&self) -> [u8; 32] {
        self.grant_binding
    }

    pub fn source_fingerprint(&self) -> [u8; 32] {
        self.source_fingerprint
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub struct VerifiedEdit {
    pub changes: Vec<EditChange>,
    /// Provider-specific evidence is never coerced into Codex add/update/delete
    /// diffs. The optional field preserves the existing Codex proof shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_detail: Option<ProviderEditDetail>,
    pub turn_id: String,
    pub observed_at_unix_ns: u64,
    pub grant_binding: [u8; 32],
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "provider",
    content = "detail",
    rename_all = "snake_case",
    deny_unknown_fields
)]
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub enum ProviderEditDetail {
    Pi(PiEditDetail),
    Claude(ClaudeEditDetail),
    OpenCode(OpenCodeEditDetail),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub struct VerifiedCommand {
    pub recorded_invocation: RecordedInvocation,
    pub turn_id: String,
    pub observed_at_unix_ns: u64,
    pub grant_binding: [u8; 32],
}

/// Native strings and argument vectors retain their original representation.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub enum RecordedInvocation {
    Text(String),
    Argv(Vec<String>),
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl RecordedInvocation {
    pub fn searchable_text(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Text(text) => std::borrow::Cow::Borrowed(text),
            Self::Argv(args) => std::borrow::Cow::Owned(args.join(" ")),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl VerifiedEdit {
    /// Compare recorded paths literally, including the destination of a move.
    pub fn contains_path(&self, path: &str) -> bool {
        match &self.provider_detail {
            Some(ProviderEditDetail::Pi(detail)) => detail.path == path,
            Some(ProviderEditDetail::Claude(detail)) => detail.file_path == path,
            Some(ProviderEditDetail::OpenCode(detail)) => {
                !detail.truncated && detail.files.iter().any(|file| file == path)
            }
            None => self.changes.iter().any(|change| {
                change.path == path || change.edit.move_path.as_deref() == Some(path)
            }),
        }
    }

    /// Deliver the verified edit using the private terminal preview format.
    pub fn write_terminal(&self, output: &mut dyn Write) -> Result<(), String> {
        let display = match &self.provider_detail {
            Some(ProviderEditDetail::Pi(detail)) => detail.display(),
            Some(ProviderEditDetail::Claude(detail)) => detail.display(),
            Some(ProviderEditDetail::OpenCode(detail)) => detail.display(),
            None => display_edit_changes(&self.changes),
        };
        let mut text =
            serde_json::to_string(&display).map_err(|_| "Cannot encode the verified file edit")?;
        text.push('\n');
        write_output(output, text.as_bytes())
    }
}
/// Typed prompt-source contract implemented by a registered content provider.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContentProviderContract {
    Pi,
    Codex,
    Claude,
    Kiro,
    OpenCode,
    Generic,
}

type Harness = ContentProviderContract;

impl ContentProviderContract {
    fn content_kind(self) -> ContentKind {
        match self {
            Self::Pi => ContentKind::PiUserText,
            Self::Codex => ContentKind::CodexUserText,
            Self::Claude => ContentKind::ClaudeUserText,
            Self::Kiro => ContentKind::KiroUserText,
            Self::OpenCode => ContentKind::OpenCodeUserText,
            Self::Generic => ContentKind::GenericUserText,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Pi => "Pi",
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
            Self::Kiro => "Kiro",
            Self::OpenCode => "OpenCode",
            Self::Generic => "Configured source",
        }
    }

    fn fingerprint_domain(self) -> &'static [u8] {
        match self {
            Self::Pi => b"agenturm.pi-user-text-preview/1",
            Self::Codex => b"agenturm.codex-user-text-preview/1",
            Self::Claude => b"agenturm.claude-user-text-preview/1",
            Self::Kiro => b"agenturm.kiro-user-text-preview/1",
            Self::OpenCode => b"agenturm.opencode-user-text-preview/1",
            Self::Generic => b"agenturm.generic-user-text-preview/1",
        }
    }

    /// Assistant text is currently a separate opt-in capability on the
    /// OpenCode content contract. Other native runtimes remain deferred and
    /// fail closed until they define their own grant scope/domain.
    fn assistant_access(self) -> Option<(ContentKind, &'static [u8])> {
        match self {
            Self::OpenCode => Some((
                ContentKind::OpenCodeAssistantText,
                b"agenturm.opencode-assistant-text-preview/1",
            )),
            // Generic configured sources exercise the registered synthetic
            // adapter contract without adding another native runtime.
            Self::Generic => Some((
                ContentKind::OpenCodeAssistantText,
                b"agenturm.generic-assistant-text-preview/1",
            )),
            Self::Pi | Self::Codex | Self::Claude | Self::Kiro => None,
        }
    }
}

/// One provider plugin ID bound to an explicit prompt-content contract with
/// an optional separately negotiated assistant-text capability.
#[derive(Clone)]
pub struct ContentProviderDescriptor {
    plugin_id: ExtensionId,
    contract: ContentProviderContract,
    assistant_text: Option<Arc<dyn AssistantTextProvider>>,
}

impl fmt::Debug for ContentProviderDescriptor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ContentProviderDescriptor")
            .field("plugin_id", &self.plugin_id)
            .field("contract", &self.contract)
            .field("assistant_text", &self.assistant_text.is_some())
            .finish()
    }
}

impl PartialEq for ContentProviderDescriptor {
    fn eq(&self, other: &Self) -> bool {
        self.plugin_id == other.plugin_id && self.contract == other.contract
    }
}

impl Eq for ContentProviderDescriptor {}

impl ContentProviderDescriptor {
    pub fn new(plugin_id: ExtensionId, contract: ContentProviderContract) -> Self {
        Self {
            plugin_id,
            contract,
            assistant_text: None,
        }
    }

    /// Attaches the optional provider-owned assistant-text capability without
    /// changing registration or prompt-only behavior.
    pub fn with_assistant_text(mut self, provider: Arc<dyn AssistantTextProvider>) -> Self {
        self.assistant_text = Some(provider);
        self
    }

    pub fn plugin_id(&self) -> &ExtensionId {
        &self.plugin_id
    }

    pub fn contract(&self) -> ContentProviderContract {
        self.contract
    }

    pub fn assistant_text_provider(&self) -> Option<Arc<dyn AssistantTextProvider>> {
        self.assistant_text.clone()
    }

    pub fn supports_assistant_text(&self) -> bool {
        self.assistant_text.is_some()
    }
}

/// Typed lookup of configured provider plugin IDs to their content contracts.
#[derive(Clone, Debug)]
pub struct ContentProviderRegistry {
    providers: BTreeMap<ExtensionId, ContentProviderDescriptor>,
}

impl Default for ContentProviderRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ContentProviderRegistry {
    pub fn new() -> Self {
        Self {
            providers: BTreeMap::new(),
        }
    }

    pub fn bundled() -> Self {
        let mut registry = Self::new();
        for (plugin_id, contract) in [
            (PI_PLUGIN_ID, ContentProviderContract::Pi),
            (CODEX_PLUGIN_ID, ContentProviderContract::Codex),
            (CLAUDE_PLUGIN_ID, ContentProviderContract::Claude),
            (KIRO_PLUGIN_ID, ContentProviderContract::Kiro),
            (OPENCODE_PLUGIN_ID, ContentProviderContract::OpenCode),
        ] {
            let plugin_id =
                ExtensionId::parse(plugin_id).expect("bundled content provider ID is valid");
            let descriptor = ContentProviderDescriptor::new(plugin_id, contract);
            let descriptor = match bundled_assistant_text_provider(descriptor.plugin_id()) {
                Some(provider) => descriptor.with_assistant_text(provider),
                None => descriptor,
            };
            registry
                .register(descriptor)
                .expect("bundled content provider IDs are unique");
        }
        registry
    }

    pub fn register(&mut self, descriptor: ContentProviderDescriptor) -> Result<(), String> {
        if self.providers.contains_key(descriptor.plugin_id()) {
            return Err(format!(
                "Content provider plugin ID is already registered: {}",
                descriptor.plugin_id().as_str()
            ));
        }
        self.providers
            .insert(descriptor.plugin_id().clone(), descriptor);
        Ok(())
    }

    /// Completes an already-registered bundled descriptor with the optional
    /// assistant-text provider. Old plugins stay registered without one and
    /// fail closed when assistant replies are requested.
    pub fn attach_assistant_text(
        &mut self,
        plugin_id: &str,
        provider: Arc<dyn AssistantTextProvider>,
    ) -> Result<(), String> {
        let plugin_id =
            ExtensionId::parse(plugin_id).map_err(|_| "invalid content provider plugin ID")?;
        let descriptor = self.providers.get_mut(&plugin_id).ok_or_else(|| {
            format!(
                "Content provider plugin is not registered: {}",
                plugin_id.as_str()
            )
        })?;
        descriptor.assistant_text = Some(provider);
        Ok(())
    }

    pub fn provider(&self, plugin_id: &str) -> Option<ContentProviderDescriptor> {
        let plugin_id = ExtensionId::parse(plugin_id).ok()?;
        self.providers.get(&plugin_id).cloned()
    }
}

/// Bundled descriptor completion hook for the provider-owned native assistant
/// reply proof. Until the native OpenCode assistant provider is linked here,
/// bundled descriptors carry no assistant-text capability and fail closed.
fn bundled_assistant_text_provider(
    plugin_id: &ExtensionId,
) -> Option<Arc<dyn AssistantTextProvider>> {
    (plugin_id.as_str() == OPENCODE_PLUGIN_ID)
        .then(|| Arc::new(crate::OpenCodeAssistantText) as Arc<dyn AssistantTextProvider>)
}

const MAX_PREFIX: u64 = 64 * 1024 * 1024;
// Codex session metadata carries base instructions and is often larger than
// an individual revealable row. Match the bounded native metadata reader.
const MAX_HEADER: usize = 256 * 1024;
const MAX_ROW: usize = 8 * 1024;
const MAX_TEXT_BYTES: usize = 2 * 1024;
/// Per-string bound for revealed Claude edit detail, matching the shared
/// user-text preview limit.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const MAX_EDIT_TEXT_BYTES: usize = MAX_TEXT_BYTES;
/// The Claude adapter withholds translation of any message whose block
/// count exceeds this budget, so a larger tool_use index cannot exist.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const MAX_CLAUDE_BLOCKS: usize = 128;
const SOURCE_CHANGED: &str = "Prompt source changed or no longer matches the committed checkpoint";
const NO_EVIDENCE: &str = "selected revision is unavailable in the current source commit";

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct OperationDefinition {
    grant: ContentKind,
    fingerprint_domain: &'static [u8],
    event_suffix: &'static str,
    native_kind: &'static str,
    description: &'static str,
    unavailable: &'static str,
    /// Harness label used for approval-facing messages.
    label: &'static str,
}

/// The exact per-harness contract for one operation-detail kind. Each
/// harness pins its own grant kind, fingerprint domain, and native row
/// shape; unsupported combinations deny with an explicit message instead
/// of borrowing another harness's evidence.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn operation_definition(
    harness: Harness,
    kind: OperationDetailKind,
) -> Result<OperationDefinition, String> {
    match (harness, kind) {
        (Harness::Codex, OperationDetailKind::Mcp) => Ok(OperationDefinition {
            grant: ContentKind::CodexMcpPayload,
            fingerprint_domain: b"agenturm.codex-mcp-payload/1",
            event_suffix: ":mcp-call",
            native_kind: "McpToolCall",
            description: "MCP payload",
            unavailable: "The selected MCP operation has no verified payload",
            label: "Codex",
        }),
        (Harness::Pi, OperationDetailKind::PiMcp) => Ok(OperationDefinition {
            grant: ContentKind::PiMcpDetail,
            fingerprint_domain: b"agenturm.pi-mcp-payload/1",
            event_suffix: ":tool-",
            native_kind: "toolCall",
            description: "MCP payload",
            unavailable: "The selected Pi MCP operation has no verified payload",
            label: "Pi",
        }),
        (Harness::Codex, OperationDetailKind::Edit) => Ok(OperationDefinition {
            grant: ContentKind::CodexEditDetail,
            fingerprint_domain: b"agenturm.codex-edit-detail/1",
            event_suffix: ":file-edit",
            native_kind: "FileChange",
            description: "file edit",
            unavailable: "The selected file edit has no verified detail",
            label: "Codex",
        }),
        (Harness::Codex, OperationDetailKind::Command) => Ok(OperationDefinition {
            grant: ContentKind::CodexCommandDetail,
            fingerprint_domain: b"agenturm.codex-command-detail/1",
            event_suffix: ":tool",
            native_kind: "CommandExecution",
            description: "recorded command invocation",
            unavailable: "The selected command has no verified invocation",
            label: "Codex",
        }),
        (Harness::Pi, OperationDetailKind::Edit) => Ok(OperationDefinition {
            grant: ContentKind::PiEditDetail,
            fingerprint_domain: b"agenturm.pi-edit-detail/1",
            event_suffix: ":file-change-",
            native_kind: "toolCall",
            description: "file edit",
            unavailable: "The selected Pi file edit has no verified detail",
            label: "Pi",
        }),
        (Harness::Claude, OperationDetailKind::Edit) => Ok(OperationDefinition {
            grant: ContentKind::ClaudeEditDetail,
            fingerprint_domain: b"agenturm.claude-edit-detail/1",
            event_suffix: ":file-edit-",
            native_kind: "tool_use",
            description: "file edit",
            unavailable: "The selected Claude file edit has no verified detail",
            label: "Claude Code",
        }),
        (Harness::Claude, OperationDetailKind::Mcp) => Ok(OperationDefinition {
            grant: ContentKind::ClaudeMcpPayload,
            fingerprint_domain: b"agenturm.claude-mcp-payload/1",
            event_suffix: ":mcp-use-",
            native_kind: "tool_use",
            description: "MCP payload",
            unavailable: "The selected Claude MCP operation has no verified payload",
            label: "Claude Code",
        }),
        (Harness::Claude, OperationDetailKind::Command) => {
            Err("Command detail preview requires a supported pinned Codex source".into())
        }
        (Harness::OpenCode, OperationDetailKind::Edit) => Ok(OperationDefinition {
            grant: ContentKind::OpenCodeEditDetail,
            fingerprint_domain: b"agenturm.opencode-edit-detail/1",
            event_suffix: ":file-change",
            native_kind: "patch",
            description: "file edit",
            unavailable: "The selected OpenCode file change has no verified detail",
            label: "OpenCode",
        }),
        (Harness::OpenCode, OperationDetailKind::Mcp) => {
            Err("MCP payload preview requires a supported pinned Codex source".into())
        }
        (Harness::OpenCode, OperationDetailKind::Command) => {
            Err("Command detail preview requires a supported pinned Codex source".into())
        }
        _ => Err(
            "Operation details require a supported pinned Pi, Codex, Claude, or OpenCode source"
                .into(),
        ),
    }
}

pub fn list(
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    session_id: &str,
) -> Result<Vec<PromptReference>, String> {
    let registry = ContentProviderRegistry::bundled();
    list_with_registry(&registry, store, resolver, source_id, session_id)
}

pub fn list_with_registry(
    registry: &ContentProviderRegistry,
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    session_id: &str,
) -> Result<Vec<PromptReference>, String> {
    list_for_worker_with_registry(registry, store, resolver, source_id, session_id, None)
}

pub fn list_for_worker(
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    session_id: &str,
    worker_id: Option<&str>,
) -> Result<Vec<PromptReference>, String> {
    let registry = ContentProviderRegistry::bundled();
    list_for_worker_with_registry(&registry, store, resolver, source_id, session_id, worker_id)
}

pub fn list_for_worker_with_registry(
    registry: &ContentProviderRegistry,
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    session_id: &str,
    worker_id: Option<&str>,
) -> Result<Vec<PromptReference>, String> {
    list_for_worker_with_registry_cancellable(
        registry, store, resolver, source_id, session_id, worker_id, None,
    )
}

pub fn list_for_worker_with_registry_cancellable(
    registry: &ContentProviderRegistry,
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    session_id: &str,
    worker_id: Option<&str>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<PromptReference>, String> {
    if !valid_id(session_id) {
        return Err("invalid selected session ID".into());
    }
    if worker_id.is_some_and(|id| !valid_id(id)) {
        return Err("invalid selected worker ID".into());
    }
    check_cancel(cancel)?;
    store
        .with_local_prompt_snapshot(|store| {
            check_cancel(cancel)?;
            let mut source = BoundSource::open(registry, resolver, source_id)?;
            check_cancel(cancel)?;
            let evidence = store
                .current_user_text_references(&source.scope, session_id, worker_id)
                .map_err(|error| error.to_string())?;
            check_cancel(cancel)?;
            let Some((_, first)) = evidence.first() else {
                return Ok(Vec::new());
            };
            let texts = source.prove_cancellable(&evidence, false, cancel)?;
            check_cancel(cancel)?;
            let identity = store
                .history_identity()
                .map_err(|error| error.to_string())?;

            let mut references = Vec::new();
            for (event_id, evidence) in &evidence {
                check_cancel(cancel)?;
                if evidence.cursor != first.cursor {
                    return Err(SOURCE_CHANGED.into());
                }
                // A recorded row can still be ineligible when its exact
                // native occurrence cannot be proved.
                if texts.contains_key(event_id) {
                    references.push(PromptReference {
                        event_id: event_id.clone(),
                        revision: evidence.revision,
                        turn_id: evidence.turn_id.clone(),
                        observed_at_unix_ns: evidence.observed_at_unix_ns,
                        snapshot_id: Some(evidence.snapshot_id),
                        history_identity: Some(identity.clone()),
                    });
                }
            }
            check_cancel(cancel)?;
            let fresh = source.recheck(registry, resolver, source_id)?;
            if fresh.scope != source.scope {
                return Err(SOURCE_CHANGED.into());
            }
            source.verify_additional_checkpoint()?;
            check_cancel(cancel)?;
            Ok(references)
        })
        .map_err(|error| error.to_string())?
}

/// Lists bounded chronological assistant-message metadata through the bundled
/// content provider registry. Metadata never carries message bodies and does
/// not require an assistant disclosure grant.
pub fn list_assistant_references(
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    session_id: &str,
    worker_id: Option<&str>,
) -> Result<Vec<AssistantReference>, String> {
    let registry = ContentProviderRegistry::bundled();
    list_assistant_references_with_registry(
        &registry, store, resolver, source_id, session_id, worker_id,
    )
}

pub fn list_assistant_references_with_registry(
    registry: &ContentProviderRegistry,
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    session_id: &str,
    worker_id: Option<&str>,
) -> Result<Vec<AssistantReference>, String> {
    list_assistant_references_with_registry_cancellable(
        registry, store, resolver, source_id, session_id, worker_id, None,
    )
}

pub fn list_assistant_references_with_registry_cancellable(
    registry: &ContentProviderRegistry,
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    session_id: &str,
    worker_id: Option<&str>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<AssistantReference>, String> {
    if !valid_id(session_id) {
        return Err("invalid selected session ID".into());
    }
    if worker_id.is_some_and(|id| !valid_id(id)) {
        return Err("invalid selected worker ID".into());
    }
    check_cancel(cancel)?;
    store
        .with_local_prompt_snapshot(|store| {
            check_cancel(cancel)?;
            let source = AssistantSource::open(registry, resolver, source_id)?;
            check_cancel(cancel)?;
            let evidence = store
                .current_assistant_text_references(source.bound.scope(), session_id, worker_id)
                .map_err(|error| error.to_string())?;
            check_cancel(cancel)?;
            let Some((_, first)) = evidence.first() else {
                return Ok(Vec::new());
            };
            if evidence.iter().any(|(_, row)| {
                row.cursor != first.cursor
                    || row.session_id != first.session_id
                    || row.turn_id.is_empty()
            }) {
                return Err(SOURCE_CHANGED.into());
            }
            let identity = store
                .history_identity()
                .map_err(|error| error.to_string())?;
            let references = evidence
                .into_iter()
                .map(|(event_id, row)| AssistantReference {
                    event_id,
                    revision: row.revision,
                    turn_id: row.turn_id,
                    observed_at_unix_ns: row.observed_at_unix_ns,
                    snapshot_id: Some(row.snapshot_id),
                    history_identity: Some(identity.clone()),
                })
                .collect();
            let fresh = source.recheck(registry, resolver, source_id)?;
            check_cancel(cancel)?;
            if fresh.bound.scope != source.bound.scope {
                return Err(SOURCE_CHANGED.into());
            }
            Ok(references)
        })
        .map_err(|error| error.to_string())?
}

/// Computes the exact assistant-text grant scope after negotiating the
/// optional provider capability. Never proves or returns a body.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn bind_assistant(
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
) -> Result<BoundSource, String> {
    let registry = ContentProviderRegistry::bundled();
    bind_assistant_with_registry(&registry, resolver, source_id)
}

pub fn bind_assistant_with_registry(
    registry: &ContentProviderRegistry,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
) -> Result<BoundSource, String> {
    let (bound, _) = BoundSource::open_assistant(registry, resolver, source_id)?;
    Ok(bound)
}

struct BoundedAssistantText {
    text: String,
    truncated: bool,
    full_bytes: usize,
    excerpt_bytes: usize,
    beginning_bytes: usize,
    ending_bytes: usize,
    omitted_bytes: usize,
    provider_limit_bytes: Option<usize>,
}

fn truncate_to_char_boundary(text: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn suffix_to_char_boundary(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

fn kib(bytes: usize) -> String {
    if bytes.is_multiple_of(1024) {
        format!("{} KiB", bytes / 1024)
    } else {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    }
}

fn assistant_truncation_notice(
    full_bytes: usize,
    provider_truncated: bool,
    provider_limit_bytes: Option<usize>,
    ending_available: bool,
) -> String {
    let full = kib(full_bytes);
    let content_limit = kib(MAX_ASSISTANT_TEXT_BYTES);
    let shape = if ending_available {
        "showing verified beginning and ending; the middle is omitted"
    } else {
        "showing the verified beginning only; the ending is unavailable"
    };
    let limits = match (provider_truncated, provider_limit_bytes) {
        (true, Some(limit)) => format!(
            "full reply exceeds the {} source limit (preview limit {content_limit})",
            kib(limit)
        ),
        (true, None) => {
            format!("full reply exceeds the source proof limit (preview limit {content_limit})")
        }
        (false, Some(limit)) => {
            format!("preview limit {content_limit}, source limit {}", kib(limit))
        }
        (false, None) => format!("preview limit {content_limit}"),
    };
    format!(
        "[Truncated excerpt: {shape}. {full} full reply; {limits}. Open Work log for the recorded source record.]"
    )
}

fn assistant_omission_marker(omitted_bytes: usize) -> String {
    format!(
        "[... omission: {} ({} bytes) omitted between beginning and ending ...]",
        kib(omitted_bytes),
        omitted_bytes
    )
}

/// Keep the delivered verified text within the content byte limit. Complete
/// replies pass through unchanged. Larger replies carry an explicit
/// `[Truncated excerpt: ...]` notice, a verified UTF-8-safe beginning and
/// ending (when the provider proves one), and an explicit omission marker for
/// the missing middle. A truncated reply is never labelled complete.
fn bounded_assistant_text(
    text: String,
    bounds: AssistantReplyBounds,
    ending: Option<String>,
) -> Result<BoundedAssistantText, String> {
    let ending = ending.filter(|value| !value.is_empty());
    if ending
        .as_ref()
        .is_some_and(|value| value.len() > MAX_ASSISTANT_ENDING_EXCERPT_BYTES)
    {
        return Err(ASSISTANT_UNAVAILABLE.into());
    }
    let ending_len = ending.as_ref().map_or(0, String::len);
    let full_bytes = bounds.full_bytes.max(text.len()).max(ending_len);
    let provider_truncated = bounds.truncated || full_bytes > text.len();
    if !provider_truncated && text.len() <= MAX_ASSISTANT_TEXT_BYTES {
        let len = text.len();
        return Ok(BoundedAssistantText {
            text,
            truncated: false,
            full_bytes: len,
            excerpt_bytes: len,
            beginning_bytes: len,
            ending_bytes: 0,
            omitted_bytes: 0,
            provider_limit_bytes: bounds.provider_limit_bytes,
        });
    }
    let full_text_available = text.len() == full_bytes;
    let ending_source: Option<&str> = if provider_truncated {
        ending
            .as_deref()
            .or(full_text_available.then_some(text.as_str()))
    } else {
        Some(text.as_str())
    };
    if let Some(ending_window) = ending_source {
        let notice = assistant_truncation_notice(
            full_bytes,
            provider_truncated,
            bounds.provider_limit_bytes,
            true,
        );
        const MARKER_RESERVE: usize = 128;
        let overhead = notice
            .len()
            .saturating_add(6)
            .saturating_add(MARKER_RESERVE);
        if let Some(budget) = MAX_ASSISTANT_TEXT_BYTES.checked_sub(overhead)
            && budget >= 4
        {
            let half = budget / 2;
            let mut ending_part = suffix_to_char_boundary(ending_window, half).to_owned();
            let mut begin_budget = budget.saturating_sub(ending_part.len());
            let mut beginning_part = truncate_to_char_boundary(&text, begin_budget).to_owned();
            // Use any leftover space (for example when one window is short)
            // for the ending first, then the beginning.
            let leftover = budget.saturating_sub(beginning_part.len() + ending_part.len());
            if leftover > 0 && ending_window.len() > ending_part.len() {
                ending_part = suffix_to_char_boundary(
                    ending_window,
                    ending_part.len().saturating_add(leftover),
                )
                .to_owned();
            }
            begin_budget = budget.saturating_sub(ending_part.len());
            if begin_budget > beginning_part.len() {
                beginning_part = truncate_to_char_boundary(&text, begin_budget).to_owned();
            }
            let shown = beginning_part.len() + ending_part.len();
            if shown < full_bytes && !beginning_part.is_empty() && !ending_part.is_empty() {
                let mut omitted = full_bytes - shown;
                let mut marker = assistant_omission_marker(omitted);
                let mut assembled =
                    format!("{notice}\n\n{beginning_part}\n\n{marker}\n\n{ending_part}");
                // The fixed marker reserve is generous; if a pathological
                // byte count still overflows, shrink the ending safely.
                while assembled.len() > MAX_ASSISTANT_TEXT_BYTES && !ending_part.is_empty() {
                    let overflow = assembled.len() - MAX_ASSISTANT_TEXT_BYTES;
                    let next_len = ending_part.len().saturating_sub(overflow.max(1));
                    let next = suffix_to_char_boundary(&ending_part, next_len).to_owned();
                    if next.len() == ending_part.len() {
                        break;
                    }
                    ending_part = next;
                    let shown = beginning_part.len() + ending_part.len();
                    if shown >= full_bytes {
                        break;
                    }
                    omitted = full_bytes - shown;
                    marker = assistant_omission_marker(omitted);
                    assembled =
                        format!("{notice}\n\n{beginning_part}\n\n{marker}\n\n{ending_part}");
                }
                if assembled.len() <= MAX_ASSISTANT_TEXT_BYTES && omitted > 0 {
                    let excerpt_bytes = beginning_part.len() + ending_part.len();
                    return Ok(BoundedAssistantText {
                        text: assembled,
                        truncated: true,
                        full_bytes,
                        excerpt_bytes,
                        beginning_bytes: beginning_part.len(),
                        ending_bytes: ending_part.len(),
                        omitted_bytes: omitted,
                        provider_limit_bytes: bounds.provider_limit_bytes,
                    });
                }
            }
        }
    }
    // Provider could not prove an ending (legacy prefix-only provider), or the
    // windows could not form a valid disjoint excerpt. Keep the verified
    // beginning and state the ending limitation explicitly.
    let notice = assistant_truncation_notice(
        full_bytes,
        provider_truncated,
        bounds.provider_limit_bytes,
        false,
    );
    let allowed = MAX_ASSISTANT_TEXT_BYTES
        .checked_sub(notice.len() + 2)
        .ok_or_else(|| ASSISTANT_UNAVAILABLE.to_owned())?;
    let prefix = truncate_to_char_boundary(&text, allowed).to_owned();
    if prefix.is_empty() || notice.len() + 2 + prefix.len() > MAX_ASSISTANT_TEXT_BYTES {
        return Err(ASSISTANT_UNAVAILABLE.into());
    }
    let excerpt_bytes = prefix.len();
    Ok(BoundedAssistantText {
        text: format!("{notice}\n\n{prefix}"),
        truncated: true,
        full_bytes,
        excerpt_bytes,
        beginning_bytes: excerpt_bytes,
        ending_bytes: 0,
        omitted_bytes: full_bytes.saturating_sub(excerpt_bytes),
        provider_limit_bytes: bounds.provider_limit_bytes,
    })
}

/// Proves and consumes one exact assistant reply under the current assistant
/// grant. The proof, grant, store evidence and source binding are rechecked
/// inside the content fence immediately before `consume` sees the body.
#[allow(clippy::too_many_arguments)]
pub fn with_selected_assistant_reply_with_registry_cancellable<T>(
    registry: &ContentProviderRegistry,
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: AssistantSelection<'_>,
    cancel: Option<&AtomicBool>,
    consume: impl FnOnce(&VerifiedAssistantReply) -> T,
) -> Result<T, String> {
    check_cancel(cancel)?;
    let AssistantSelection {
        session_id,
        worker_id,
        turn_id,
        event_id,
        revision,
        snapshot_id,
        history_identity,
    } = selection;
    if event_id.is_empty() || event_id.len() > 256 {
        return Err("invalid assistant reply event ID".into());
    }
    if !valid_id(session_id) {
        return Err("invalid selected session ID".into());
    }
    if worker_id.is_some_and(|id| !valid_id(id)) {
        return Err("invalid selected worker ID".into());
    }
    if !valid_id(turn_id) {
        return Err("invalid selected turn ID".into());
    }
    let (Some(snapshot_id), Some(history_identity)) = (snapshot_id, history_identity) else {
        return Err("The selected assistant reply reference is incomplete".into());
    };
    store
        .with_user_content_fence(|store| {
            check_cancel(cancel)?;
            let source = AssistantSource::open(registry, resolver, source_id)?;
            check_cancel(cancel)?;
            let grant = store
                .current_content_grant(source.bound.scope())
                .map_err(|error| error.to_string())?
                .ok_or_else(|| {
                    format!(
                        "{} assistant reply{APPROVAL_REQUIRED_SUFFIX}",
                        source.bound.label()
                    )
                })?;
            check_cancel(cancel)?;
            if store
                .history_identity()
                .map_err(|error| error.to_string())?
                != history_identity
            {
                return Err("The assistant reply reference belongs to different history".into());
            }
            check_cancel(cancel)?;
            if !store
                .contains_observation_at_snapshot(source_id, event_id, revision, snapshot_id)
                .map_err(|error| error.to_string())?
            {
                return Err(NO_EVIDENCE.into());
            }
            check_cancel(cancel)?;
            let evidence = store
                .current_assistant_text_evidence(
                    source.bound.scope(),
                    event_id,
                    revision,
                    worker_id,
                )
                .map_err(|error| error.to_string())?
                .filter(|row| {
                    row.session_id == session_id
                        && row.turn_id == turn_id
                        && row.worker_id.as_deref() == worker_id
                        && row.snapshot_id == snapshot_id
                })
                .ok_or(NO_EVIDENCE)?;
            check_cancel(cancel)?;
            let proof_selection = AssistantReplySelection {
                session_id: &evidence.session_id,
                worker_id: evidence.worker_id.as_deref(),
                event_id,
                turn_id: &evidence.turn_id,
                revision: evidence.revision,
                observed_at_unix_ns: evidence.observed_at_unix_ns,
                cursor: &evidence.cursor,
                admitted_cursor: evidence.admitted_cursor.as_deref(),
            };
            let proven = source
                .provider
                .prove_reply_excerpt(&source.bound.source_path, &proof_selection, cancel)
                .map_err(|error| {
                    if assistant_text_unsupported(&error) {
                        error
                    } else if error == SOURCE_CHANGED || error.contains("source changed") {
                        ASSISTANT_SOURCE_CHANGED.to_owned()
                    } else if error.contains("proof limit") {
                        ASSISTANT_TEXT_PROOF_LIMIT.to_owned()
                    } else {
                        ASSISTANT_UNAVAILABLE.to_owned()
                    }
                })?;
            let ProvenAssistantReplyExcerpt {
                reply,
                bounds,
                ending,
            } = proven;
            check_cancel(cancel)?;
            if reply.event_id != event_id
                || reply.turn_id != evidence.turn_id
                || reply.revision != evidence.revision
                || reply.observed_at_unix_ns != evidence.observed_at_unix_ns
            {
                return Err(ASSISTANT_UNAVAILABLE.into());
            }
            let bounded = bounded_assistant_text(reply.text.clone(), bounds, ending)?;
            let text = bounded_local_prompt(bounded.text, MAX_ASSISTANT_TEXT_BYTES)
                .map_err(|_| ASSISTANT_UNAVAILABLE.to_owned())?;
            check_cancel(cancel)?;
            let fresh = source.recheck(registry, resolver, source_id)?;
            check_cancel(cancel)?;
            fresh
                .provider
                .verify_source(&fresh.bound.source_path, &reply.source_binding)
                .map_err(|_| ASSISTANT_SOURCE_CHANGED.to_owned())?;
            if !fresh.bound.stamp.matches(&fresh.bound.file) {
                return Err(ASSISTANT_SOURCE_CHANGED.into());
            }
            store
                .verify_content_grant(fresh.bound.scope(), &grant)
                .map_err(|error| error.to_string())?;
            let current = store
                .current_assistant_text_evidence(fresh.bound.scope(), event_id, revision, worker_id)
                .map_err(|error| error.to_string())?
                .filter(|row| row == &evidence)
                .ok_or(NO_EVIDENCE)?;
            let _ = current;
            check_cancel(cancel)?;
            fresh
                .provider
                .verify_source(&fresh.bound.source_path, &reply.source_binding)
                .map_err(|_| ASSISTANT_SOURCE_CHANGED.to_owned())?;
            if !fresh.bound.stamp.matches(&fresh.bound.file) {
                return Err(ASSISTANT_SOURCE_CHANGED.into());
            }
            check_cancel(cancel)?;
            let verified = VerifiedAssistantReply {
                text,
                session_id: evidence.session_id,
                worker_id: evidence.worker_id,
                turn_id: evidence.turn_id,
                event_id: event_id.to_owned(),
                revision: evidence.revision,
                observed_at_unix_ns: evidence.observed_at_unix_ns,
                finality: reply.finality,
                truncated: bounded.truncated,
                full_bytes: bounded.full_bytes,
                excerpt_bytes: bounded.excerpt_bytes,
                beginning_bytes: bounded.beginning_bytes,
                ending_bytes: bounded.ending_bytes,
                omitted_bytes: bounded.omitted_bytes,
                content_limit_bytes: MAX_ASSISTANT_TEXT_BYTES,
                provider_limit_bytes: bounded.provider_limit_bytes,
                grant_binding: grant.binding_fingerprint(),
                source_fingerprint: fresh.bound.scope.source_fingerprint(),
            };
            Ok(consume(&verified))
        })
        .map_err(|error| error.to_string())?
}

#[allow(clippy::too_many_arguments)]
pub fn reveal_assistant_reply_with_registry_cancellable(
    registry: &ContentProviderRegistry,
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: AssistantSelection<'_>,
    output: &mut dyn Write,
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    let text = with_selected_assistant_reply_with_registry_cancellable(
        registry,
        store,
        resolver,
        source_id,
        selection,
        cancel,
        |reply| reply.text().to_owned(),
    )?;
    check_cancel(cancel)?;
    let mut line =
        serde_json::to_vec(&text).map_err(|_| "cannot encode assistant reply preview")?;
    line.push(b'\n');
    write_output(output, &line)
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), String> {
    if cancel.is_some_and(|cancel| cancel.load(Ordering::Acquire)) {
        Err("Prompt read cancelled".into())
    } else {
        Ok(())
    }
}

pub fn reveal_fenced(
    writer: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    session_id: Option<&str>,
    event_id: &str,
    revision: u32,
    output: &mut dyn Write,
) -> Result<(), String> {
    let registry = ContentProviderRegistry::bundled();
    reveal_fenced_with_registry(
        &registry, writer, resolver, source_id, session_id, event_id, revision, output,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn reveal_fenced_with_registry(
    registry: &ContentProviderRegistry,
    writer: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    session_id: Option<&str>,
    event_id: &str,
    revision: u32,
    output: &mut dyn Write,
) -> Result<(), String> {
    reveal_selected_prompt_with_registry(
        registry,
        writer,
        resolver,
        source_id,
        PromptSelection {
            session_id,
            worker_id: None,
            event_id,
            revision,
            snapshot_id: None,
            history_identity: None,
        },
        output,
    )
}

pub fn reveal_selected_prompt(
    writer: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: PromptSelection<'_>,
    output: &mut dyn Write,
) -> Result<(), String> {
    let registry = ContentProviderRegistry::bundled();
    reveal_selected_prompt_with_registry(&registry, writer, resolver, source_id, selection, output)
}

pub fn reveal_selected_prompt_with_registry(
    registry: &ContentProviderRegistry,
    writer: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: PromptSelection<'_>,
    output: &mut dyn Write,
) -> Result<(), String> {
    reveal_selected_prompt_with_registry_cancellable(
        registry, writer, resolver, source_id, selection, output, None,
    )
}

pub fn reveal_selected_prompt_with_registry_cancellable(
    registry: &ContentProviderRegistry,
    writer: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: PromptSelection<'_>,
    output: &mut dyn Write,
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    check_cancel(cancel)?;
    // Prove the exact retained row in one committed snapshot. Release it
    // before invoking a potentially blocking output sink.
    let text = writer
        .with_local_prompt_snapshot(|store| {
            verified_prompt(registry, store, resolver, source_id, selection, cancel)
                .map(|prompt| prompt.text)
        })
        .map_err(|error| error.to_string())??;
    check_cancel(cancel)?;
    // JSON escaping keeps controls out of terminal output. The source
    // validator has already removed C1 and Unicode direction controls.
    let mut line = serde_json::to_vec(&text).map_err(|_| "cannot encode user-text preview")?;
    line.push(b'\n');
    write_output(output, &line)
}

/// Read exact native evidence and consume it while the source binding and
/// retained store revision are serialized against replacement and retention.
pub fn with_verified_prompt<T>(
    writer: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    session_id: Option<&str>,
    event_id: &str,
    revision: u32,
    consume: impl FnOnce(&VerifiedPrompt) -> T,
) -> Result<T, String> {
    let registry = ContentProviderRegistry::bundled();
    with_verified_prompt_with_registry(
        &registry, writer, resolver, source_id, session_id, event_id, revision, consume,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn with_verified_prompt_with_registry<T>(
    registry: &ContentProviderRegistry,
    writer: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    session_id: Option<&str>,
    event_id: &str,
    revision: u32,
    consume: impl FnOnce(&VerifiedPrompt) -> T,
) -> Result<T, String> {
    with_selected_prompt_with_registry(
        registry,
        writer,
        resolver,
        source_id,
        PromptSelection {
            session_id,
            worker_id: None,
            event_id,
            revision,
            snapshot_id: None,
            history_identity: None,
        },
        consume,
    )
}

pub fn with_selected_prompt<T>(
    writer: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: PromptSelection<'_>,
    consume: impl FnOnce(&VerifiedPrompt) -> T,
) -> Result<T, String> {
    let registry = ContentProviderRegistry::bundled();
    with_selected_prompt_with_registry(&registry, writer, resolver, source_id, selection, consume)
}

pub fn with_selected_prompt_with_registry<T>(
    registry: &ContentProviderRegistry,
    writer: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: PromptSelection<'_>,
    consume: impl FnOnce(&VerifiedPrompt) -> T,
) -> Result<T, String> {
    with_selected_prompt_with_registry_cancellable(
        registry, writer, resolver, source_id, selection, None, consume,
    )
}

pub fn with_selected_prompt_with_registry_cancellable<T>(
    registry: &ContentProviderRegistry,
    writer: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: PromptSelection<'_>,
    cancel: Option<&AtomicBool>,
    consume: impl FnOnce(&VerifiedPrompt) -> T,
) -> Result<T, String> {
    writer
        .with_user_content_fence(|store| {
            let prompt = verified_prompt(registry, store, resolver, source_id, selection, cancel)?;
            Ok(consume(&prompt))
        })
        .map_err(|error| error.to_string())?
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn reveal_operation_fenced(
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    kind: OperationDetailKind,
    selection: &CodexOperationSelection<'_>,
    output: &mut dyn Write,
    terminal: bool,
) -> Result<(), String> {
    let registry = ContentProviderRegistry::bundled();
    reveal_operation_fenced_with_registry(
        &registry, store, resolver, source_id, kind, selection, output, terminal,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn reveal_operation_fenced_with_registry(
    registry: &ContentProviderRegistry,
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    kind: OperationDetailKind,
    selection: &CodexOperationSelection<'_>,
    output: &mut dyn Write,
    terminal: bool,
) -> Result<(), String> {
    with_verified_operation_with_registry(
        registry,
        store,
        resolver,
        source_id,
        kind,
        selection,
        |operation, payload, _, _| {
            let mut reveal = payload
                .encode(terminal)
                .map_err(|_| operation.unavailable)?;
            reveal.push('\n');
            write_output(output, reveal.as_bytes())
        },
    )
}

/// Uses one exact retained edit while its provider-specific approval and
/// evidence are fenced. Path-only patches and tool inputs retain their own
/// shape instead of being promoted to Codex diffs.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn with_verified_edit<T>(
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: &CodexOperationSelection<'_>,
    consume: impl FnOnce(&VerifiedEdit) -> T,
) -> Result<T, String> {
    let registry = ContentProviderRegistry::bundled();
    with_verified_edit_with_registry(&registry, store, resolver, source_id, selection, consume)
}

pub fn with_verified_edit_with_registry<T>(
    registry: &ContentProviderRegistry,
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: &CodexOperationSelection<'_>,
    consume: impl FnOnce(&VerifiedEdit) -> T,
) -> Result<T, String> {
    with_verified_operation_with_registry(
        registry,
        store,
        resolver,
        source_id,
        OperationDetailKind::Edit,
        selection,
        |operation, payload, evidence, grant_binding| {
            payload.encode(false).map_err(|_| operation.unavailable)?;
            let (changes, provider_detail) = match payload {
                OperationPayload::Edit { changes } => (changes, None),
                OperationPayload::PiEdit(detail) => {
                    (Vec::new(), Some(ProviderEditDetail::Pi(detail)))
                }
                OperationPayload::ClaudeEdit(detail) => {
                    (Vec::new(), Some(ProviderEditDetail::Claude(detail)))
                }
                OperationPayload::OpenCodeEdit(detail) => {
                    (Vec::new(), Some(ProviderEditDetail::OpenCode(detail)))
                }
                _ => return Err(operation.unavailable.into()),
            };
            Ok(consume(&VerifiedEdit {
                changes,
                provider_detail,
                turn_id: evidence.turn_id,
                observed_at_unix_ns: evidence.observed_at_unix_ns,
                grant_binding,
            }))
        },
    )
}

/// Delivers a retained MCP payload only after the current provider-specific
/// grant and exact native operation proof have both been rechecked.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn with_verified_mcp<T>(
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: &CodexOperationSelection<'_>,
    consume: impl FnOnce(&serde_json::Map<String, serde_json::Value>) -> Result<T, String>,
) -> Result<T, String> {
    let registry = ContentProviderRegistry::bundled();
    with_verified_mcp_with_registry(&registry, store, resolver, source_id, selection, consume)
}

pub fn with_verified_mcp_with_registry<T>(
    registry: &ContentProviderRegistry,
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: &CodexOperationSelection<'_>,
    consume: impl FnOnce(&serde_json::Map<String, serde_json::Value>) -> Result<T, String>,
) -> Result<T, String> {
    with_verified_operation_with_registry(
        registry,
        store,
        resolver,
        source_id,
        OperationDetailKind::Mcp,
        selection,
        |operation, payload, _, _| {
            let OperationPayload::Mcp(fields) = payload else {
                return Err(operation.unavailable.into());
            };
            consume(&fields)
        },
    )
}

/// Pi-only MCP route; this selector cannot fall through to a Codex grant.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn with_verified_pi_mcp<T>(
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: &CodexOperationSelection<'_>,
    consume: impl FnOnce(&serde_json::Map<String, serde_json::Value>) -> Result<T, String>,
) -> Result<T, String> {
    let registry = ContentProviderRegistry::bundled();
    with_verified_pi_mcp_with_registry(&registry, store, resolver, source_id, selection, consume)
}

pub fn with_verified_pi_mcp_with_registry<T>(
    registry: &ContentProviderRegistry,
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: &CodexOperationSelection<'_>,
    consume: impl FnOnce(&serde_json::Map<String, serde_json::Value>) -> Result<T, String>,
) -> Result<T, String> {
    with_verified_operation_with_registry(
        registry,
        store,
        resolver,
        source_id,
        OperationDetailKind::PiMcp,
        selection,
        |operation, payload, _, _| {
            let OperationPayload::Mcp(fields) = payload else {
                return Err(operation.unavailable.into());
            };
            consume(&fields)
        },
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn with_verified_command<T>(
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: &CodexOperationSelection<'_>,
    consume: impl FnOnce(&VerifiedCommand) -> T,
) -> Result<T, String> {
    let registry = ContentProviderRegistry::bundled();
    with_verified_command_with_registry(&registry, store, resolver, source_id, selection, consume)
}

pub fn with_verified_command_with_registry<T>(
    registry: &ContentProviderRegistry,
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: &CodexOperationSelection<'_>,
    consume: impl FnOnce(&VerifiedCommand) -> T,
) -> Result<T, String> {
    with_verified_command_matching(
        registry, store, resolver, source_id, selection, false, consume,
    )
}

/// Apply terminal-result rules while the exact admitted command record and its
/// independent content grant are fenced.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn with_verified_failed_command<T>(
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: &CodexOperationSelection<'_>,
    consume: impl FnOnce(&VerifiedCommand) -> T,
) -> Result<T, String> {
    let registry = ContentProviderRegistry::bundled();
    with_verified_failed_command_with_registry(
        &registry, store, resolver, source_id, selection, consume,
    )
}

pub fn with_verified_failed_command_with_registry<T>(
    registry: &ContentProviderRegistry,
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: &CodexOperationSelection<'_>,
    consume: impl FnOnce(&VerifiedCommand) -> T,
) -> Result<T, String> {
    with_verified_command_matching(
        registry, store, resolver, source_id, selection, true, consume,
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
fn with_verified_command_matching<T>(
    registry: &ContentProviderRegistry,
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: &CodexOperationSelection<'_>,
    failed: bool,
    consume: impl FnOnce(&VerifiedCommand) -> T,
) -> Result<T, String> {
    with_verified_operation_with_registry(
        registry,
        store,
        resolver,
        source_id,
        OperationDetailKind::Command,
        selection,
        |operation, payload, evidence, grant_binding| {
            let OperationPayload::Command {
                recorded_invocation,
                confirmed_failure,
            } = payload
            else {
                return Err(operation.unavailable.into());
            };
            if failed && !confirmed_failure {
                return Err(operation.unavailable.into());
            }
            Ok(consume(&VerifiedCommand {
                recorded_invocation,
                turn_id: evidence.turn_id,
                observed_at_unix_ns: evidence.observed_at_unix_ns,
                grant_binding,
            }))
        },
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
fn with_verified_operation_with_registry<T>(
    registry: &ContentProviderRegistry,
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    kind: OperationDetailKind,
    selection: &CodexOperationSelection<'_>,
    consume: impl FnOnce(
        &OperationDefinition,
        OperationPayload,
        CodexOperationEvidence,
        [u8; 32],
    ) -> Result<T, String>,
) -> Result<T, String> {
    if !valid_id(selection.session_id)
        || !valid_operation_id(selection.operation_id)
        || selection.turn_id.is_some_and(|turn| !valid_id(turn))
    {
        return Err("Invalid session, turn, or operation ID".into());
    }
    store
        .with_user_content_fence(|store| {
            let mut source =
                BoundSource::open_with_kind(registry, resolver, source_id, Some(kind))?;
            let operation = source.operation_definition(kind)?;
            let grant = store
                .current_content_grant(&source.scope)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| {
                    format!(
                        "{} {}{APPROVAL_REQUIRED_SUFFIX}",
                        operation.label, operation.description
                    )
                })?;
            let select = |scope: &ContentGrantScope| {
                store
                    .current_codex_operation_evidence(scope, &grant, selection)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| operation.unavailable.to_owned())
            };
            let evidence = select(&source.scope)?;
            let payload = if source.harness == Harness::OpenCode {
                source.opencode_edit_payload(&operation, selection, &evidence)?
            } else {
                let prefix = source.verified_prefix_cancellable(&evidence.cursor, None)?;
                prefix.operation_payload(kind, &operation, selection, &evidence)?
            };
            let fresh = source.recheck(registry, resolver, source_id)?;
            if select(&fresh.scope)? != evidence {
                return Err("The selected operation changed".into());
            }
            if source.harness == Harness::OpenCode {
                source.verify_additional_checkpoint()?;
            }
            consume(&operation, payload, evidence, grant.binding_fingerprint())
        })
        .map_err(|error| error.to_string())?
}

fn verified_prompt(
    registry: &ContentProviderRegistry,
    store: &Store,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    selection: PromptSelection<'_>,
    cancel: Option<&AtomicBool>,
) -> Result<VerifiedPrompt, String> {
    let PromptSelection {
        session_id,
        worker_id,
        event_id,
        revision,
        snapshot_id,
        history_identity,
    } = selection;
    check_cancel(cancel)?;
    if event_id.is_empty() || event_id.len() > 256 {
        return Err("invalid prompt preview event ID".into());
    }
    if session_id.is_some_and(|id| !valid_id(id)) {
        return Err("invalid selected session ID".into());
    }
    if worker_id.is_some_and(|id| !valid_id(id)) {
        return Err("invalid selected worker ID".into());
    }
    let mut source = BoundSource::open(registry, resolver, source_id)?;
    check_cancel(cancel)?;
    match (snapshot_id, history_identity) {
        (None, None) => {}
        (Some(snapshot), Some(identity)) => {
            if store
                .history_identity()
                .map_err(|error| error.to_string())?
                != identity
            {
                return Err("The prompt reference belongs to different history".into());
            }
            check_cancel(cancel)?;
            if !store
                .contains_observation_at_snapshot(source_id, event_id, revision, snapshot)
                .map_err(|error| error.to_string())?
            {
                return Err(NO_EVIDENCE.into());
            }
        }
        _ => return Err("The selected prompt reference is incomplete".into()),
    }
    check_cancel(cancel)?;
    let evidence = store
        .current_user_text_evidence(&source.scope, event_id, revision, worker_id)
        .map_err(|error| error.to_string())?
        .filter(|evidence| {
            session_id.is_none_or(|session| {
                evidence.session_id == session
                    || worker_id.is_some_and(|worker| evidence.worker_id.as_deref() == Some(worker))
            })
        })
        .ok_or(NO_EVIDENCE)?;
    check_cancel(cancel)?;
    let wanted = [(event_id.to_owned(), evidence.clone())];
    let text = source
        .prove_cancellable(&wanted, true, cancel)?
        .remove(event_id)
        .ok_or(NO_EVIDENCE)?;
    check_cancel(cancel)?;
    let fresh = source.recheck(registry, resolver, source_id)?;
    check_cancel(cancel)?;
    if store
        .current_user_text_evidence(&fresh.scope, event_id, revision, worker_id)
        .map_err(|error| error.to_string())?
        .as_ref()
        != Some(&evidence)
    {
        return Err(NO_EVIDENCE.into());
    }
    if !fresh.stamp.matches(&fresh.file) {
        return Err(SOURCE_CHANGED.into());
    }
    source.verify_additional_checkpoint()?;
    check_cancel(cancel)?;
    Ok(VerifiedPrompt {
        text,
        session_id: evidence.session_id,
        worker_id: evidence.worker_id,
        turn_id: evidence.turn_id,
        observed_at_unix_ns: evidence.observed_at_unix_ns,
        source_binding: source.scope.source_fingerprint(),
    })
}

fn write_output(output: &mut dyn Write, bytes: &[u8]) -> Result<(), String> {
    output
        .write_all(bytes)
        .and_then(|()| output.flush())
        .map_err(|_| "cannot write content output".into())
}

pub struct BoundSource {
    file: File,
    stamp: FileIdentity,
    scope: ContentGrantScope,
    harness: Harness,
    source_path: PathBuf,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    operation_kind: Option<OperationDetailKind>,
    opencode_stamp: Option<PromptSourceStamp>,
}

fn resolve_source_descriptor(
    registry: &ContentProviderRegistry,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
) -> Result<(ResolvedSource, ContentProviderDescriptor), String> {
    let source = resolver(source_id)?;
    if source.source_id != source_id.as_str() {
        return Err("Content resolver returned a different source".into());
    }
    let descriptor = registry
        .provider(&source.plugin_id)
        .ok_or_else(|| "Prompt preview requires a supported pinned source".to_owned())?;
    Ok((source, descriptor))
}

fn resolve_source(
    registry: &ContentProviderRegistry,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
) -> Result<(ResolvedSource, Harness), String> {
    let (source, descriptor) = resolve_source_descriptor(registry, resolver, source_id)?;
    Ok((source, descriptor.contract()))
}

fn source_scope(
    source_id: &ExtensionId,
    source: &ResolvedSource,
    stamp: &FileIdentity,
    domain: &[u8],
    kind: ContentKind,
) -> ContentGrantScope {
    let artifact = source.artifact_sha256.as_deref().unwrap_or_default();
    let feature_set = source.features.as_deref().unwrap_or_default();
    let mut features = feature_set.iter().map(String::as_bytes).collect::<Vec<_>>();
    features.sort_unstable();
    let device = stamp.device().to_be_bytes();
    let inode = stamp.inode().to_be_bytes();
    let mut fingerprint = Sha256::new();
    for field in [
        domain,
        source.source_id.as_bytes(),
        source.plugin_id.as_bytes(),
        artifact.as_bytes(),
        source.plugin_host.as_os_str().as_bytes(),
        source.adapter.as_os_str().as_bytes(),
        source.source_root.as_os_str().as_bytes(),
        &device,
        &inode,
    ]
    .into_iter()
    .chain(features)
    {
        fingerprint.update((field.len() as u64).to_be_bytes());
        fingerprint.update(field);
    }
    ContentGrantScope::new(source_id.clone(), kind, fingerprint.finalize().into())
}

impl BoundSource {
    /// Opens the exact configured source for assistant-text capability
    /// negotiation. A descriptor without the optional capability fails closed
    /// before any assistant grant or source bytes are consulted.
    fn open_assistant(
        registry: &ContentProviderRegistry,
        resolver: &SourceResolver<'_>,
        source_id: &ExtensionId,
    ) -> Result<(Self, Arc<dyn AssistantTextProvider>), String> {
        let (source, descriptor) = resolve_source_descriptor(registry, resolver, source_id)?;
        let provider = descriptor
            .assistant_text_provider()
            .ok_or_else(|| ASSISTANT_TEXT_UNSUPPORTED.to_owned())?;
        let harness = descriptor.contract();
        let (kind, domain) = harness
            .assistant_access()
            .ok_or_else(|| ASSISTANT_TEXT_UNSUPPORTED.to_owned())?;
        if source.artifact_sha256.is_none() {
            return Err(
                "Assistant reply preview requires a SHA-256-pinned adapter in catalog configuration"
                    .into(),
            );
        }
        let member = source_member_path(&source.source_root, harness);
        let (file, stamp) = open_member(&member, harness)?;
        let scope = source_scope(source_id, &source, &stamp, domain, kind);
        Ok((
            Self {
                file,
                stamp,
                scope,
                harness,
                source_path: member,
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                operation_kind: None,
                opencode_stamp: None,
            },
            provider,
        ))
    }

    fn open(
        registry: &ContentProviderRegistry,
        resolver: &SourceResolver<'_>,
        source_id: &ExtensionId,
    ) -> Result<Self, String> {
        let (source, harness) = resolve_source(registry, resolver, source_id)?;
        if source.artifact_sha256.is_none() {
            return Err(
                "Prompt preview requires a SHA-256-pinned adapter in catalog configuration".into(),
            );
        }
        let member = source_member_path(&source.source_root, harness);
        let (file, stamp) = open_member(&member, harness)?;
        let scope = source_scope(
            source_id,
            &source,
            &stamp,
            harness.fingerprint_domain(),
            harness.content_kind(),
        );
        Ok(Self {
            file,
            stamp,
            scope,
            harness,
            source_path: member,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            operation_kind: None,
            opencode_stamp: None,
        })
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn open_with_kind(
        registry: &ContentProviderRegistry,
        resolver: &SourceResolver<'_>,
        source_id: &ExtensionId,
        operation_kind: Option<OperationDetailKind>,
    ) -> Result<Self, String> {
        let (source, harness) = resolve_source(registry, resolver, source_id)?;
        if operation_kind.is_some()
            && !matches!(
                harness,
                Harness::Pi | Harness::Codex | Harness::Claude | Harness::OpenCode
            )
        {
            return Err(
                "Operation details require a supported pinned Pi, Codex, Claude, or OpenCode source"
                    .into(),
            );
        }
        if source.artifact_sha256.is_none() {
            return Err(
                "Prompt preview requires a SHA-256-pinned adapter in catalog configuration".into(),
            );
        }
        let member = source_member_path(&source.source_root, harness);
        let (file, stamp) = open_member(&member, harness)?;
        let operation = operation_kind
            .map(|kind| operation_definition(harness, kind))
            .transpose()?;
        let domain = operation.as_ref().map_or_else(
            || harness.fingerprint_domain(),
            |operation| operation.fingerprint_domain,
        );
        let kind = operation
            .as_ref()
            .map_or_else(|| harness.content_kind(), |operation| operation.grant);
        let scope = source_scope(source_id, &source, &stamp, domain, kind);
        Ok(Self {
            file,
            stamp,
            scope,
            harness,
            source_path: member,
            operation_kind,
            opencode_stamp: None,
        })
    }

    fn prove_cancellable(
        &mut self,
        evidence: &[(String, UserTextEvidence)],
        exact: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<BTreeMap<String, String>, String> {
        check_cancel(cancel)?;
        let Some((_, first)) = evidence.first() else {
            return Ok(BTreeMap::new());
        };
        if evidence
            .iter()
            .any(|(_, row)| row.cursor != first.cursor || row.session_id != first.session_id)
        {
            return Err(SOURCE_CHANGED.into());
        }
        if self.harness == Harness::Generic {
            if evidence.len() != 1 {
                return Err("Generic prompt preview requires one committed user message".into());
            }
            if !self.stamp.matches(&self.file) {
                return Err(SOURCE_CHANGED.into());
            }
            let mut bytes = Vec::new();
            let mut chunk = [0u8; 4096];
            let limit = MAX_TEXT_BYTES + 1;
            while bytes.len() < limit {
                check_cancel(cancel)?;
                let want = (limit - bytes.len()).min(chunk.len());
                let read = self
                    .file
                    .read(&mut chunk[..want])
                    .map_err(|_| SOURCE_CHANGED)?;
                if read == 0 {
                    break;
                }
                bytes.extend_from_slice(&chunk[..read]);
            }
            if bytes.len() > MAX_TEXT_BYTES || !self.stamp.matches(&self.file) {
                return Err("Content is unavailable within the preview text limit".into());
            }
            let text = String::from_utf8(bytes)
                .map_err(|_| "Content is unavailable within the preview text limit")?;
            let preview = bounded_local_prompt(text, MAX_TEXT_BYTES)?;
            return Ok(BTreeMap::from([(evidence[0].0.clone(), preview)]));
        }
        if self.harness == Harness::OpenCode {
            check_cancel(cancel)?;
            let candidates = evidence
                .iter()
                .filter(|(_, row)| row.worker_id.is_none())
                .map(
                    |(event, row)| agenturm_opencode_harness::UserPromptEvidence {
                        event_id: event,
                        turn_id: &row.turn_id,
                        revision: row.revision,
                        observed_at_unix_ns: row.observed_at_unix_ns,
                        admitted_proof: row.admitted_cursor.as_deref(),
                    },
                )
                .collect::<Vec<_>>();
            let proven = agenturm_opencode_harness::prove_user_prompts(
                &self.source_path,
                &first.cursor,
                &first.session_id,
                &candidates,
            )
            .map_err(|error| error.to_string())?;
            check_cancel(cancel)?;
            self.opencode_stamp = Some(proven.stamp);
            let texts = proven
                .texts
                .into_iter()
                .filter_map(|(event, text)| {
                    text_preview(UserContent::Text(text))
                        .ok()
                        .map(|text| (event, text))
                })
                .collect();
            return Ok(texts);
        }
        let prefix = self.verified_prefix_cancellable(&first.cursor, cancel)?;
        check_cancel(cancel)?;
        let admitted = prefix.admitted_offsets(
            evidence
                .iter()
                .filter_map(|(_, row)| row.admitted_cursor.as_deref()),
        );
        check_cancel(cancel)?;
        let rows = prefix.rows(
            evidence
                .iter()
                .filter_map(|(event, row)| prefix.row_id(row, event).ok()),
        )?;
        let mut texts = BTreeMap::new();
        for (event, row) in evidence {
            check_cancel(cancel)?;
            let proof_end = match row.admitted_cursor.as_deref() {
                Some(proof) => admitted.get(proof).copied(),
                None => Some(prefix.bytes.len()),
            };
            let verified = proof_end
                .ok_or_else(|| NO_EVIDENCE.to_owned())
                .and_then(|end| prefix.text(row, event, &rows, end));
            match verified {
                Ok(text) => {
                    texts.insert(event.clone(), text);
                }
                Err(error) if exact => return Err(error),
                Err(_) => {}
            }
        }
        Ok(texts)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn operation_definition(
        &self,
        kind: OperationDetailKind,
    ) -> Result<OperationDefinition, String> {
        operation_definition(self.harness, kind)
    }

    /// Verifies the exact native OpenCode patch part behind the selected
    /// file-change occurrence and extracts its bounded edited-path list. The
    /// pinned database is re-read in a read-only transaction; the part and
    /// message identity, the observed timestamp, the canonical record digest, and the
    /// file count must all match the retained observation exactly before any
    /// path is disclosed. Paths are truncated to the shared edit-text bound
    /// and screened; unsafe text withholds the entire payload.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn opencode_edit_payload(
        &mut self,
        operation: &OperationDefinition,
        selection: &CodexOperationSelection<'_>,
        evidence: &CodexOperationEvidence,
    ) -> Result<OperationPayload, String> {
        let unavailable = operation.unavailable;
        let (Some(digest), Some(files)) = (evidence.digest.as_deref(), evidence.files) else {
            return Err(unavailable.into());
        };
        let proven = agenturm_opencode_harness::prove_patch_part(
            &self.source_path,
            &evidence.cursor,
            &agenturm_opencode_harness::PatchPartEvidence {
                event_id: selection.event_id,
                operation_id: selection.operation_id,
                turn_id: &evidence.turn_id,
                session_id: selection.session_id,
                observed_at_unix_ns: evidence.observed_at_unix_ns,
                digest,
                files,
            },
        )
        .map_err(|error| {
            // The harness reports a changed pinned source with its own exact
            // message; every other failure is an unavailable detail.
            if error.to_string()
                == "OpenCode edit source changed or no longer matches the committed checkpoint"
            {
                SOURCE_CHANGED.to_owned()
            } else {
                unavailable.to_owned()
            }
        })?;
        self.opencode_stamp = Some(proven.stamp);
        // Each native path is truncated to the shared 512-byte edit-path
        // bound on a character boundary; any path that is still unsafe
        // withholds the entire payload rather than disclosing a neighbor.
        const MAX_PATH_BYTES: usize = 512;
        let mut paths = Vec::new();
        let mut truncated = false;
        let mut bytes = 0usize;
        for path in proven.files {
            let (prefix, cut) = if path.len() <= MAX_PATH_BYTES {
                (path.as_str(), false)
            } else {
                let mut end = MAX_PATH_BYTES;
                while end > 0 && !path.is_char_boundary(end) {
                    end -= 1;
                }
                (&path[..end], true)
            };
            if !edit_path(prefix) {
                return Err(unavailable.into());
            }
            let encoded_bytes = serde_json::to_string(prefix)
                .map_err(|_| unavailable)?
                .len()
                + 1;
            // Reserve object keys, count, and the truncation marker as well as
            // the JSON escaping cost of each displayed path.
            if bytes + encoded_bytes + 256 > MAX_ROW {
                truncated = true;
                break;
            }
            bytes += encoded_bytes;
            truncated |= cut;
            paths.push(prefix.to_owned());
        }
        Ok(OperationPayload::OpenCodeEdit(OpenCodeEditDetail {
            files: paths,
            reported_files: files,
            truncated,
        }))
    }

    fn verify_additional_checkpoint(&self) -> Result<(), String> {
        if self.harness == Harness::OpenCode {
            self.opencode_stamp
                .as_ref()
                .ok_or(SOURCE_CHANGED)?
                .verify(&self.source_path)
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn verified_prefix(&mut self, committed_cursor: &str) -> Result<VerifiedPrefix, String> {
        self.verified_prefix_cancellable(committed_cursor, None)
    }

    fn verified_prefix_cancellable(
        &mut self,
        committed_cursor: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<VerifiedPrefix, String> {
        let cursor = cursor_proof(committed_cursor)
            .map_err(|_| SOURCE_CHANGED)?
            .filter(|cursor| {
                cursor.version == 2
                    && cursor.device == self.stamp.device()
                    && cursor.inode == self.stamp.inode()
                    && cursor.offset > 0
                    && cursor.offset <= self.stamp.length()
            })
            .ok_or(SOURCE_CHANGED)?;
        if cursor.offset > MAX_PREFIX {
            return Err(
                "Prompt history for this source exceeds the supported size (64 MiB)".into(),
            );
        }
        let canonical = hash(
            format!(
                "{}:{}:{}",
                cursor.device, cursor.inode, cursor.header_digest
            )
            .as_bytes(),
        );
        if cursor.generation != canonical {
            return Err("Prompt preview requires the source's initial verified generation".into());
        }
        let mut bytes = Vec::with_capacity(usize::try_from(cursor.offset).unwrap_or(0));
        let mut chunk = [0u8; 64 * 1024];
        while (bytes.len() as u64) < cursor.offset {
            check_cancel(cancel)?;
            let remaining = cursor.offset - bytes.len() as u64;
            let want = usize::try_from(remaining.min(chunk.len() as u64)).unwrap_or(chunk.len());
            let read = self
                .file
                .read(&mut chunk[..want])
                .map_err(|_| SOURCE_CHANGED)?;
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..read]);
        }
        check_cancel(cancel)?;
        if bytes.len() as u64 != cursor.offset
            || bytes.last() != Some(&b'\n')
            || hash(&bytes) != cursor.digest
            || !self.stamp.matches(&self.file)
        {
            return Err(SOURCE_CHANGED.into());
        }
        let header = bytes
            .split_inclusive(|byte| *byte == b'\n')
            .next()
            .ok_or(SOURCE_CHANGED)?;
        if header.len() > MAX_HEADER || hash(header) != cursor.header_digest {
            return Err(SOURCE_CHANGED.into());
        }
        let header_len = header.len();
        let header = match self.harness {
            Harness::Pi => {
                let header: PiHeader =
                    serde_json::from_slice(header).map_err(|_| SOURCE_CHANGED)?;
                if header.kind != "session" || !valid_id(&header.id) {
                    return Err(SOURCE_CHANGED.into());
                }
                Header::Pi(header)
            }
            Harness::Codex => {
                let header: CodexHeader =
                    serde_json::from_slice(header).map_err(|_| SOURCE_CHANGED)?;
                let root_id = header
                    .payload
                    .session_id
                    .as_deref()
                    .unwrap_or(&header.payload.id);
                let worker_parent = header
                    .payload
                    .source
                    .as_ref()
                    .and_then(|source| source.pointer("/subagent/thread_spawn/parent_thread_id"))
                    .and_then(serde_json::Value::as_str);
                let is_root = root_id == header.payload.id
                    && header
                        .payload
                        .source
                        .as_ref()
                        .is_none_or(|source| source.get("subagent").is_none());
                let is_linked_worker = root_id != header.payload.id
                    && worker_parent == Some(root_id)
                    && valid_id(root_id);
                if header.kind != "session_meta"
                    || !valid_id(&header.payload.id)
                    || header.payload.thread_source.as_deref() == Some("guardian_review")
                    || !(is_root || is_linked_worker)
                {
                    return Err(SOURCE_CHANGED.into());
                }
                Header::Codex {
                    thread_id: header.payload.id.clone(),
                    worker_id: is_linked_worker.then(|| header.payload.id.clone()),
                }
            }
            Harness::Claude => {
                let header: ClaudeHeader =
                    serde_json::from_slice(header).map_err(|_| SOURCE_CHANGED)?;
                if !valid_id(&header.session_id) {
                    return Err(SOURCE_CHANGED.into());
                }
                Header::Claude(header.session_id)
            }
            Harness::OpenCode | Harness::Generic => return Err(SOURCE_CHANGED.into()),
            Harness::Kiro => {
                let session = self
                    .source_path
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(|name| name.to_str())
                    .filter(|name| name.starts_with("sess_") && valid_id(name))
                    .filter(|_| {
                        self.source_path
                            .file_name()
                            .is_some_and(|name| name == "messages.jsonl")
                    })
                    .ok_or("Kiro prompt preview requires the main session transcript")?;
                Header::Kiro(session.to_owned())
            }
        };
        Ok(VerifiedPrefix {
            bytes,
            cursor,
            header,
            header_len,
        })
    }

    fn recheck(
        &self,
        registry: &ContentProviderRegistry,
        resolver: &SourceResolver<'_>,
        source_id: &ExtensionId,
    ) -> Result<Self, String> {
        let fresh = Self::open_with_kind(registry, resolver, source_id, self.operation_kind)?;
        if self.stamp != fresh.stamp
            || self.scope != fresh.scope
            || !fresh.stamp.matches(&fresh.file)
        {
            return Err(SOURCE_CHANGED.into());
        }
        Ok(fresh)
    }
}

struct AssistantSource {
    bound: BoundSource,
    provider: Arc<dyn AssistantTextProvider>,
}

impl AssistantSource {
    fn open(
        registry: &ContentProviderRegistry,
        resolver: &SourceResolver<'_>,
        source_id: &ExtensionId,
    ) -> Result<Self, String> {
        let (bound, provider) = BoundSource::open_assistant(registry, resolver, source_id)?;
        Ok(Self { bound, provider })
    }

    fn recheck(
        &self,
        registry: &ContentProviderRegistry,
        resolver: &SourceResolver<'_>,
        source_id: &ExtensionId,
    ) -> Result<Self, String> {
        let (fresh, provider) = BoundSource::open_assistant(registry, resolver, source_id)?;
        if self.bound.stamp != fresh.stamp
            || self.bound.scope != fresh.scope
            || !fresh.stamp.matches(&fresh.file)
        {
            return Err(SOURCE_CHANGED.into());
        }
        Ok(Self {
            bound: fresh,
            provider,
        })
    }
}

struct VerifiedPrefix {
    bytes: Vec<u8>,
    cursor: CursorProof,
    header: Header,
    header_len: usize,
}

enum RowMatch<'a> {
    Missing,
    Exact { line: &'a [u8], end: usize },
    Ineligible,
}

impl VerifiedPrefix {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn operation_payload(
        &self,
        kind: OperationDetailKind,
        operation: &OperationDefinition,
        selection: &CodexOperationSelection<'_>,
        evidence: &CodexOperationEvidence,
    ) -> Result<OperationPayload, String> {
        match &self.header {
            Header::Codex { .. } => self.codex_operation_payload(operation, selection, evidence),
            Header::Claude(_) if kind == OperationDetailKind::Mcp => {
                self.claude_mcp_payload(operation, selection, evidence)
            }
            Header::Pi(_) if kind == OperationDetailKind::Edit => {
                self.pi_edit_payload(operation, selection, evidence)
            }
            Header::Pi(_) if kind == OperationDetailKind::PiMcp => {
                self.pi_mcp_payload(operation, selection, evidence)
            }
            Header::Claude(_) if kind == OperationDetailKind::Edit => {
                self.claude_edit_payload(operation, selection, evidence)
            }
            _ => Err(operation.unavailable.into()),
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn codex_operation_payload(
        &self,
        operation: &OperationDefinition,
        selection: &CodexOperationSelection<'_>,
        evidence: &CodexOperationEvidence,
    ) -> Result<OperationPayload, String> {
        let unavailable = operation.unavailable;
        if !matches!(&self.header, Header::Codex { thread_id, worker_id: None } if thread_id == selection.session_id)
            || selection.revision != 0
        {
            return Err(unavailable.into());
        }
        let offset = selection
            .event_id
            .strip_prefix("codex:")
            .and_then(|event| event.strip_prefix(&self.cursor.generation))
            .and_then(|event| event.strip_prefix(':'))
            .and_then(|event| event.strip_suffix(operation.event_suffix))
            .filter(|offset| !offset.is_empty() && offset.bytes().all(|byte| byte.is_ascii_digit()))
            .ok_or(unavailable)?;
        let proofs = self.admitted_offsets(std::iter::once(evidence.admitted_cursor.as_str()));
        let proof_end = proofs
            .get(evidence.admitted_cursor.as_str())
            .ok_or(unavailable)?;
        let rows = self.rows(std::iter::once(offset.to_owned()))?;
        let line = match rows.get(offset) {
            Some(RowMatch::Exact { line, end }) if end <= proof_end => *line,
            _ => return Err(unavailable.into()),
        };
        let row: CodexOperationRow = serde_json::from_slice(line).map_err(|_| unavailable)?;
        let item = row.payload.item;
        if row.kind != "event_msg"
            || row.payload.kind != "item_completed"
            || row.payload.thread_id != selection.session_id
            || row.payload.turn_id != evidence.turn_id
            || item.kind != operation.native_kind
            || item.id.is_empty()
            || hash(item.id.as_bytes()) != selection.operation_id
            || observed_timestamp(&row.timestamp) != Some(evidence.observed_at_unix_ns)
        {
            return Err(unavailable.into());
        }
        match operation.native_kind {
            "McpToolCall" => item.mcp_detail(),
            "FileChange" => item.edit_detail(),
            "CommandExecution" => item.command_detail(),
            _ => None,
        }
        .ok_or_else(|| unavailable.to_owned())
    }

    /// Verifies the exact Claude MCP tool_use occurrence and returns only its
    /// bounded, screened input under the independent Claude MCP grant.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn claude_mcp_payload(
        &self,
        operation: &OperationDefinition,
        selection: &CodexOperationSelection<'_>,
        evidence: &CodexOperationEvidence,
    ) -> Result<OperationPayload, String> {
        let unavailable = operation.unavailable;
        let Header::Claude(session_id) = &self.header else {
            return Err(unavailable.into());
        };
        if session_id != selection.session_id {
            return Err(unavailable.into());
        }
        let member = selection
            .event_id
            .strip_prefix("claude:")
            .and_then(|event| event.strip_prefix(&self.cursor.generation))
            .and_then(|event| event.strip_prefix(':'))
            .ok_or(unavailable)?;
        let (native, tail) = member
            .split_once(operation.event_suffix)
            .ok_or(unavailable)?;
        let index: usize = tail
            .parse()
            .ok()
            .filter(|index| *index < MAX_CLAUDE_BLOCKS)
            .ok_or(unavailable)?;
        let offset = usize::try_from(selection.revision).map_err(|_| unavailable)?;
        let proofs = self.admitted_offsets(std::iter::once(evidence.admitted_cursor.as_str()));
        let proof_end = proofs
            .get(evidence.admitted_cursor.as_str())
            .ok_or(unavailable)?;
        let rows = self.rows(std::iter::once(offset.to_string()))?;
        let line = match rows.get(&offset.to_string()) {
            Some(RowMatch::Exact { line, end }) if *end <= *proof_end => *line,
            _ => return Err(unavailable.into()),
        };
        let row: ClaudeOperationRow = serde_json::from_slice(line).map_err(|_| unavailable)?;
        let native_uuid = match row.uuid.as_deref().filter(|uuid| !uuid.is_empty()) {
            Some(uuid) => hash(uuid.as_bytes())[..32].to_owned(),
            None => format!("offset-{}", selection.revision),
        };
        if row.kind != "assistant"
            || row.session_id != selection.session_id
            || row.worker_id.is_some()
            || row.is_meta
            || native_uuid != native
            || observed_timestamp(&row.timestamp) != Some(evidence.observed_at_unix_ns)
        {
            return Err(unavailable.into());
        }
        let block = row
            .message
            .content
            .get(index)
            .ok_or_else(|| unavailable.to_owned())?;
        let call_id = block
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty() && id.len() <= 512)
            .ok_or(unavailable)?;
        let name = block
            .get("name")
            .and_then(serde_json::Value::as_str)
            .ok_or(unavailable)?;
        if block.get("type").and_then(serde_json::Value::as_str) != Some("tool_use")
            || hash(call_id.as_bytes())[..32] != *selection.operation_id
            || agenturm_kernel::mcp_tool_labels(name).is_none()
        {
            return Err(unavailable.into());
        }
        let input = block.get("input").ok_or(unavailable)?;
        let encoded = serde_json::to_string(input).map_err(|_| unavailable)?;
        if text_preview(UserContent::Text(encoded.clone()))
            .ok()
            .as_deref()
            != Some(&encoded)
        {
            return Err(unavailable.into());
        }
        let mut fields = serde_json::Map::new();
        fields.insert("arguments".into(), input.clone());
        Ok(OperationPayload::Mcp(fields))
    }

    /// Verifies the exact Claude assistant row carrying the selected file-edit
    /// tool_use and extracts a bounded edit payload. The row is located by its
    /// committed byte offset (the observation revision), and the event and
    /// operation identities must match the row's own bytes. The turn linkage
    /// is proven store-side by the selected occurrence; this row itself never
    /// repeats it natively, so nothing about the turn is re-derived here.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn claude_edit_payload(
        &self,
        operation: &OperationDefinition,
        selection: &CodexOperationSelection<'_>,
        evidence: &CodexOperationEvidence,
    ) -> Result<OperationPayload, String> {
        let unavailable = operation.unavailable;
        let Header::Claude(session_id) = &self.header else {
            return Err(unavailable.into());
        };
        if session_id != selection.session_id {
            return Err(unavailable.into());
        }
        let member = selection
            .event_id
            .strip_prefix("claude:")
            .and_then(|event| event.strip_prefix(&self.cursor.generation))
            .and_then(|event| event.strip_prefix(':'))
            .ok_or(unavailable)?;
        let (native, tail) = member.split_once(":file-edit-").ok_or(unavailable)?;
        let index: usize = tail
            .parse()
            .ok()
            .filter(|index| *index < MAX_CLAUDE_BLOCKS)
            .ok_or(unavailable)?;
        let offset = usize::try_from(selection.revision).map_err(|_| unavailable)?;
        let proofs = self.admitted_offsets(std::iter::once(evidence.admitted_cursor.as_str()));
        let proof_end = proofs
            .get(evidence.admitted_cursor.as_str())
            .ok_or(unavailable)?;
        let rows = self.rows(std::iter::once(offset.to_string()))?;
        let line = match rows.get(&offset.to_string()) {
            Some(RowMatch::Exact { line, end }) if *end <= *proof_end => *line,
            _ => return Err(unavailable.into()),
        };
        let row: ClaudeOperationRow = serde_json::from_slice(line).map_err(|_| unavailable)?;
        let native_uuid = match row.uuid.as_deref().filter(|uuid| !uuid.is_empty()) {
            Some(uuid) => hash(uuid.as_bytes())[..32].to_owned(),
            None => format!("offset-{}", selection.revision),
        };
        if row.kind != "assistant"
            || row.session_id != selection.session_id
            || row.worker_id.is_some()
            || row.is_meta
            || native_uuid != native
            || observed_timestamp(&row.timestamp) != Some(evidence.observed_at_unix_ns)
        {
            return Err(unavailable.into());
        }
        let block = row
            .message
            .content
            .get(index)
            .ok_or_else(|| unavailable.to_owned())?;
        let operation_id = block
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty() && id.len() <= 512)
            .ok_or(unavailable)?;
        let name = block
            .get("name")
            .and_then(serde_json::Value::as_str)
            .ok_or(unavailable)?;
        if block.get("type").and_then(serde_json::Value::as_str) != Some("tool_use")
            || hash(operation_id.as_bytes())[..32] != *selection.operation_id
        {
            return Err(unavailable.into());
        }
        let detail = claude_edit_detail(name, block.get("input")).ok_or(unavailable)?;
        Ok(OperationPayload::ClaudeEdit(detail))
    }

    /// Verifies one exact Pi assistant toolCall behind a retained file-change
    /// fact, then extracts only a bounded, grant-protected edit preview.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn pi_edit_payload(
        &self,
        operation: &OperationDefinition,
        selection: &CodexOperationSelection<'_>,
        evidence: &CodexOperationEvidence,
    ) -> Result<OperationPayload, String> {
        let unavailable = operation.unavailable;
        let Header::Pi(header) = &self.header else {
            return Err(unavailable.into());
        };
        if header.session_id.as_deref().unwrap_or(&header.id) != selection.session_id
            || header
                .agent_id
                .as_deref()
                .is_some_and(|worker| !worker.is_empty())
            || selection.revision != 0
        {
            return Err(unavailable.into());
        }
        let member = selection
            .event_id
            .strip_prefix("pi:")
            .and_then(|event| event.strip_prefix(&self.cursor.generation))
            .and_then(|event| event.strip_prefix(':'))
            .ok_or(unavailable)?;
        let (native_row, tail) = member
            .rsplit_once(operation.event_suffix)
            .ok_or(unavailable)?;
        let index: usize = tail
            .parse()
            .ok()
            .filter(|index| *index < MAX_CLAUDE_BLOCKS)
            .ok_or(unavailable)?;
        if !valid_id(native_row) {
            return Err(unavailable.into());
        }
        let proofs = self.admitted_offsets(std::iter::once(evidence.admitted_cursor.as_str()));
        let proof_end = proofs
            .get(evidence.admitted_cursor.as_str())
            .ok_or(unavailable)?;
        let rows = self.rows(std::iter::once(native_row.to_owned()))?;
        let line = match rows.get(native_row) {
            Some(RowMatch::Exact { line, end }) if end <= proof_end => *line,
            _ => return Err(unavailable.into()),
        };
        let row: serde_json::Value = serde_json::from_slice(line).map_err(|_| unavailable)?;
        if row.get("type").and_then(serde_json::Value::as_str) != Some("message")
            || row.get("id").and_then(serde_json::Value::as_str) != Some(native_row)
            || row["message"]["role"].as_str() != Some("assistant")
            || observed_timestamp(
                row.get("timestamp")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default(),
            ) != Some(evidence.observed_at_unix_ns)
        {
            return Err(unavailable.into());
        }
        let block = row["message"]["content"]
            .as_array()
            .and_then(|blocks| blocks.get(index))
            .ok_or(unavailable)?;
        if block.get("type").and_then(serde_json::Value::as_str) != Some("toolCall")
            || pi_operation_id(
                block
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .ok_or(unavailable)?,
            )
            .as_deref()
                != Some(selection.operation_id)
        {
            return Err(unavailable.into());
        }
        let name = block
            .get("name")
            .and_then(serde_json::Value::as_str)
            .ok_or(unavailable)?;
        let arguments = block.get("arguments").ok_or(unavailable)?;
        let Some(summary) = agenturm_kernel::pi_file_change(name, Some(arguments)) else {
            return Err(unavailable.into());
        };
        if Some(summary.digest.as_str()) != evidence.digest.as_deref()
            || Some(summary.files) != evidence.files
        {
            return Err(unavailable.into());
        }
        pi_edit_detail(name, arguments)
            .map(OperationPayload::PiEdit)
            .ok_or_else(|| unavailable.to_owned())
    }

    /// Verifies one exact retained Pi MCP toolCall before disclosing its
    /// bounded arguments under the independent Pi MCP grant.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn pi_mcp_payload(
        &self,
        operation: &OperationDefinition,
        selection: &CodexOperationSelection<'_>,
        evidence: &CodexOperationEvidence,
    ) -> Result<OperationPayload, String> {
        let unavailable = operation.unavailable;
        let Header::Pi(header) = &self.header else {
            return Err(unavailable.into());
        };
        if header.session_id.as_deref().unwrap_or(&header.id) != selection.session_id
            || header
                .agent_id
                .as_deref()
                .is_some_and(|worker| !worker.is_empty())
            || selection.revision != 0
        {
            return Err(unavailable.into());
        }
        let member = selection
            .event_id
            .strip_prefix("pi:")
            .and_then(|event| event.strip_prefix(&self.cursor.generation))
            .and_then(|event| event.strip_prefix(':'))
            .ok_or(unavailable)?;
        let (native_row, tail) = member
            .rsplit_once(operation.event_suffix)
            .ok_or(unavailable)?;
        let index: usize = tail
            .parse()
            .ok()
            .filter(|index| *index < MAX_CLAUDE_BLOCKS)
            .ok_or(unavailable)?;
        if !valid_id(native_row) {
            return Err(unavailable.into());
        }
        let proofs = self.admitted_offsets(std::iter::once(evidence.admitted_cursor.as_str()));
        let proof_end = proofs
            .get(evidence.admitted_cursor.as_str())
            .ok_or(unavailable)?;
        let rows = self.rows(std::iter::once(native_row.to_owned()))?;
        let line = match rows.get(native_row) {
            Some(RowMatch::Exact { line, end }) if end <= proof_end => *line,
            _ => return Err(unavailable.into()),
        };
        let row: serde_json::Value = serde_json::from_slice(line).map_err(|_| unavailable)?;
        if row.get("type").and_then(serde_json::Value::as_str) != Some("message")
            || row.get("id").and_then(serde_json::Value::as_str) != Some(native_row)
            || row["message"]["role"].as_str() != Some("assistant")
            || observed_timestamp(
                row.get("timestamp")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default(),
            ) != Some(evidence.observed_at_unix_ns)
        {
            return Err(unavailable.into());
        }
        let block = row["message"]["content"]
            .as_array()
            .and_then(|blocks| blocks.get(index))
            .ok_or(unavailable)?;
        let call_id = block
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or(unavailable)?;
        let name = block
            .get("name")
            .and_then(serde_json::Value::as_str)
            .ok_or(unavailable)?;
        if block.get("type").and_then(serde_json::Value::as_str) != Some("toolCall")
            || pi_operation_id(call_id).as_deref() != Some(selection.operation_id)
            || !name.starts_with("mcp__")
            || agenturm_kernel::mcp_tool_labels(name).is_none()
        {
            return Err(unavailable.into());
        }
        let arguments = block.get("arguments").ok_or(unavailable)?;
        let encoded = serde_json::to_string(arguments).map_err(|_| unavailable)?;
        if text_preview(UserContent::Text(encoded.clone()))
            .ok()
            .as_deref()
            != Some(&encoded)
        {
            return Err(unavailable.into());
        }
        let mut fields = serde_json::Map::new();
        fields.insert("arguments".into(), arguments.clone());
        Ok(OperationPayload::Mcp(fields))
    }

    fn admitted_offsets<'a>(
        &self,
        receipts: impl Iterator<Item = &'a str>,
    ) -> BTreeMap<&'a str, usize> {
        let mut receipts: Vec<_> = receipts
            .filter_map(|raw| {
                let proof = cursor_proof(raw).ok().flatten()?;
                let end = usize::try_from(proof.offset).ok()?;
                (proof.version == 2
                    && proof.device == self.cursor.device
                    && proof.inode == self.cursor.inode
                    && proof.header_digest == self.cursor.header_digest
                    && proof.generation == self.cursor.generation
                    && end >= self.header_len
                    && end <= self.bytes.len()
                    && self.bytes.get(end - 1) == Some(&b'\n'))
                .then_some((end, raw, proof.digest))
            })
            .collect();
        receipts.sort_unstable_by_key(|(end, _, _)| *end);
        let mut outputs = BTreeMap::new();
        let mut digester = Sha256::new();
        let mut position = 0;
        let mut present = String::new();
        for (end, key, expected) in receipts {
            if end > position {
                digester.update(&self.bytes[position..end]);
                present = format!("{:x}", digester.clone().finalize());
                position = end;
            }
            if expected == present {
                outputs.insert(key, end);
            }
        }
        outputs
    }

    fn row_id(&self, evidence: &UserTextEvidence, event_id: &str) -> Result<String, String> {
        let (prefix, suffix) = match &self.header {
            Header::Pi(header) => {
                let worker_id = header.agent_id.as_deref().filter(|id| !id.is_empty());
                if header.session_id.as_deref().unwrap_or(&header.id) != evidence.session_id
                    || worker_id != evidence.worker_id.as_deref()
                {
                    return Err(SOURCE_CHANGED.into());
                }
                ("pi:", ":message")
            }
            Header::Codex {
                thread_id,
                worker_id,
            } => {
                if *thread_id != evidence.session_id
                    || worker_id.as_deref() != evidence.worker_id.as_deref()
                {
                    return Err(SOURCE_CHANGED.into());
                }
                ("codex:", ":message")
            }
            Header::Claude(session_id) => {
                if *session_id != evidence.session_id {
                    return Err(SOURCE_CHANGED.into());
                }
                return Ok(evidence.revision.to_string());
            }
            Header::Kiro(session_id) => {
                if *session_id != evidence.session_id || evidence.worker_id.is_some() {
                    return Err(SOURCE_CHANGED.into());
                }
                ("kiro:", ":message")
            }
        };
        let member = event_id
            .strip_prefix(prefix)
            .and_then(|id| id.strip_prefix(&self.cursor.generation))
            .and_then(|id| id.strip_prefix(':'))
            .and_then(|id| id.strip_suffix(suffix))
            .ok_or(NO_EVIDENCE)?;
        match self.header {
            Header::Pi(_)
                if evidence.revision == 0 && member == evidence.turn_id && valid_id(member) =>
            {
                Ok(member.to_owned())
            }
            Header::Codex { .. }
                if evidence.revision == 0
                    && !member.is_empty()
                    && member.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                Ok(member.to_owned())
            }
            Header::Kiro(_) if evidence.revision == 0 && valid_id(member) => Ok(member.to_owned()),
            _ => Err(NO_EVIDENCE.into()),
        }
    }

    fn rows(
        &self,
        selected: impl Iterator<Item = String>,
    ) -> Result<BTreeMap<String, RowMatch<'_>>, String> {
        let mut matches = selected
            .map(|id| (id, RowMatch::Missing))
            .collect::<BTreeMap<_, _>>();
        if matches!(self.header, Header::Codex { .. } | Header::Claude(_)) {
            let minimum = if matches!(self.header, Header::Claude(_)) {
                0
            } else {
                self.header_len
            };
            for (offset, row) in &mut matches {
                let Some(offset) = offset
                    .parse::<usize>()
                    .ok()
                    .filter(|offset| *offset >= minimum)
                else {
                    continue;
                };
                if offset != 0 && self.bytes.get(offset - 1) != Some(&b'\n') {
                    continue;
                }
                let Some(line) = self.bytes.get(offset..).and_then(|tail| {
                    tail.get(..tail.len().min(MAX_ROW)).and_then(|head| {
                        head.iter()
                            .position(|byte| *byte == b'\n')
                            .map(|end| &head[..=end])
                    })
                }) else {
                    continue;
                };
                *row = RowMatch::Exact {
                    line,
                    end: offset + line.len(),
                };
            }
            return Ok(matches);
        }
        let start = if matches!(self.header, Header::Kiro(_)) {
            0
        } else {
            self.header_len
        };
        let mut end = start;
        for line in self.bytes[start..].split_inclusive(|byte| *byte == b'\n') {
            end += line.len();
            let identity = serde_json::from_slice::<RowId>(line).map_err(|_| SOURCE_CHANGED)?;
            if let Some(slot) = identity.id.as_deref().and_then(|id| matches.get_mut(id)) {
                *slot = if matches!(slot, RowMatch::Missing) && line.len() <= MAX_ROW {
                    RowMatch::Exact { line, end }
                } else {
                    RowMatch::Ineligible
                };
            }
        }
        Ok(matches)
    }

    fn text(
        &self,
        evidence: &UserTextEvidence,
        event_id: &str,
        rows: &BTreeMap<String, RowMatch<'_>>,
        proof_end: usize,
    ) -> Result<String, String> {
        let id = self.row_id(evidence, event_id)?;
        let line = match rows.get(&id) {
            Some(RowMatch::Exact { line, end }) if *end <= proof_end => *line,
            Some(RowMatch::Ineligible) => {
                return Err("Prompt preview row is ambiguous or exceeds its proof limit".into());
            }
            _ => return Err(NO_EVIDENCE.into()),
        };
        if matches!(self.header, Header::Codex { .. }) {
            let response: Result<CodexResponseUserRow, _> = serde_json::from_slice(line);
            if let Ok(row) = response
                && row.kind == "response_item"
                && row.payload.kind == "message"
                && row.payload.role == "user"
                && observed_timestamp(&row.timestamp) == Some(evidence.observed_at_unix_ns)
            {
                let synthetic_turn = format!("codex-user:{id}");
                let turn_id = row.payload.turn_id.as_deref().unwrap_or(&synthetic_turn);
                if turn_id != evidence.turn_id {
                    return Err(NO_EVIDENCE.into());
                }
                return text_preview(row.payload.content);
            }
            let row: CodexUserRow = serde_json::from_slice(line).map_err(|_| NO_EVIDENCE)?;
            if row.kind != "event_msg"
                || row.payload.kind != "item_completed"
                || row.payload.item.kind != "UserMessage"
                || row.payload.thread_id != evidence.session_id
                || row.payload.turn_id != evidence.turn_id
                || observed_timestamp(&row.timestamp) != Some(evidence.observed_at_unix_ns)
            {
                return Err(NO_EVIDENCE.into());
            }
            return text_preview(row.payload.item.content);
        }
        if matches!(self.header, Header::Claude(_)) {
            let row: ClaudeUserRow = serde_json::from_slice(line).map_err(|_| NO_EVIDENCE)?;
            let digest = row
                .uuid
                .as_deref()
                .filter(|id| !id.is_empty())
                .map(|id| hash(id.as_bytes())[..32].to_owned());
            let native = digest
                .clone()
                .unwrap_or_else(|| format!("offset-{}", evidence.revision));
            let base = format!("claude:{}:{native}", self.cursor.generation);
            let turn = digest.unwrap_or_else(|| hash(base.as_bytes())[..32].to_owned());
            if event_id != format!("{base}:message")
                || row.kind != "user"
                || row.session_id != evidence.session_id
                || row.worker_id != evidence.worker_id
                || turn != evidence.turn_id
                || row.is_meta
                || observed_timestamp(&row.timestamp) != Some(evidence.observed_at_unix_ns)
            {
                return Err(NO_EVIDENCE.into());
            }
            return text_preview(row.message.content);
        }
        if matches!(self.header, Header::Kiro(_)) {
            let row: KiroUserRow = serde_json::from_slice(line).map_err(|_| NO_EVIDENCE)?;
            if row.payload.kind != "user"
                || row.payload.source.as_deref() == Some("steer")
                || id != evidence.turn_id
                || observed_timestamp(&row.timestamp) != Some(evidence.observed_at_unix_ns)
            {
                return Err(NO_EVIDENCE.into());
            }
            return text_preview(row.payload.content);
        }
        let row = serde_json::from_slice::<UserRow>(line).map_err(|_| NO_EVIDENCE)?;
        let timestamp = observed_timestamp(&row.timestamp);
        if row.kind != "message"
            || row.message.role != "user"
            || timestamp != Some(evidence.observed_at_unix_ns)
        {
            return Err(NO_EVIDENCE.into());
        }
        text_preview(row.message.content)
    }
}

fn observed_timestamp(value: &str) -> Option<u64> {
    OffsetDateTime::parse(value, &Rfc3339)
        .ok()
        .and_then(|time| u64::try_from(time.unix_timestamp_nanos()).ok())
}

enum Header {
    Pi(PiHeader),
    Codex {
        thread_id: String,
        worker_id: Option<String>,
    },
    Claude(String),
    Kiro(String),
}

#[derive(Deserialize)]
struct CodexHeader {
    #[serde(rename = "type")]
    kind: String,
    payload: CodexHeaderPayload,
}

#[derive(Deserialize)]
struct CodexHeaderPayload {
    id: String,
    session_id: Option<String>,
    thread_source: Option<String>,
    source: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct CodexResponseUserRow {
    #[serde(rename = "type")]
    kind: String,
    timestamp: String,
    payload: CodexResponseUserPayload,
}

#[derive(Deserialize)]
struct CodexResponseUserPayload {
    #[serde(rename = "type")]
    kind: String,
    role: String,
    turn_id: Option<String>,
    content: UserContent,
}

#[derive(Deserialize)]
struct CodexUserRow {
    #[serde(rename = "type")]
    kind: String,
    timestamp: String,
    payload: CodexUserPayload,
}

#[derive(Deserialize)]
struct CodexUserPayload {
    #[serde(rename = "type")]
    kind: String,
    thread_id: String,
    turn_id: String,
    item: CodexUserItem,
}

#[derive(Deserialize)]
struct CodexUserItem {
    #[serde(rename = "type")]
    kind: String,
    content: UserContent,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Deserialize)]
struct CodexOperationRow {
    #[serde(rename = "type")]
    kind: String,
    timestamp: String,
    payload: CodexItemCompleted,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Deserialize)]
struct CodexItemCompleted {
    #[serde(rename = "type")]
    kind: String,
    thread_id: String,
    turn_id: String,
    item: CodexOperationItem,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Deserialize)]
struct CodexOperationItem {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    #[serde(default, deserialize_with = "present_payload_value")]
    arguments: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present_payload_value")]
    result: Option<serde_json::Value>,
    changes: Option<BTreeMap<String, NativeFileChange>>,
    command: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present_payload_value")]
    status: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present_payload_value")]
    exit_code: Option<serde_json::Value>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl CodexOperationItem {
    fn command_detail(self) -> Option<OperationPayload> {
        let recorded_invocation: RecordedInvocation = serde_json::from_value(self.command?).ok()?;
        if let RecordedInvocation::Argv(args) = &recorded_invocation
            && (!(1..=64).contains(&args.len()) || args[0].trim().is_empty())
        {
            return None;
        }
        let text = recorded_invocation.searchable_text();
        if text.trim().is_empty()
            || text.chars().any(char::is_control)
            || command_credential_flags(&text)
            || bounded_text_preview(text.to_string(), MAX_TEXT_BYTES).ok()? != text
        {
            return None;
        }
        let confirmed_failure = command_failure::confirmed_failure(
            &recorded_invocation,
            self.status.as_ref(),
            self.exit_code.as_ref(),
            self.result.as_ref(),
        );
        Some(OperationPayload::Command {
            recorded_invocation,
            confirmed_failure,
        })
    }

    fn mcp_detail(self) -> Option<OperationPayload> {
        let fields = [("arguments", self.arguments), ("result", self.result)]
            .into_iter()
            .filter_map(|(field, value)| value.map(|value| (field.to_owned(), value)))
            .collect::<serde_json::Map<_, _>>();
        let text = serde_json::to_string(&fields).ok()?;
        if fields.is_empty() || text_preview(UserContent::Text(text.clone())).ok()? != text {
            return None;
        }
        Some(OperationPayload::Mcp(fields))
    }

    fn edit_detail(self) -> Option<OperationPayload> {
        let changes = self.changes?;
        if !(1..=agenturm_kernel::FileEdit::MAX_CHANGES).contains(&changes.len()) {
            return None;
        }
        let changes = changes
            .into_iter()
            .map(|(path, edit)| {
                if !edit_path(&path)
                    || edit
                        .move_path
                        .as_deref()
                        .is_some_and(|path| !edit_path(path))
                    || edit
                        .diff
                        .as_deref()
                        .is_some_and(|text| !safe_edit_text(text))
                    || edit
                        .content
                        .as_deref()
                        .is_some_and(|text| !safe_edit_text(text))
                {
                    return None;
                }
                Some(EditChange { path, edit })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(OperationPayload::Edit { changes })
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn command_credential_flags(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let arguments: Vec<_> = lower
        .split_ascii_whitespace()
        .map(|word| word.trim_matches(['\'', '"']))
        .collect();
    arguments.iter().any(|argument| {
        let name = argument.split_once('=').map_or(*argument, |(name, _)| name);
        matches!(
            name,
            "--password"
                | "--passwd"
                | "--pass"
                | "--auth"
                | "--authorization"
                | "--token"
                | "--access-token"
                | "--oauth2-bearer"
                | "--secret"
                | "--client-secret"
                | "--api-key"
        )
    }) || arguments
        .windows(2)
        .any(|pair| matches!(pair[0], "-u" | "--user") && pair[1].contains(':'))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum EditAction {
    Add,
    Delete,
    Update,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Deserialize, Serialize)]
struct NativeFileChange {
    #[serde(rename = "type")]
    action: EditAction,
    #[serde(alias = "unified_diff", skip_serializing_if = "Option::is_none")]
    diff: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    move_path: Option<String>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Deserialize, Serialize)]
pub struct EditChange {
    pub path: String,
    #[serde(flatten)]
    edit: NativeFileChange,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Serialize)]
#[serde(untagged)]
enum OperationPayload {
    Mcp(serde_json::Map<String, serde_json::Value>),
    Edit {
        changes: Vec<EditChange>,
    },
    Command {
        recorded_invocation: RecordedInvocation,
        #[serde(skip)]
        confirmed_failure: bool,
    },
    ClaudeEdit(ClaudeEditDetail),
    OpenCodeEdit(OpenCodeEditDetail),
    PiEdit(PiEditDetail),
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl OperationPayload {
    fn encode(&self, terminal: bool) -> Result<String, ()> {
        let encoded = serde_json::to_string(self).map_err(|_| ())?;
        if encoded.len() > MAX_ROW {
            return Err(());
        }
        if !terminal {
            return Ok(encoded);
        }
        let display = match self {
            Self::Mcp(fields) => serde_json::to_string_pretty(fields).map_err(|_| ())?,
            Self::Edit { changes } => display_edit_changes(changes),
            Self::Command {
                recorded_invocation,
                ..
            } => serde_json::to_string(recorded_invocation).map_err(|_| ())?,
            Self::ClaudeEdit(edit) => edit.display(),
            Self::OpenCodeEdit(edit) => edit.display(),
            Self::PiEdit(edit) => edit.display(),
        };
        serde_json::to_string(&display).map_err(|_| ())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
/// One verified Claude Code file-edit tool_use, bounded for disclosure.
/// Every revealed string is a truncated prefix of at most
/// `MAX_EDIT_TEXT_BYTES` with an explicit marker; credential-shaped or
/// otherwise unsafe text withholds the entire payload.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClaudeEditDetail {
    tool: String,
    file_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    old_string: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_string: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    edits: Option<Vec<ClaudeEditPair>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    truncated: bool,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct ClaudeEditPair {
    old_string: String,
    new_string: String,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl ClaudeEditDetail {
    fn display(&self) -> String {
        let action = match self.tool.as_str() {
            "Write" | "write" => "Wrote",
            "Edit" | "edit" => "Edited",
            _ => "Multi-edited",
        };
        let mut text = format!("{action} {}", self.file_path);
        if let Some(content) = &self.content {
            text.push('\n');
            text.push_str(content);
        }
        if let (Some(old), Some(new)) = (&self.old_string, &self.new_string) {
            text.push('\n');
            text.push_str(old);
            text.push_str("\n→\n");
            text.push_str(new);
        }
        for pair in self.edits.as_deref().unwrap_or_default() {
            text.push('\n');
            text.push_str(&pair.old_string);
            text.push_str("\n→\n");
            text.push_str(&pair.new_string);
        }
        if self.truncated {
            text.push_str("\n(edited detail was truncated)");
        }
        text
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
/// One verified native OpenCode patch, bounded for disclosure. Each revealed
/// path is a truncated prefix of at most 512 bytes with an
/// explicit marker; credential-shaped or otherwise unsafe text withholds the
/// entire payload.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OpenCodeEditDetail {
    files: Vec<String>,
    reported_files: u16,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    truncated: bool,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
/// One bounded Pi `write` or `edit` toolCall. The exact native call is
/// displayed as a proposal; its tool result is not treated as proof that the
/// filesystem change completed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PiEditDetail {
    tool: String,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(rename = "oldText", skip_serializing_if = "Option::is_none")]
    old_text: Option<String>,
    #[serde(rename = "newText", skip_serializing_if = "Option::is_none")]
    new_text: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    truncated: bool,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl PiEditDetail {
    fn display(&self) -> String {
        let mut text = format!("Pi {} target {}", self.tool, self.path);
        if let Some(content) = &self.content {
            text.push('\n');
            text.push_str(content);
        }
        if let (Some(old), Some(new)) = (&self.old_text, &self.new_text) {
            text.push('\n');
            text.push_str(old);
            text.push_str("\n→\n");
            text.push_str(new);
        }
        if self.truncated {
            text.push_str("\n(edit preview was truncated)");
        }
        text
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl OpenCodeEditDetail {
    fn display(&self) -> String {
        let mut text = format!(
            "Recorded {} changed paths (diffs and add/delete counts unavailable)",
            self.reported_files
        );
        for path in &self.files {
            text.push('\n');
            text.push_str(path);
        }
        if self.truncated {
            text.push_str("\n(file list was truncated)");
        }
        text
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
/// Extracts one bounded edit payload from a verified Claude tool_use input.
/// Recognition is shared with the adapter through the protocol summary
/// helper, so detail is only revealed for a tool_use whose edit counts were
/// already reported. Any unsupported or unsafe shape yields `None`.
fn claude_edit_detail(name: &str, input: Option<&serde_json::Value>) -> Option<ClaudeEditDetail> {
    let fields = input?.as_object()?;
    agenturm_kernel::claude_file_edit_summary(name, input)?;
    let file_path = fields
        .get("file_path")
        .and_then(serde_json::Value::as_str)?;
    if !edit_path(file_path) {
        return None;
    }
    let mut detail = ClaudeEditDetail {
        tool: name.to_owned(),
        file_path: file_path.to_owned(),
        content: None,
        old_string: None,
        new_string: None,
        edits: None,
        truncated: false,
    };
    match name.to_ascii_lowercase().as_str() {
        "write" => {
            let content = bounded_edit_text(fields.get("content")?.as_str()?)?;
            detail.truncated = content.1;
            detail.content = Some(content.0);
        }
        "edit" => {
            let old = bounded_edit_text(fields.get("old_string")?.as_str()?)?;
            let new = bounded_edit_text(fields.get("new_string")?.as_str()?)?;
            detail.truncated = old.1 || new.1;
            detail.old_string = Some(old.0);
            detail.new_string = Some(new.0);
        }
        "multiedit" => {
            let edits = fields.get("edits")?.as_array()?;
            let mut pairs = Vec::new();
            let mut bytes = 0;
            for edit in edits {
                let old = bounded_edit_text(edit.get("old_string")?.as_str()?)?;
                let new = bounded_edit_text(edit.get("new_string")?.as_str()?)?;
                if bytes + old.0.len() + new.0.len() > MAX_ROW {
                    detail.truncated = true;
                    break;
                }
                bytes += old.0.len() + new.0.len();
                detail.truncated |= old.1 || new.1;
                pairs.push(ClaudeEditPair {
                    old_string: old.0,
                    new_string: new.0,
                });
            }
            if pairs.is_empty() {
                return None;
            }
            detail.edits = Some(pairs);
        }
        _ => return None,
    }
    Some(detail)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn pi_edit_detail(name: &str, input: &serde_json::Value) -> Option<PiEditDetail> {
    let fields = input.as_object()?;
    let path = fields.get("path")?.as_str()?;
    if !edit_path(path) {
        return None;
    }
    let tool = name.to_ascii_lowercase();
    let mut detail = PiEditDetail {
        tool: tool.clone(),
        path: path.to_owned(),
        content: None,
        old_text: None,
        new_text: None,
        truncated: false,
    };
    match tool.as_str() {
        "write" => {
            let content = bounded_edit_text(fields.get("content")?.as_str()?)?;
            detail.truncated = content.1;
            detail.content = Some(content.0);
        }
        "edit" => {
            let old = bounded_edit_text(fields.get("oldText")?.as_str()?)?;
            let new = bounded_edit_text(fields.get("newText")?.as_str()?)?;
            detail.truncated = old.1 || new.1;
            detail.old_text = Some(old.0);
            detail.new_text = Some(new.0);
        }
        _ => return None,
    }
    Some(detail)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn pi_operation_id(value: &str) -> Option<String> {
    if valid_id(value) {
        return Some(value.to_owned());
    }
    let (call, item) = value.split_once('|')?;
    let call_suffix = call.strip_prefix("call_")?;
    let item_suffix = item
        .strip_prefix("fc_")
        .or_else(|| item.strip_prefix("ctc_"))?;
    if call_suffix.is_empty() || item_suffix.is_empty() || !valid_id(call) || !valid_id(item) {
        return None;
    }
    Some(format!("pi-call/{}", hash(value.as_bytes())))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
/// Truncates to the edit text bound on a character boundary and applies the
/// shared preview safety filter. The flag reports whether text was cut.
fn bounded_edit_text(text: &str) -> Option<(String, bool)> {
    let (prefix, truncated) = if text.len() <= MAX_EDIT_TEXT_BYTES {
        (text, false)
    } else {
        let mut end = MAX_EDIT_TEXT_BYTES;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        (&text[..end], true)
    };
    if prefix.is_empty() {
        return None;
    }
    let filtered = bounded_text_preview(prefix.to_owned(), MAX_EDIT_TEXT_BYTES).ok()?;
    Some((filtered, truncated))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn display_edit_changes(changes: &[EditChange]) -> String {
    changes
        .iter()
        .map(EditChange::display)
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl EditChange {
    fn display(&self) -> String {
        let action = match self.edit.action {
            EditAction::Add => "Added",
            EditAction::Delete => "Deleted",
            EditAction::Update if self.edit.move_path.is_some() => "Moved",
            EditAction::Update => "Updated",
        };
        let mut text = format!("{action} {}", self.path);
        if let Some(path) = &self.edit.move_path {
            text.push_str(" → ");
            text.push_str(path);
        }
        for body in [self.edit.diff.as_deref(), self.edit.content.as_deref()]
            .into_iter()
            .flatten()
        {
            text.push('\n');
            text.push_str(body);
        }
        text
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn edit_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && !path.chars().any(char::is_control)
        && safe_edit_text(path)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn safe_edit_text(text: &str) -> bool {
    text.is_empty()
        || bounded_text_preview(text.to_owned(), MAX_ROW)
            .ok()
            .as_deref()
            == Some(text)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn present_payload_value<'de, D>(deserializer: D) -> Result<Option<serde_json::Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    serde_json::Value::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeHeader {
    session_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeUserRow {
    #[serde(rename = "type")]
    kind: String,
    uuid: Option<String>,
    session_id: String,
    #[serde(rename = "agentId")]
    worker_id: Option<String>,
    #[serde(default)]
    is_meta: bool,
    timestamp: String,
    message: ClaudeMessage,
}

#[derive(Deserialize)]
struct ClaudeMessage {
    content: UserContent,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
/// One Claude assistant row under edit-detail verification. Native Claude
/// rows carry many extra fields, so like `ClaudeUserRow` this reads only the
/// bound fields and ignores the rest; every extracted value is re-checked
/// against the selection before disclosure.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeOperationRow {
    #[serde(rename = "type")]
    kind: String,
    uuid: Option<String>,
    session_id: String,
    #[serde(rename = "agentId")]
    worker_id: Option<String>,
    #[serde(default)]
    is_meta: bool,
    timestamp: String,
    message: ClaudeOperationMessage,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Deserialize)]
struct ClaudeOperationMessage {
    content: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct KiroUserRow {
    timestamp: String,
    payload: KiroUserPayload,
}

#[derive(Deserialize)]
struct KiroUserPayload {
    #[serde(rename = "type")]
    kind: String,
    source: Option<String>,
    content: UserContent,
}

#[derive(Deserialize)]
struct PiHeader {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    #[serde(rename = "sessionId")]
    session_id: Option<String>,
    #[serde(rename = "agentId")]
    agent_id: Option<String>,
}

#[derive(Deserialize)]
struct RowId {
    id: Option<String>,
}

#[derive(Deserialize)]
struct UserRow {
    #[serde(rename = "type")]
    kind: String,
    timestamp: String,
    message: UserMessage,
}

#[derive(Deserialize)]
struct UserMessage {
    role: String,
    content: UserContent,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum UserContent {
    Text(String),
    Blocks(Vec<TextBlock>),
}

#[derive(Deserialize)]
struct TextBlock {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
}

fn text_preview(content: UserContent) -> Result<String, String> {
    let text = match content {
        UserContent::Text(text) => text,
        UserContent::Blocks(blocks) => blocks
            .into_iter()
            .filter(|block| matches!(block.kind.as_str(), "text" | "input_text"))
            .filter_map(|block| block.text)
            .collect::<Vec<_>>()
            .join("\n"),
    };
    bounded_local_prompt(text, MAX_TEXT_BYTES)
}

fn source_member_path(root: &Path, harness: Harness) -> PathBuf {
    if harness == Harness::Generic {
        root.join("source.txt")
    } else {
        root.to_path_buf()
    }
}

fn open_member(path: &Path, harness: Harness) -> Result<(File, FileIdentity), String> {
    let unavailable = "cannot open the configured source member without following links";
    let plain = harness == Harness::Generic;
    if !path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::RootDir | Component::Normal(_)))
        || (!plain
            && harness != Harness::OpenCode
            && path.extension().and_then(|extension| extension.to_str()) != Some("jsonl"))
    {
        return Err(if plain {
            "Content preview requires one configured source.txt file".into()
        } else {
            "Content preview requires one configured JSONL file".into()
        });
    }
    RegularFile::open_no_follow(path)
        .map(RegularFile::into_parts)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::InvalidInput {
                "Content preview requires a singly linked regular file".into()
            } else {
                unavailable.into()
            }
        })
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 160
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn valid_operation_id(id: &str) -> bool {
    if valid_id(id) {
        return true;
    }
    id.strip_prefix("pi-call/").is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Opens the exact configured source and computes the existing grant binding.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn bind(
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    kind: Option<OperationDetailKind>,
) -> Result<BoundSource, String> {
    let registry = ContentProviderRegistry::bundled();
    bind_with_registry(&registry, resolver, source_id, kind)
}

pub fn bind_with_registry(
    registry: &ContentProviderRegistry,
    resolver: &SourceResolver<'_>,
    source_id: &ExtensionId,
    kind: Option<OperationDetailKind>,
) -> Result<BoundSource, String> {
    BoundSource::open_with_kind(registry, resolver, source_id, kind)
}
impl BoundSource {
    pub fn scope(&self) -> &ContentGrantScope {
        &self.scope
    }
    pub fn label(&self) -> &'static str {
        self.harness.label()
    }
}

pub use reveal_fenced as reveal_user;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use reveal_operation_fenced as reveal_operation;

#[cfg(test)]
mod codex_guardian_tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            use std::io::ErrorKind;
            static NEXT: AtomicU64 = AtomicU64::new(0);
            loop {
                let candidate = std::env::temp_dir().join(format!(
                    "agenturm-guardian-proof-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed),
                ));
                match std::fs::create_dir(&candidate) {
                    Ok(()) => {
                        return Self(
                            std::fs::canonicalize(&candidate)
                                .expect("canonicalize guardian proof scratch root"),
                        );
                    }
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("create guardian proof scratch root: {error}"),
                }
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn exact_open_inode_and_checkpoint_cannot_authorize_guardian_content() {
        let scratch = Scratch::new();
        let large_header = format!(
            r#"{{"id":"same-thread","source":"cli","base_instructions":"{}"}}"#,
            "x".repeat(20 * 1024)
        );
        let oversized_header = format!(
            r#"{{"id":"same-thread","source":"cli","base_instructions":"{}"}}"#,
            "x".repeat(MAX_HEADER)
        );
        for (index, (payload, permitted_worker)) in [
            (large_header.as_str(), Some(None)),
            (oversized_header.as_str(), None),
            (r#"{"id":"same-thread","source":"cli"}"#, Some(None)),
            (
                r#"{"id":"worker-thread","session_id":"root-thread","source":{"subagent":{"thread_spawn":{"parent_thread_id":"root-thread"}}}}"#,
                Some(Some("worker-thread")),
            ),
            (
                r#"{"id":"same-thread","thread_source":"guardian_review","source":"cli"}"#,
                None,
            ),
            (
                r#"{"id":"worker-thread","session_id":"root-thread","source":{"subagent":{"thread_spawn":{"parent_thread_id":"different-root"}}}}"#,
                None,
            ),
            (
                r#"{"id":"same-thread","thread_source":"guardian_review","thread_source":"cli"}"#,
                None,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let header = format!("{{\"type\":\"session_meta\",\"payload\":{payload}}}\n");
            let bytes =
                format!("{header}{{\"type\":\"event_msg\",\"payload\":\"private fixture\"}}\n");
            let path = scratch.0.join(format!("guardian-proof-{index}.jsonl"));
            let mut writer = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .unwrap();
            writer.write_all(bytes.as_bytes()).unwrap();
            drop(writer);
            let (file, stamp) = open_member(&path, Harness::Codex).unwrap();
            let header_digest = hash(header.as_bytes());
            let generation =
                hash(format!("{}:{}:{header_digest}", stamp.device(), stamp.inode()).as_bytes());
            let cursor = format!(
                "v2:{}:{}:{}:{}:{header_digest}:{generation}:turn",
                stamp.device(),
                stamp.inode(),
                bytes.len(),
                hash(bytes.as_bytes())
            );
            let mut source = BoundSource {
                file,
                stamp,
                scope: ContentGrantScope::new(
                    ExtensionId::parse("harness.codex.fixture").unwrap(),
                    ContentKind::CodexUserText,
                    [1; 32],
                ),
                harness: Harness::Codex,
                source_path: path.clone(),
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                operation_kind: None,
                opencode_stamp: None,
            };
            let result = source.verified_prefix(&cursor);
            std::fs::remove_file(path).unwrap();
            match permitted_worker {
                Some(expected_worker) => assert!(matches!(
                    result.unwrap().header,
                    Header::Codex { thread_id, worker_id }
                        if thread_id == if expected_worker.is_some() { "worker-thread" } else { "same-thread" }
                            && worker_id.as_deref() == expected_worker
                )),
                None => assert!(matches!(result, Err(error) if error == SOURCE_CHANGED)),
            }
        }
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod cf11_cf12_operation_proof_tests {
    use super::*;
    use serde_json::{Value, json};

    const TIME: &str = "2026-11-20T12:00:00Z";

    fn make_prefix(header: Value, rows: &[Value], harness: Harness) -> (VerifiedPrefix, String) {
        let mut bytes = serde_json::to_vec(&header).unwrap();
        bytes.push(b'\n');
        let header_len = bytes.len();
        for row in rows {
            bytes.extend(serde_json::to_vec(row).unwrap());
            bytes.push(b'\n');
        }
        let header_digest = hash(&bytes[..header_len]);
        let generation = hash(format!("7:11:{header_digest}").as_bytes());
        let cursor = format!(
            "v2:7:11:{}:{}:{header_digest}:{generation}:turn",
            bytes.len(),
            hash(&bytes)
        );
        let proof = cursor_proof(&cursor).unwrap().unwrap();
        let parsed_header = match harness {
            Harness::Pi => Header::Pi(serde_json::from_slice(&bytes[..header_len]).unwrap()),
            Harness::Claude => Header::Claude(
                serde_json::from_slice::<ClaudeHeader>(&bytes[..header_len])
                    .unwrap()
                    .session_id,
            ),
            _ => unreachable!(),
        };
        (
            VerifiedPrefix {
                bytes,
                cursor: proof,
                header: parsed_header,
                header_len,
            },
            cursor,
        )
    }

    fn evidence(cursor: &str, timestamp: &str) -> CodexOperationEvidence {
        CodexOperationEvidence {
            cursor: cursor.to_owned(),
            admitted_cursor: cursor.to_owned(),
            turn_id: "turn-1".into(),
            observed_at_unix_ns: observed_timestamp(timestamp).unwrap(),
            digest: None,
            files: None,
        }
    }

    fn stale_receipt(cursor: &str) -> String {
        let mut fields = cursor.split(':').map(str::to_owned).collect::<Vec<_>>();
        fields[4] = "0".repeat(64);
        fields.join(":")
    }

    fn pi_selection(generation: &str, operation_id: &str) -> CodexOperationSelection<'static> {
        CodexOperationSelection {
            session_id: "pi-session",
            worker_id: None,
            event_id: Box::leak(
                format!("pi:{generation}:assistant-row:file-change-0").into_boxed_str(),
            ),
            revision: 0,
            operation_id: Box::leak(operation_id.to_owned().into_boxed_str()),
            turn_id: Some("turn-1"),
        }
    }

    #[test]
    fn pi_edit_reveal_requires_exact_admitted_assistant_tool_and_summary() {
        let args = json!({"path":"src/routes.rs","oldText":"before","newText":"after"});
        let row = json!({"type":"message","id":"assistant-row","timestamp":TIME,
        "message":{"role":"assistant","content":[
            {"type":"toolCall","id":"call_1|fc_1","name":"edit","arguments":args}
        ]}});
        let (prefix, cursor) = make_prefix(
            json!({"type":"session","id":"pi-session"}),
            std::slice::from_ref(&row),
            Harness::Pi,
        );
        let summary = agenturm_kernel::pi_file_change("edit", Some(&args)).unwrap();
        let operation = operation_definition(Harness::Pi, OperationDetailKind::Edit).unwrap();
        let mut proof = evidence(&cursor, TIME);
        proof.digest = Some(summary.digest.clone());
        proof.files = Some(summary.files);
        // Pi's compound native call/item identity is committed as a namespaced
        // digest by both the adapter and private-content verifier.
        let operation_id = pi_operation_id("call_1|fc_1").unwrap();
        let selection = pi_selection(&prefix.cursor.generation, &operation_id);
        let payload = prefix
            .operation_payload(OperationDetailKind::Edit, &operation, &selection, &proof)
            .unwrap();
        assert!(matches!(payload, OperationPayload::PiEdit(_)));
        let output: String = serde_json::from_str(&payload.encode(true).unwrap()).unwrap();
        assert!(output.starts_with("Pi edit target src/routes.rs"));

        let wrong_operation = pi_selection(&prefix.cursor.generation, "other-call");
        assert!(
            prefix
                .operation_payload(
                    OperationDetailKind::Edit,
                    &operation,
                    &wrong_operation,
                    &proof
                )
                .is_err()
        );
        let wrong_index = CodexOperationSelection {
            event_id: Box::leak(
                format!(
                    "pi:{}:assistant-row:file-change-1",
                    prefix.cursor.generation
                )
                .into_boxed_str(),
            ),
            ..selection
        };
        assert!(
            prefix
                .operation_payload(OperationDetailKind::Edit, &operation, &wrong_index, &proof)
                .is_err()
        );

        let mut changed_summary = proof.clone();
        changed_summary.digest = Some("0".repeat(64));
        assert!(
            prefix
                .operation_payload(
                    OperationDetailKind::Edit,
                    &operation,
                    &selection,
                    &changed_summary
                )
                .is_err()
        );

        let mismatched_session = CodexOperationSelection {
            session_id: "another-session",
            ..selection
        };
        assert!(
            prefix
                .operation_payload(
                    OperationDetailKind::Edit,
                    &operation,
                    &mismatched_session,
                    &proof
                )
                .is_err()
        );
    }

    #[test]
    fn pi_edit_reveal_withholds_unsafe_inputs_and_stale_receipts() {
        let unsafe_args = json!({"path":"src/main.rs","oldText":"before",
            "newText":"token=ghp_123456789012345678901234567890"});
        let row = json!({"type":"message","id":"assistant-row","timestamp":TIME,
        "message":{"role":"assistant","content":[
            {"type":"toolCall","id":"call_1|fc_1","name":"edit","arguments":unsafe_args}
        ]}});
        let (unsafe_prefix, cursor) = make_prefix(
            json!({"type":"session","id":"pi-session"}),
            &[row],
            Harness::Pi,
        );
        let summary = agenturm_kernel::pi_file_change("edit", Some(&unsafe_args)).unwrap();
        let operation = operation_definition(Harness::Pi, OperationDetailKind::Edit).unwrap();
        let mut proof = evidence(&cursor, TIME);
        proof.digest = Some(summary.digest);
        proof.files = Some(summary.files);
        let operation_id = pi_operation_id("call_1|fc_1").unwrap();
        let selection = pi_selection(&unsafe_prefix.cursor.generation, &operation_id);
        assert!(
            unsafe_prefix
                .operation_payload(OperationDetailKind::Edit, &operation, &selection, &proof)
                .is_err()
        );

        let mut stale = proof.clone();
        stale.admitted_cursor = stale_receipt(&stale.admitted_cursor);
        assert!(
            unsafe_prefix
                .operation_payload(OperationDetailKind::Edit, &operation, &selection, &stale)
                .is_err()
        );
    }

    fn pi_mcp_selection(
        generation: &str,
        row: &str,
        index: usize,
        operation_id: &str,
    ) -> CodexOperationSelection<'static> {
        CodexOperationSelection {
            session_id: "pi-session",
            worker_id: None,
            event_id: Box::leak(format!("pi:{generation}:{row}:tool-{index}").into_boxed_str()),
            revision: 0,
            operation_id: Box::leak(operation_id.to_owned().into_boxed_str()),
            turn_id: Some("turn-1"),
        }
    }

    #[test]
    fn pi_mcp_reveal_requires_exact_admitted_tool_row_and_cursor() {
        let arguments = json!({"query":"private query"});
        let row = json!({"type":"message","id":"assistant-row","timestamp":TIME,
        "message":{"role":"assistant","content":[
            {"type":"toolCall","id":"call_1|ctc_1","name":"mcp__catalog__search","arguments":arguments}
        ]}});
        let (prefix, cursor) = make_prefix(
            json!({"type":"session","id":"pi-session"}),
            std::slice::from_ref(&row),
            Harness::Pi,
        );
        let operation = operation_definition(Harness::Pi, OperationDetailKind::PiMcp).unwrap();
        let selection = pi_mcp_selection(
            &prefix.cursor.generation,
            "assistant-row",
            0,
            &pi_operation_id("call_1|ctc_1").unwrap(),
        );
        let proof = evidence(&cursor, TIME);
        let OperationPayload::Mcp(fields) = prefix
            .operation_payload(OperationDetailKind::PiMcp, &operation, &selection, &proof)
            .unwrap()
        else {
            panic!("expected verified MCP payload");
        };
        assert_eq!(fields.get("arguments"), Some(&arguments));

        let wrong_session = CodexOperationSelection {
            session_id: "other-session",
            ..selection
        };
        let wrong_call =
            pi_mcp_selection(&prefix.cursor.generation, "assistant-row", 0, "wrong-call");
        let wrong_index = pi_mcp_selection(
            &prefix.cursor.generation,
            "assistant-row",
            1,
            &pi_operation_id("call_1|ctc_1").unwrap(),
        );
        let wrong_row = pi_mcp_selection(
            &prefix.cursor.generation,
            "other-row",
            0,
            &pi_operation_id("call_1|ctc_1").unwrap(),
        );
        for rejected in [wrong_session, wrong_call, wrong_index, wrong_row] {
            assert!(
                prefix
                    .operation_payload(OperationDetailKind::PiMcp, &operation, &rejected, &proof)
                    .is_err()
            );
        }

        let mut stale = proof.clone();
        stale.admitted_cursor = stale_receipt(&stale.admitted_cursor);
        assert!(
            prefix
                .operation_payload(OperationDetailKind::PiMcp, &operation, &selection, &stale)
                .is_err()
        );
        let mut wrong_time = proof.clone();
        wrong_time.observed_at_unix_ns += 1;
        assert!(
            prefix
                .operation_payload(
                    OperationDetailKind::PiMcp,
                    &operation,
                    &selection,
                    &wrong_time
                )
                .is_err()
        );

        let changed_name = json!({"type":"message","id":"assistant-row","timestamp":TIME,
        "message":{"role":"assistant","content":[
            {"type":"toolCall","id":"call_1|ctc_1","name":"private_tool","arguments":arguments}
        ]}});
        let (changed, changed_cursor) = make_prefix(
            json!({"type":"session","id":"pi-session"}),
            &[changed_name],
            Harness::Pi,
        );
        let changed_proof = evidence(&changed_cursor, TIME);
        assert!(
            changed
                .operation_payload(
                    OperationDetailKind::PiMcp,
                    &operation,
                    &pi_mcp_selection(
                        &changed.cursor.generation,
                        "assistant-row",
                        0,
                        &pi_operation_id("call_1|ctc_1").unwrap()
                    ),
                    &changed_proof
                )
                .is_err()
        );
    }

    #[test]
    fn pi_mcp_reveal_rejects_workers_and_ambiguous_native_rows() {
        let row = json!({"type":"message","id":"assistant-row","timestamp":TIME,
        "message":{"role":"assistant","content":[
            {"type":"toolCall","id":"call_1|ctc_1","name":"mcp__catalog__search","arguments":{"q":"private"}}
        ]}});
        let operation = operation_definition(Harness::Pi, OperationDetailKind::PiMcp).unwrap();
        let (worker, worker_cursor) = make_prefix(
            json!({"type":"session","id":"pi-session","agentId":"worker-1"}),
            std::slice::from_ref(&row),
            Harness::Pi,
        );
        let worker_proof = evidence(&worker_cursor, TIME);
        let worker_selection = pi_mcp_selection(
            &worker.cursor.generation,
            "assistant-row",
            0,
            &pi_operation_id("call_1|ctc_1").unwrap(),
        );
        assert!(
            worker
                .operation_payload(
                    OperationDetailKind::PiMcp,
                    &operation,
                    &worker_selection,
                    &worker_proof
                )
                .is_err()
        );

        let (ambiguous, ambiguous_cursor) = make_prefix(
            json!({"type":"session","id":"pi-session"}),
            &[row.clone(), row],
            Harness::Pi,
        );
        let ambiguous_proof = evidence(&ambiguous_cursor, TIME);
        let ambiguous_selection = pi_mcp_selection(
            &ambiguous.cursor.generation,
            "assistant-row",
            0,
            &pi_operation_id("call_1|ctc_1").unwrap(),
        );
        assert!(
            ambiguous
                .operation_payload(
                    OperationDetailKind::PiMcp,
                    &operation,
                    &ambiguous_selection,
                    &ambiguous_proof
                )
                .is_err()
        );
    }

    fn claude_selection(
        generation: &str,
        uuid: &str,
        offset: u32,
        call_id: &str,
    ) -> CodexOperationSelection<'static> {
        let native = hash(uuid.as_bytes())[..32].to_owned();
        CodexOperationSelection {
            session_id: "claude-session",
            worker_id: None,
            event_id: Box::leak(format!("claude:{generation}:{native}:mcp-use-1").into_boxed_str()),
            revision: offset,
            operation_id: Box::leak(hash(call_id.as_bytes())[..32].to_owned().into_boxed_str()),
            turn_id: Some("turn-1"),
        }
    }

    #[test]
    fn claude_mcp_reveal_extracts_only_the_selected_verified_tool_use() {
        let call_id = "toolu_123";
        let row = json!({"type":"assistant","sessionId":"claude-session","uuid":"assistant-uuid",
        "timestamp":TIME,"message":{"content":[
            {"type":"text","text":"unrelated"},
            {"type":"tool_use","id":call_id,"name":"mcp__server__lookup",
             "input":{"query":"exact input"}}
        ]}});
        let header = json!({"sessionId":"claude-session"});
        let header_bytes = serde_json::to_vec(&header).unwrap();
        let offset = (header_bytes.len() + 1) as u32;
        let (prefix, cursor) = make_prefix(header, &[row], Harness::Claude);
        let selection =
            claude_selection(&prefix.cursor.generation, "assistant-uuid", offset, call_id);
        let operation = operation_definition(Harness::Claude, OperationDetailKind::Mcp).unwrap();
        let proof = evidence(&cursor, TIME);
        let payload = prefix
            .operation_payload(OperationDetailKind::Mcp, &operation, &selection, &proof)
            .unwrap();
        let OperationPayload::Mcp(fields) = payload else {
            panic!("expected MCP payload");
        };
        assert_eq!(
            fields.get("arguments"),
            Some(&json!({"query":"exact input"}))
        );
        assert_eq!(operation.grant, ContentKind::ClaudeMcpPayload);
        assert_ne!(operation.grant, ContentKind::CodexMcpPayload);

        let wrong_call = claude_selection(
            &prefix.cursor.generation,
            "assistant-uuid",
            offset,
            "different-call",
        );
        assert!(
            prefix
                .operation_payload(OperationDetailKind::Mcp, &operation, &wrong_call, &proof)
                .is_err()
        );
        let wrong_index = CodexOperationSelection {
            event_id: Box::leak(
                selection
                    .event_id
                    .replace("mcp-use-1", "mcp-use-0")
                    .into_boxed_str(),
            ),
            ..selection
        };
        assert!(
            prefix
                .operation_payload(OperationDetailKind::Mcp, &operation, &wrong_index, &proof)
                .is_err()
        );
    }

    #[test]
    fn claude_mcp_reveal_rejects_wrong_native_role_name_and_mutated_receipt() {
        let call_id = "toolu_123";
        let row = json!({"type":"assistant","sessionId":"claude-session","uuid":"assistant-uuid",
        "timestamp":TIME,"message":{"content":[
            {"type":"text","text":"unrelated"},
            {"type":"tool_use","id":call_id,"name":"mcp__server__lookup",
             "input":{"query":"exact input"}}
        ]}});
        let header = json!({"sessionId":"claude-session"});
        let header_bytes = serde_json::to_vec(&header).unwrap();
        let offset = (header_bytes.len() + 1) as u32;
        let (prefix, cursor) = make_prefix(header, std::slice::from_ref(&row), Harness::Claude);
        let selection =
            claude_selection(&prefix.cursor.generation, "assistant-uuid", offset, call_id);
        let operation = operation_definition(Harness::Claude, OperationDetailKind::Mcp).unwrap();
        let proof = evidence(&cursor, TIME);
        let mut stale = proof.clone();
        stale.admitted_cursor = stale_receipt(&stale.admitted_cursor);
        assert!(
            prefix
                .operation_payload(OperationDetailKind::Mcp, &operation, &selection, &stale)
                .is_err()
        );

        let worker_row = json!({"type":"assistant","sessionId":"claude-session","agentId":"worker",
        "uuid":"assistant-uuid","timestamp":TIME,"message":{"content":[
            {"type":"text","text":"unrelated"},
            {"type":"tool_use","id":call_id,"name":"mcp__server__lookup",
             "input":{"query":"exact input"}}
        ]}});
        let (worker_prefix, worker_cursor) = make_prefix(
            json!({"sessionId":"claude-session"}),
            &[worker_row],
            Harness::Claude,
        );
        let worker_selection = claude_selection(
            &worker_prefix.cursor.generation,
            "assistant-uuid",
            offset,
            call_id,
        );
        assert!(
            worker_prefix
                .operation_payload(
                    OperationDetailKind::Mcp,
                    &operation,
                    &worker_selection,
                    &evidence(&worker_cursor, TIME)
                )
                .is_err()
        );

        let non_mcp_row = json!({"type":"assistant","sessionId":"claude-session","uuid":"assistant-uuid",
        "timestamp":TIME,"message":{"content":[
            {"type":"text","text":"unrelated"},
            {"type":"tool_use","id":call_id,"name":"Bash",
             "input":{"command":"secret"}}
        ]}});
        let (non_mcp_prefix, non_mcp_cursor) = make_prefix(
            json!({"sessionId":"claude-session"}),
            &[non_mcp_row],
            Harness::Claude,
        );
        assert!(
            non_mcp_prefix
                .operation_payload(
                    OperationDetailKind::Mcp,
                    &operation,
                    &claude_selection(
                        &non_mcp_prefix.cursor.generation,
                        "assistant-uuid",
                        offset,
                        call_id,
                    ),
                    &evidence(&non_mcp_cursor, TIME)
                )
                .is_err()
        );
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[allow(dead_code)]
#[path = "../../../../applications/agenturm-app/tests/support/macos_fixtures.rs"]
mod macos_fixtures_test_support;

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod portable_prompt_proof_tests {
    use super::*;
    use crate::macos_fixtures_test_support::*;
    use agenturm_kernel::{Observation, ObservationIdentity, ObservationKind, ObservationStore};
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    const BASE_NS: u64 = 1_795_176_000_000_000_000;
    const FEATURES: [&str; 2] = ["source-adapter/1", "configured-root/1"];

    struct PromptCase {
        provider: &'static str,
        source_id: &'static str,
        event_id: String,
        session_id: &'static str,
        worker_id: Option<&'static str>,
        turn_id: String,
        observed_at_unix_ns: u64,
        revision: u32,
        prompt: &'static str,
    }

    fn assert_canonical_fixture_root(root: &FixtureRoot) {
        assert_eq!(
            root.root().to_path_buf(),
            root.root().canonicalize().expect("canonical fixture root"),
            "trusted synthetic fixture root must be canonical"
        );
    }

    struct PromptFixture {
        root: FixtureRoot,
        store: Store,
        cursors: BTreeMap<String, String>,
    }

    impl PromptFixture {
        fn build() -> Self {
            let root = FixtureRoot::build();
            assert_canonical_fixture_root(&root);
            let db = root.root().join("prompt-history.sqlite");
            Self {
                store: Store::open_collector(&db).unwrap(),
                root,
                cursors: BTreeMap::new(),
            }
        }

        fn commit_foreign(
            &mut self,
            source_id: &str,
            event_id: &str,
            session_id: &str,
            turn_id: &str,
            observed_at_unix_ns: u64,
        ) {
            use agenturm_kernel::{
                Observation, ObservationIdentity, ObservationKind, ObservationStore,
            };
            let previous = self.cursors.get(source_id).cloned();
            let next = format!(
                "v2:{source_id}:{}:{}:{}:{}:fixture-next",
                previous.as_deref().unwrap_or("initial"),
                "d".repeat(64),
                "e".repeat(64),
                "f".repeat(64),
            );
            let source = ExtensionId::parse(source_id).unwrap();
            let mut identity = ObservationIdentity::session(session_id);
            identity.turn_id = Some(turn_id.to_owned());
            ObservationStore::commit(
                &mut self.store,
                source_id,
                previous.as_deref(),
                &next,
                &[Observation {
                    harness_id: source,
                    event_id: event_id.to_owned(),
                    revision: 0,
                    identity,
                    observed_at_unix_ns,
                    kind: ObservationKind::Message {
                        role: "user".into(),
                    },
                }],
            )
            .unwrap();
            self.cursors.insert(source_id.to_owned(), next);
        }

        fn resolver(&self) -> impl Fn(&ExtensionId) -> Result<ResolvedSource, String> + '_ {
            let root = &self.root;
            move |id| {
                let entry = root
                    .providers()
                    .into_iter()
                    .find(|entry| entry.source_id == id.as_str())
                    .ok_or_else(|| "source is not configured".to_owned())?;
                Ok(ResolvedSource {
                    source_id: entry.source_id.into(),
                    plugin_id: entry.plugin_id.into(),
                    plugin_host: root.root().join("plugin-host"),
                    adapter: root.root().join("adapter"),
                    artifact_sha256: Some("a".repeat(64)),
                    features: Some(FEATURES.iter().map(|feature| (*feature).into()).collect()),
                    source_root: root.source_root(entry.provider),
                })
            }
        }

        fn seed(&mut self, provider: &str) -> PromptCase {
            match provider {
                "opencode" => self.seed_opencode(),
                "codex" | "claude" | "pi" | "kiro" => self.seed_jsonl(provider),
                other => panic!("unknown fixture provider {other}"),
            }
        }

        fn seed_jsonl(&mut self, provider: &str) -> PromptCase {
            let entry = self.root.provider(provider);
            let path = self.root.source_root(provider);
            let bytes = fs::read(&path).unwrap();
            let metadata = fs::metadata(&path).unwrap();
            let header_end = bytes
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(bytes.len(), |index| index + 1);
            let header = &bytes[..header_end];
            let header_digest = hash(header);
            let generation =
                hash(format!("{}:{}:{header_digest}", metadata.dev(), metadata.ino()).as_bytes());
            let cursor = format!(
                "v2:{}:{}:{}:{}:{header_digest}:{generation}:fixture",
                metadata.dev(),
                metadata.ino(),
                bytes.len(),
                hash(&bytes)
            );
            let (event_id, turn_id, observed_at_unix_ns, revision, worker_id) = match entry.provider
            {
                "pi" => (
                    format!("pi:{generation}:{PI_TURN}:message"),
                    PI_TURN.to_owned(),
                    BASE_NS,
                    0,
                    None,
                ),
                "kiro" => (
                    format!("kiro:{generation}:{KIRO_TURN}:message"),
                    KIRO_TURN.to_owned(),
                    BASE_NS,
                    0,
                    None,
                ),
                "codex" => {
                    let (offset, row) = line_rows(&bytes)
                        .into_iter()
                        .find(|(_, row)| {
                            row["type"] == "event_msg"
                                && row["payload"]["item"]["type"] == "UserMessage"
                        })
                        .expect("codex fixture user message");
                    let timestamp = row["timestamp"].as_str().expect("codex timestamp");
                    (
                        format!("codex:{generation}:{offset}:message"),
                        CODEX_TURN.to_owned(),
                        timestamp_ns(timestamp),
                        0,
                        None,
                    )
                }
                "claude" => {
                    let (offset, row) = line_rows(&bytes)
                        .into_iter()
                        .find(|(_, row)| row["type"] == "user" && row["uuid"] == CLAUDE_TURN)
                        .expect("claude fixture user message");
                    let timestamp = row["timestamp"].as_str().expect("claude timestamp");
                    let native = hash(CLAUDE_TURN.as_bytes())[..32].to_owned();
                    (
                        format!("claude:{generation}:{native}:message"),
                        native,
                        timestamp_ns(timestamp),
                        u32::try_from(offset).unwrap(),
                        None,
                    )
                }
                _ => unreachable!(),
            };
            let mut identity = ObservationIdentity::session(entry.session_id);
            identity.worker_id = worker_id.map(str::to_owned);
            identity.turn_id = Some(turn_id.clone());
            ObservationStore::commit(
                &mut self.store,
                entry.source_id,
                None,
                &cursor,
                &[Observation {
                    harness_id: ExtensionId::parse(entry.source_id).unwrap(),
                    event_id: event_id.clone(),
                    revision,
                    identity,
                    observed_at_unix_ns,
                    kind: ObservationKind::Message {
                        role: "user".into(),
                    },
                }],
            )
            .unwrap();
            self.cursors
                .insert(entry.source_id.to_owned(), cursor.clone());
            PromptCase {
                provider: entry.provider,
                source_id: entry.source_id,
                event_id,
                session_id: entry.session_id,
                worker_id,
                turn_id,
                observed_at_unix_ns,
                revision,
                prompt: entry.prompt,
            }
        }

        fn seed_opencode(&mut self) -> PromptCase {
            let entry = self.root.provider("opencode");
            let path = self.root.source_root("opencode");
            let batch =
                agenturm_opencode_harness::poll(&path, entry.source_id, "", 256, 1024 * 1024)
                    .unwrap();
            let cursor = batch["cursor"]
                .as_str()
                .expect("opencode cursor")
                .to_owned();
            let record = batch["records"]
                .as_array()
                .expect("opencode records")
                .iter()
                .find(|record| {
                    record["kind"] == "message"
                        && record["payload"]["role"] == "user"
                        && record["identity"]["session_id"] == OPENCODE_SESSION
                })
                .unwrap_or_else(|| panic!("missing opencode user row: {batch}"));
            let event_id = record["event_id"].as_str().unwrap().to_owned();
            let revision = u32::try_from(record["revision"].as_u64().unwrap()).unwrap();
            let turn_id = record["identity"]["turn_id"]
                .as_str()
                .expect("opencode user turn")
                .to_owned();
            let observed_at_unix_ns = record["time_ns"].as_str().unwrap().parse::<u64>().unwrap();
            let worker_id = record["identity"]["worker_id"].as_str().map(str::to_owned);
            let mut identity = ObservationIdentity::session(OPENCODE_SESSION);
            identity.worker_id = worker_id;
            identity.turn_id = Some(turn_id.clone());
            ObservationStore::commit(
                &mut self.store,
                entry.source_id,
                None,
                &cursor,
                &[Observation {
                    harness_id: ExtensionId::parse(entry.source_id).unwrap(),
                    event_id: event_id.clone(),
                    revision,
                    identity,
                    observed_at_unix_ns,
                    kind: ObservationKind::Message {
                        role: "user".into(),
                    },
                }],
            )
            .unwrap();
            self.cursors
                .insert(entry.source_id.to_owned(), cursor.clone());
            PromptCase {
                provider: "opencode",
                source_id: entry.source_id,
                event_id,
                session_id: entry.session_id,
                worker_id: None,
                turn_id,
                observed_at_unix_ns,
                revision,
                prompt: entry.prompt,
            }
        }
    }

    fn line_rows(bytes: &[u8]) -> Vec<(usize, serde_json::Value)> {
        let mut offset = 0;
        let mut rows = Vec::new();
        for line in bytes.split_inclusive(|byte| *byte == b'\n') {
            if let Ok(row) = serde_json::from_slice::<serde_json::Value>(line) {
                rows.push((offset, row));
            }
            offset += line.len();
        }
        rows
    }

    fn timestamp_ns(value: &str) -> u64 {
        u64::try_from(
            OffsetDateTime::parse(value, &Rfc3339)
                .unwrap()
                .unix_timestamp_nanos(),
        )
        .unwrap()
    }

    fn selection<'a>(
        case: &'a PromptCase,
        reference: &'a PromptReference,
        session_id: Option<&'a str>,
        history_identity: Option<&'a str>,
    ) -> PromptSelection<'a> {
        PromptSelection {
            session_id: session_id.or(Some(case.session_id)),
            worker_id: case.worker_id,
            event_id: &reference.event_id,
            revision: reference.revision,
            snapshot_id: reference.snapshot_id,
            history_identity: history_identity.or(reference.history_identity.as_deref()),
        }
    }

    #[test]
    fn fixture_prompts_verify_through_portable_surface_without_grants() {
        let mut fixture = PromptFixture::build();
        let cases = ["codex", "claude", "pi", "opencode", "kiro"]
            .into_iter()
            .map(|provider| fixture.seed(provider))
            .collect::<Vec<_>>();
        let resolver = fixture.resolver();
        let history_identity = fixture.store.history_identity().unwrap();
        for case in &cases {
            let source = ExtensionId::parse(case.source_id).unwrap();
            let references = list_for_worker(
                &fixture.store,
                &resolver,
                &source,
                case.session_id,
                case.worker_id,
            )
            .unwrap_or_else(|error| panic!("{} list failed: {error}", case.provider));
            assert_eq!(references.len(), 1, "{}", case.provider);
            let reference = &references[0];
            assert_eq!(reference.event_id, case.event_id, "{}", case.provider);
            assert_eq!(reference.revision, case.revision, "{}", case.provider);
            assert_eq!(reference.turn_id, case.turn_id, "{}", case.provider);
            assert_eq!(
                reference.observed_at_unix_ns, case.observed_at_unix_ns,
                "{}",
                case.provider
            );
            assert_eq!(
                reference.history_identity.as_deref(),
                Some(history_identity.as_str()),
                "{}",
                case.provider
            );
            assert!(reference.snapshot_id.is_some(), "{}", case.provider);

            let mut verified = false;
            with_selected_prompt(
                &fixture.store,
                &resolver,
                &source,
                selection(case, reference, None, None),
                |prompt| {
                    assert_eq!(prompt.text, case.prompt, "{}", case.provider);
                    assert_eq!(prompt.session_id, case.session_id, "{}", case.provider);
                    assert_eq!(
                        prompt.worker_id.as_deref(),
                        case.worker_id,
                        "{}",
                        case.provider
                    );
                    assert_eq!(prompt.turn_id, case.turn_id, "{}", case.provider);
                    assert_eq!(
                        prompt.observed_at_unix_ns, case.observed_at_unix_ns,
                        "{}",
                        case.provider
                    );
                    assert_ne!(prompt.source_binding, [0; 32], "{}", case.provider);
                    let encoded = serde_json::to_value(prompt).unwrap();
                    let fields = encoded.as_object().unwrap();
                    assert_eq!(fields.len(), 6, "{}", case.provider);
                    assert!(fields.contains_key("text"), "{}", case.provider);
                    for private in [
                        "changes",
                        "provider_detail",
                        "recorded_invocation",
                        "arguments",
                        "result",
                    ] {
                        assert!(!fields.contains_key(private), "{}", case.provider);
                    }
                    verified = true;
                },
            )
            .unwrap_or_else(|error| panic!("{} verify failed: {error}", case.provider));
            assert!(verified, "{}", case.provider);

            let mut output = Vec::new();
            reveal_selected_prompt(
                &fixture.store,
                &resolver,
                &source,
                selection(case, reference, None, None),
                &mut output,
            )
            .unwrap_or_else(|error| panic!("{} reveal failed: {error}", case.provider));
            assert_eq!(
                serde_json::from_slice::<String>(&output).unwrap(),
                case.prompt,
                "{}",
                case.provider
            );

            let mut legacy = false;
            with_verified_prompt(
                &fixture.store,
                &resolver,
                &source,
                Some(case.session_id),
                &reference.event_id,
                reference.revision,
                |prompt| {
                    assert_eq!(prompt.text, case.prompt, "{}", case.provider);
                    legacy = true;
                },
            )
            .unwrap_or_else(|error| panic!("{} legacy verify failed: {error}", case.provider));
            assert!(legacy, "{}", case.provider);

            // The prompt surface needs no approval and must not create one.
            let registry = ContentProviderRegistry::bundled();
            let scope = BoundSource::open(&registry, &resolver, &source)
                .unwrap()
                .scope()
                .clone();
            assert!(
                fixture
                    .store
                    .current_content_grant(&scope)
                    .unwrap()
                    .is_none(),
                "{}",
                case.provider
            );

            // Wrong owner/session/worker must not reach the callback.
            assert!(
                list_for_worker(
                    &fixture.store,
                    &resolver,
                    &source,
                    "another-session-003",
                    case.worker_id,
                )
                .unwrap()
                .is_empty(),
                "{}",
                case.provider
            );
            if case.worker_id.is_none() {
                assert!(
                    list_for_worker(
                        &fixture.store,
                        &resolver,
                        &source,
                        case.session_id,
                        Some("wrong-worker-003"),
                    )
                    .unwrap()
                    .is_empty(),
                    "{}",
                    case.provider
                );
                let mut called = false;
                let error = with_selected_prompt(
                    &fixture.store,
                    &resolver,
                    &source,
                    selection(case, reference, Some("another-session-003"), None),
                    |_| {
                        called = true;
                    },
                )
                .unwrap_err();
                assert!(!called, "{}", case.provider);
                assert!(
                    error.contains("selected revision is unavailable"),
                    "{}: {error}",
                    case.provider
                );
                assert!(!error.contains(case.prompt), "{}", case.provider);

                let mut called = false;
                let error = with_selected_prompt(
                    &fixture.store,
                    &resolver,
                    &source,
                    PromptSelection {
                        session_id: Some(case.session_id),
                        worker_id: Some("wrong-worker-003"),
                        event_id: &reference.event_id,
                        revision: reference.revision,
                        snapshot_id: reference.snapshot_id,
                        history_identity: reference.history_identity.as_deref(),
                    },
                    |_| {
                        called = true;
                    },
                )
                .unwrap_err();
                assert!(!called, "{}", case.provider);
                assert!(
                    error.contains("selected revision is unavailable"),
                    "{}: {error}",
                    case.provider
                );
                assert!(!error.contains(case.prompt), "{}", case.provider);
            }

            let mut called = false;
            let wrong_history = "0".repeat(32);
            let error = with_selected_prompt(
                &fixture.store,
                &resolver,
                &source,
                selection(case, reference, None, Some(&wrong_history)),
                |_| {
                    called = true;
                },
            )
            .unwrap_err();
            assert!(!called, "{}", case.provider);
            assert!(
                error.contains("different history"),
                "{}: {error}",
                case.provider
            );
        }

        // The duplicate Codex/Claude session ID stays source-scoped.
        let claude = cases.iter().find(|case| case.provider == "claude").unwrap();
        let codex = cases.iter().find(|case| case.provider == "codex").unwrap();
        let codex_references = list_for_worker(
            &fixture.store,
            &resolver,
            &ExtensionId::parse(codex.source_id).unwrap(),
            codex.session_id,
            None,
        )
        .unwrap();
        let mut called = false;
        let error = with_selected_prompt(
            &fixture.store,
            &resolver,
            &ExtensionId::parse(claude.source_id).unwrap(),
            PromptSelection {
                session_id: Some(claude.session_id),
                worker_id: None,
                event_id: &codex_references[0].event_id,
                revision: codex_references[0].revision,
                snapshot_id: None,
                history_identity: None,
            },
            |_| {
                called = true;
            },
        )
        .unwrap_err();
        assert!(!called);
        assert!(
            error.contains("selected revision is unavailable"),
            "{error}"
        );
        assert!(!error.contains(codex.prompt));
    }

    #[test]
    fn fixture_same_length_mutation_is_rejected_before_callback() {
        let mut fixture = PromptFixture::build();
        let case = fixture.seed("pi");
        let resolver = fixture.resolver();
        let source = ExtensionId::parse(case.source_id).unwrap();
        let references =
            list_for_worker(&fixture.store, &resolver, &source, case.session_id, None).unwrap();
        let reference = &references[0];
        let path = fixture.root.source_root("pi");
        let bytes = fs::read(&path).unwrap();
        let needle = PI_SENTINEL.as_bytes();
        let at = bytes
            .windows(needle.len())
            .position(|window| window == needle)
            .unwrap();
        let mut mutated = bytes;
        mutated[at + needle.len() - 1] = b'9';
        fs::write(&path, mutated).unwrap();

        let mut called = false;
        let mut output = Vec::new();
        let error = reveal_selected_prompt(
            &fixture.store,
            &resolver,
            &source,
            PromptSelection {
                session_id: Some(case.session_id),
                worker_id: None,
                event_id: &reference.event_id,
                revision: reference.revision,
                snapshot_id: reference.snapshot_id,
                history_identity: reference.history_identity.as_deref(),
            },
            &mut output,
        )
        .map(|()| {
            called = true;
        })
        .unwrap_err();
        assert!(!called);
        assert!(output.is_empty(), "mutation must not leak private bytes");
        assert!(!error.contains(PI_SENTINEL));
        assert!(error.contains("no longer matches"), "{error}");
    }

    #[test]
    fn registered_adapters_fail_closed_on_replaced_sources_and_foreign_event_ids() {
        for provider in ["codex", "claude", "pi", "opencode", "kiro"] {
            let mut fixture = PromptFixture::build();
            let case = fixture.seed(provider);
            let other_provider = if provider == "pi" { "claude" } else { "pi" };
            let other = fixture.root.provider(other_provider);
            fixture.commit_foreign(
                other.source_id,
                &case.event_id,
                other.session_id,
                &format!("{other_provider}-foreign-turn"),
                BASE_NS,
            );
            let source = ExtensionId::parse(case.source_id).unwrap();
            let other_source = ExtensionId::parse(other.source_id).unwrap();
            let reference = {
                let resolver = fixture.resolver();
                let references = list_for_worker(
                    &fixture.store,
                    &resolver,
                    &source,
                    case.session_id,
                    case.worker_id,
                )
                .unwrap_or_else(|error| panic!("{provider} list failed: {error}"));
                assert_eq!(references.len(), 1, "{provider}");
                assert_eq!(references[0].event_id, case.event_id, "{provider}");

                // The same recorded event ID under another provider must never
                // become readable through that provider.
                let foreign_list = list_for_worker(
                    &fixture.store,
                    &resolver,
                    &other_source,
                    other.session_id,
                    None,
                );
                match foreign_list {
                    Ok(rows) => assert!(
                        rows.iter().all(|row| row.event_id != case.event_id),
                        "{provider}: foreign event ID listed under {other_provider}"
                    ),
                    Err(error) => assert!(!error.contains(case.prompt), "{provider}: {error}"),
                }
                let mut output = Vec::new();
                let error = reveal_selected_prompt(
                    &fixture.store,
                    &resolver,
                    &other_source,
                    PromptSelection {
                        session_id: Some(other.session_id),
                        worker_id: None,
                        event_id: &case.event_id,
                        revision: 0,
                        snapshot_id: None,
                        history_identity: None,
                    },
                    &mut output,
                )
                .unwrap_err();
                assert!(output.is_empty(), "{provider}");
                assert!(!error.contains(case.prompt), "{provider}: {error}");
                references[0].clone()
            };

            // Replace the source with a new inode carrying identical bytes.
            if provider == "opencode" {
                let replaced = fixture.root.variant_replaced_db();
                fixture.root = replaced;
            } else {
                let path = fixture.root.source_root(provider);
                let bytes = fs::read(&path).unwrap();
                let replacement = path.with_extension("replaced");
                fs::write(&replacement, &bytes).unwrap();
                fs::rename(&replacement, &path).unwrap();
            }
            let resolver = fixture.resolver();
            let list_after = list_for_worker(
                &fixture.store,
                &resolver,
                &source,
                case.session_id,
                case.worker_id,
            );
            match list_after {
                Ok(rows) => assert!(
                    rows.is_empty(),
                    "{provider}: replaced source still listed {} rows",
                    rows.len()
                ),
                Err(error) => assert!(!error.contains(case.prompt), "{provider}: {error}"),
            }
            let mut output = Vec::new();
            let error = reveal_selected_prompt(
                &fixture.store,
                &resolver,
                &source,
                PromptSelection {
                    session_id: Some(case.session_id),
                    worker_id: case.worker_id,
                    event_id: &reference.event_id,
                    revision: reference.revision,
                    snapshot_id: reference.snapshot_id,
                    history_identity: reference.history_identity.as_deref(),
                },
                &mut output,
            )
            .unwrap_err();
            assert!(
                output.is_empty(),
                "{provider}: replaced source leaked bytes"
            );
            assert!(!error.contains(case.prompt), "{provider}: {error}");
        }
    }

    #[test]
    fn changed_source_grant_scope_and_revocation_fail_closed() {
        let mut fixture = PromptFixture::build();
        let case = fixture.seed("pi");
        let source = ExtensionId::parse(case.source_id).unwrap();
        let registry = ContentProviderRegistry::bundled();
        let scope_a = {
            let resolver_a = fixture.resolver();
            BoundSource::open(&registry, &resolver_a, &source)
                .unwrap()
                .scope()
                .clone()
        };
        let grant = fixture.store.grant_content(&scope_a).unwrap();
        assert!(
            fixture
                .store
                .current_content_grant(&scope_a)
                .unwrap()
                .is_some()
        );
        fixture
            .store
            .verify_content_grant(&scope_a, &grant)
            .unwrap();

        let scope_b = {
            let resolver_b = |id: &ExtensionId| -> Result<ResolvedSource, String> {
                let entry = fixture
                    .root
                    .providers()
                    .into_iter()
                    .find(|entry| entry.source_id == id.as_str())
                    .ok_or_else(|| "source is not configured".to_owned())?;
                Ok(ResolvedSource {
                    source_id: entry.source_id.into(),
                    plugin_id: entry.plugin_id.into(),
                    plugin_host: fixture.root.root().join("plugin-host"),
                    adapter: fixture.root.root().join("adapter"),
                    artifact_sha256: Some("b".repeat(64)),
                    features: Some(FEATURES.iter().map(|feature| (*feature).into()).collect()),
                    source_root: fixture.root.source_root(entry.provider),
                })
            };
            BoundSource::open(&registry, &resolver_b, &source)
                .unwrap()
                .scope()
                .clone()
        };
        assert_ne!(scope_a, scope_b);
        assert!(
            fixture
                .store
                .current_content_grant(&scope_b)
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            fixture.store.verify_content_grant(&scope_b, &grant),
            Err(agenturm_store::StoreError::StaleContentGrant)
        ));

        assert!(
            fixture
                .store
                .revoke_content(&source, scope_a.kind())
                .unwrap()
        );
        assert!(
            fixture
                .store
                .current_content_grant(&scope_a)
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            fixture.store.verify_content_grant(&scope_a, &grant),
            Err(agenturm_store::StoreError::StaleContentGrant)
        ));
        // Local prompts stay grant-free but still require exact committed bytes;
        // revoking a source grant does not authorize cached/foreign text.
        let resolver = fixture.resolver();
        let mut output = Vec::new();
        reveal_selected_prompt(
            &fixture.store,
            &resolver,
            &source,
            PromptSelection {
                session_id: Some(case.session_id),
                worker_id: case.worker_id,
                event_id: &format!("generation-unknown:{}", case.turn_id),
                revision: 0,
                snapshot_id: None,
                history_identity: None,
            },
            &mut output,
        )
        .unwrap_err();
        assert!(output.is_empty());
        assert!(!output_contains(&output, case.prompt));
    }

    fn output_contains(output: &[u8], prompt: &str) -> bool {
        String::from_utf8_lossy(output).contains(prompt)
    }

    #[test]
    fn fixture_symlinked_source_and_truncated_tail_are_rejected() {
        for variant in ["symlink", "truncated"] {
            let mut fixture = PromptFixture::build();
            let case = fixture.seed("pi");
            let resolver = fixture.resolver();
            let source = ExtensionId::parse(case.source_id).unwrap();
            let references =
                list_for_worker(&fixture.store, &resolver, &source, case.session_id, None).unwrap();
            let reference = &references[0];
            let path = fixture.root.source_root("pi");
            let original_len = fs::metadata(&path).unwrap().len();
            if variant == "symlink" {
                let real = path.with_extension("jsonl.real");
                fs::rename(&path, &real).unwrap();
                std::os::unix::fs::symlink(&real, &path).unwrap();
                assert!(
                    fs::symlink_metadata(&path)
                        .unwrap()
                        .file_type()
                        .is_symlink()
                );
            } else {
                fs::OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_len(original_len / 2)
                    .unwrap();
                assert!(fs::metadata(&path).unwrap().len() < original_len);
            }
            let mut called = false;
            let mut output = Vec::new();
            let error = reveal_selected_prompt(
                &fixture.store,
                &resolver,
                &source,
                PromptSelection {
                    session_id: Some(case.session_id),
                    worker_id: None,
                    event_id: &reference.event_id,
                    revision: reference.revision,
                    snapshot_id: reference.snapshot_id,
                    history_identity: reference.history_identity.as_deref(),
                },
                &mut output,
            )
            .map(|()| {
                called = true;
            })
            .unwrap_err();
            assert!(!called, "{variant}");
            assert!(output.is_empty(), "{variant}");
            assert!(!error.contains(PI_SENTINEL), "{variant}");
            if variant == "symlink" {
                assert!(
                    error.contains("without following links"),
                    "{variant}: {error}"
                );
            } else {
                assert!(error.contains("no longer matches"), "{variant}: {error}");
            }
        }
    }

    #[test]
    fn fixture_oversized_header_is_rejected_without_echoing_bytes() {
        let root = FixtureRoot::build();
        let oversized = root.variant_oversized_header();
        assert_canonical_fixture_root(&oversized);
        let entry = oversized.provider("codex");
        let path = oversized.source_root("codex");
        let bytes = fs::read(&path).unwrap();
        let metadata = fs::metadata(&path).unwrap();
        let header_end = bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len(), |index| index + 1);
        assert!(header_end > MAX_HEADER);
        let header = &bytes[..header_end];
        let header_digest = hash(header);
        let generation =
            hash(format!("{}:{}:{header_digest}", metadata.dev(), metadata.ino()).as_bytes());
        let cursor = format!(
            "v2:{}:{}:{}:{}:{header_digest}:{generation}:fixture",
            metadata.dev(),
            metadata.ino(),
            bytes.len(),
            hash(&bytes)
        );
        let (offset, row) = line_rows(&bytes)
            .into_iter()
            .find(|(_, row)| {
                row["type"] == "event_msg" && row["payload"]["item"]["type"] == "UserMessage"
            })
            .expect("codex fixture user message");
        let event_id = format!("codex:{generation}:{offset}:message");
        let db = oversized.root().join("oversized-history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let mut identity = ObservationIdentity::session(CODEX_SESSION);
        identity.turn_id = Some(CODEX_TURN.into());
        ObservationStore::commit(
            &mut store,
            entry.source_id,
            None,
            &cursor,
            &[Observation {
                harness_id: ExtensionId::parse(entry.source_id).unwrap(),
                event_id: event_id.clone(),
                revision: 0,
                identity,
                observed_at_unix_ns: timestamp_ns(row["timestamp"].as_str().unwrap()),
                kind: ObservationKind::Message {
                    role: "user".into(),
                },
            }],
        )
        .unwrap();
        let resolver = |id: &ExtensionId| -> Result<ResolvedSource, String> {
            if id.as_str() != entry.source_id {
                return Err("source is not configured".into());
            }
            Ok(ResolvedSource {
                source_id: entry.source_id.into(),
                plugin_id: entry.plugin_id.into(),
                plugin_host: oversized.root().join("plugin-host"),
                adapter: oversized.root().join("adapter"),
                artifact_sha256: Some("a".repeat(64)),
                features: Some(FEATURES.iter().map(|feature| (*feature).into()).collect()),
                source_root: path.clone(),
            })
        };
        let source = ExtensionId::parse(entry.source_id).unwrap();
        let mut called = false;
        let mut output = Vec::new();
        let error = reveal_selected_prompt(
            &store,
            &resolver,
            &source,
            PromptSelection {
                session_id: Some(CODEX_SESSION),
                worker_id: None,
                event_id: &event_id,
                revision: 0,
                snapshot_id: None,
                history_identity: None,
            },
            &mut output,
        )
        .map(|()| {
            called = true;
        })
        .unwrap_err();
        assert!(!called);
        assert!(output.is_empty());
        assert!(error.contains("no longer matches"), "{error}");
        assert!(!error.contains(CODEX_PROMPT));
        assert!(!error.contains("x".repeat(1024).as_str()));
    }

    #[test]
    fn registered_synthetic_provider_lists_and_reveals_through_registry() {
        let mut fixture = PromptFixture::build();
        let case = fixture.seed("pi");
        let path = fixture.root.source_root("pi");
        let plugin_id = "fixture.v2-h01-sixth";
        let source_id = "harness.v2-h01-sixth";
        let bytes = fs::read(&path).unwrap();
        let metadata = fs::metadata(&path).unwrap();
        let header_end = bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len(), |index| index + 1);
        let header_digest = hash(&bytes[..header_end]);
        let generation =
            hash(format!("{}:{}:{header_digest}", metadata.dev(), metadata.ino()).as_bytes());
        let cursor = format!(
            "v2:{}:{}:{}:{}:{header_digest}:{generation}:fixture",
            metadata.dev(),
            metadata.ino(),
            bytes.len(),
            hash(&bytes)
        );
        let event_id = format!("pi:{generation}:{PI_TURN}:message");
        let source = ExtensionId::parse(source_id).unwrap();
        let mut identity = ObservationIdentity::session(case.session_id);
        identity.turn_id = Some(PI_TURN.into());
        ObservationStore::commit(
            &mut fixture.store,
            source_id,
            None,
            &cursor,
            &[Observation {
                harness_id: source.clone(),
                event_id: event_id.clone(),
                revision: 0,
                identity,
                observed_at_unix_ns: BASE_NS,
                kind: ObservationKind::Message {
                    role: "user".into(),
                },
            }],
        )
        .unwrap();

        let plugin = ExtensionId::parse(plugin_id).unwrap();
        let mut registry = ContentProviderRegistry::new();
        registry
            .register(ContentProviderDescriptor::new(
                plugin.clone(),
                ContentProviderContract::Pi,
            ))
            .unwrap();
        let resolver = |id: &ExtensionId| -> Result<ResolvedSource, String> {
            if id != &source {
                return Err("source is not configured".into());
            }
            Ok(ResolvedSource {
                source_id: source_id.into(),
                plugin_id: plugin_id.into(),
                plugin_host: fixture.root.root().join("plugin-host"),
                adapter: fixture.root.root().join("adapter"),
                artifact_sha256: Some("a".repeat(64)),
                features: Some(FEATURES.iter().map(|feature| (*feature).into()).collect()),
                source_root: path.clone(),
            })
        };

        let references = list_with_registry(
            &registry,
            &fixture.store,
            &resolver,
            &source,
            case.session_id,
        )
        .unwrap();
        assert_eq!(references.len(), 1);
        assert_eq!(references[0].event_id, event_id);
        let reference = &references[0];
        let mut output = Vec::new();
        reveal_selected_prompt_with_registry(
            &registry,
            &fixture.store,
            &resolver,
            &source,
            PromptSelection {
                session_id: Some(case.session_id),
                worker_id: None,
                event_id: &reference.event_id,
                revision: reference.revision,
                snapshot_id: reference.snapshot_id,
                history_identity: reference.history_identity.as_deref(),
            },
            &mut output,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<String>(&output).unwrap(),
            case.prompt
        );

        let error =
            list_for_worker(&fixture.store, &resolver, &source, case.session_id, None).unwrap_err();
        assert_eq!(error, "Prompt preview requires a supported pinned source");
        assert!(!error.contains(PI_SENTINEL));
        let duplicate = registry
            .register(ContentProviderDescriptor::new(
                plugin,
                ContentProviderContract::Codex,
            ))
            .unwrap_err();
        assert_eq!(
            duplicate,
            format!("Content provider plugin ID is already registered: {plugin_id}")
        );
    }

    #[test]
    fn registered_generic_provider_lists_reveals_and_revokes_through_registry() {
        let mut fixture = PromptFixture::build();
        let plugin_id = "fixture.v2-h01-sixth";
        let source_id = "harness.v2-h01-sixth";
        let source = ExtensionId::parse(source_id).unwrap();
        let session_id = "sixth-session-003";
        let event_id = "sixth-event-1";
        let sentinel = "SIXTH_PRIVATE_SENTINEL_4d2b";
        let prompt = format!("synthetic sixth private prompt {sentinel}\n");
        let source_root = fixture.root.root().join("sixth-source");
        fs::create_dir_all(&source_root).unwrap();
        fs::write(
            source_root.join("source.txt"),
            format!("{prompt}\u{0007}\u{202e}"),
        )
        .unwrap();
        ObservationStore::commit(
            &mut fixture.store,
            source_id,
            None,
            "sixth-cursor-1",
            &[Observation {
                harness_id: source.clone(),
                event_id: event_id.into(),
                revision: 0,
                identity: ObservationIdentity::session(session_id),
                observed_at_unix_ns: BASE_NS,
                kind: ObservationKind::Message {
                    role: "user".into(),
                },
            }],
        )
        .unwrap();

        let plugin = ExtensionId::parse(plugin_id).unwrap();
        let mut registry = ContentProviderRegistry::new();
        registry
            .register(ContentProviderDescriptor::new(
                plugin,
                ContentProviderContract::Generic,
            ))
            .unwrap();
        let resolver = |id: &ExtensionId| -> Result<ResolvedSource, String> {
            if id != &source {
                return Err("source is not configured".into());
            }
            Ok(ResolvedSource {
                source_id: source_id.into(),
                plugin_id: plugin_id.into(),
                plugin_host: fixture.root.root().join("plugin-host"),
                adapter: fixture.root.root().join("adapter"),
                artifact_sha256: Some("a".repeat(64)),
                features: Some(FEATURES.iter().map(|feature| (*feature).into()).collect()),
                source_root: source_root.clone(),
            })
        };

        let references =
            list_with_registry(&registry, &fixture.store, &resolver, &source, session_id).unwrap();
        assert_eq!(references.len(), 1);
        assert_eq!(references[0].event_id, event_id);
        assert_eq!(references[0].turn_id, "");
        assert_eq!(references[0].observed_at_unix_ns, BASE_NS);
        assert!(
            !serde_json::to_string(&references)
                .unwrap()
                .contains(sentinel)
        );

        let reference = &references[0];
        let mut output = Vec::new();
        reveal_selected_prompt_with_registry(
            &registry,
            &fixture.store,
            &resolver,
            &source,
            PromptSelection {
                session_id: Some(session_id),
                worker_id: None,
                event_id: &reference.event_id,
                revision: reference.revision,
                snapshot_id: reference.snapshot_id,
                history_identity: reference.history_identity.as_deref(),
            },
            &mut output,
        )
        .unwrap();
        assert_eq!(serde_json::from_slice::<String>(&output).unwrap(), prompt);

        let denied =
            list_for_worker(&fixture.store, &resolver, &source, session_id, None).unwrap_err();
        assert_eq!(denied, "Prompt preview requires a supported pinned source");
        assert!(!denied.contains(sentinel));

        let scope = bind_with_registry(&registry, &resolver, &source, None)
            .unwrap()
            .scope()
            .clone();
        assert_eq!(scope.kind(), ContentKind::GenericUserText);
        let grant = fixture.store.grant_content(&scope).unwrap();
        fixture.store.verify_content_grant(&scope, &grant).unwrap();
        assert!(
            fixture
                .store
                .revoke_content(&source, ContentKind::GenericUserText)
                .unwrap()
        );
        assert!(
            fixture
                .store
                .current_content_grant(&scope)
                .unwrap()
                .is_none()
        );
        let error = bind_with_registry(
            &registry,
            &resolver,
            &source,
            Some(OperationDetailKind::Edit),
        )
        .err()
        .unwrap();
        assert!(error.contains("Operation details require"), "{error}");
        assert!(!error.contains(sentinel));

        fs::remove_file(source_root.join("source.txt")).unwrap();
        let error = list_with_registry(&registry, &fixture.store, &resolver, &source, session_id)
            .unwrap_err();
        assert!(!error.contains(sentinel));
    }

    struct GenericSourceFixture {
        fixture: PromptFixture,
        registry: ContentProviderRegistry,
        source: ExtensionId,
        source_root: PathBuf,
        events: Vec<String>,
    }

    impl GenericSourceFixture {
        fn new(source_bytes: &[u8], messages: usize) -> Self {
            let mut fixture = PromptFixture::build();
            let plugin_id = "fixture.v2-h01-sixth";
            let source_id = "harness.v2-h01-sixth";
            let session_id = "sixth-session-003";
            let source_root = fixture.root.root().join("sixth-source");
            fs::create_dir_all(&source_root).unwrap();
            fs::write(source_root.join("source.txt"), source_bytes).unwrap();
            let source = ExtensionId::parse(source_id).unwrap();
            let events = (1..=messages)
                .map(|index| format!("sixth-event-{index}"))
                .collect::<Vec<_>>();
            if !events.is_empty() {
                let rows = events
                    .iter()
                    .map(|event_id| Observation {
                        harness_id: source.clone(),
                        event_id: event_id.clone(),
                        revision: 0,
                        identity: ObservationIdentity::session(session_id),
                        observed_at_unix_ns: BASE_NS,
                        kind: ObservationKind::Message {
                            role: "user".into(),
                        },
                    })
                    .collect::<Vec<_>>();
                ObservationStore::commit(
                    &mut fixture.store,
                    source_id,
                    None,
                    "sixth-cursor-1",
                    &rows,
                )
                .unwrap();
            }
            let plugin = ExtensionId::parse(plugin_id).unwrap();
            let mut registry = ContentProviderRegistry::new();
            registry
                .register(ContentProviderDescriptor::new(
                    plugin,
                    ContentProviderContract::Generic,
                ))
                .unwrap();
            Self {
                fixture,
                registry,
                source,
                source_root,
                events,
            }
        }

        fn resolver(&self) -> impl Fn(&ExtensionId) -> Result<ResolvedSource, String> + '_ {
            let source_root = &self.source_root;
            move |id| {
                if id != &self.source {
                    return Err("source is not configured".into());
                }
                Ok(ResolvedSource {
                    source_id: "harness.v2-h01-sixth".into(),
                    plugin_id: "fixture.v2-h01-sixth".into(),
                    plugin_host: self.fixture.root.root().join("plugin-host"),
                    adapter: self.fixture.root.root().join("adapter"),
                    artifact_sha256: Some("a".repeat(64)),
                    features: Some(FEATURES.iter().map(|feature| (*feature).into()).collect()),
                    source_root: source_root.clone(),
                })
            }
        }

        fn list(&self) -> Result<Vec<PromptReference>, String> {
            list_with_registry(
                &self.registry,
                &self.fixture.store,
                &self.resolver(),
                &self.source,
                "sixth-session-003",
            )
        }

        fn reveal(&self, event_id: &str) -> Result<String, String> {
            let mut output = Vec::new();
            reveal_selected_prompt_with_registry(
                &self.registry,
                &self.fixture.store,
                &self.resolver(),
                &self.source,
                PromptSelection {
                    session_id: Some("sixth-session-003"),
                    worker_id: None,
                    event_id,
                    revision: 0,
                    snapshot_id: None,
                    history_identity: None,
                },
                &mut output,
            )?;
            Ok(serde_json::from_slice(&output).unwrap())
        }
    }

    #[test]
    fn generic_prompt_bounds_encoding_evidence_and_prior_commit_changes_are_explicit() {
        let oversized = vec![b'a'; MAX_TEXT_BYTES + 1];
        let case = GenericSourceFixture::new(&oversized, 1);
        assert_eq!(
            case.list().unwrap_err(),
            "Content is unavailable within the preview text limit"
        );
        assert_eq!(
            case.reveal(&case.events[0]).unwrap_err(),
            "Content is unavailable within the preview text limit"
        );

        let exact = vec![b'a'; MAX_TEXT_BYTES];
        let case = GenericSourceFixture::new(&exact, 1);
        assert_eq!(case.list().unwrap().len(), 1);
        assert_eq!(
            case.reveal(&case.events[0]).unwrap(),
            String::from_utf8(exact).unwrap()
        );

        for bytes in [b"".as_slice(), b"\x07\xe2\x80\xae".as_slice(), b"a\xff"] {
            let case = GenericSourceFixture::new(bytes, 1);
            assert_eq!(
                case.list().unwrap_err(),
                "Content is unavailable within the preview text limit"
            );
            assert_eq!(
                case.reveal(&case.events[0]).unwrap_err(),
                "Content is unavailable within the preview text limit"
            );
        }

        let case = GenericSourceFixture::new(b"unused prompt\n", 0);
        assert!(case.list().unwrap().is_empty());
        assert_eq!(case.reveal("sixth-event-1").unwrap_err(), NO_EVIDENCE);

        let case = GenericSourceFixture::new(b"two message prompt\n", 2);
        assert_eq!(
            case.list().unwrap_err(),
            "Generic prompt preview requires one committed user message"
        );
        assert_eq!(
            case.reveal(&case.events[0]).unwrap(),
            "two message prompt\n"
        );

        let case = GenericSourceFixture::new(b"committed prompt\n", 1);
        assert_eq!(case.reveal(&case.events[0]).unwrap(), "committed prompt\n");
        fs::write(
            case.source_root.join("source.txt"),
            b"changed after commit without observation\n",
        )
        .unwrap();
        assert_eq!(
            case.reveal(&case.events[0]).unwrap(),
            "changed after commit without observation\n"
        );
    }

    #[test]
    fn fixture_invalid_utf8_and_101_prompt_sequence_stay_exact() {
        // Invalid UTF-8 appended after a valid committed prompt refuses proof.
        let root = FixtureRoot::build();
        let invalid = root.variant_invalid_utf8();
        assert_canonical_fixture_root(&invalid);
        let entry = invalid.provider("pi");
        let path = invalid.source_root("pi");
        let bytes = fs::read(&path).unwrap();
        let metadata = fs::metadata(&path).unwrap();
        let header_end = bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len(), |index| index + 1);
        let header_digest = hash(&bytes[..header_end]);
        let generation =
            hash(format!("{}:{}:{header_digest}", metadata.dev(), metadata.ino()).as_bytes());
        let cursor = format!(
            "v2:{}:{}:{}:{}:{header_digest}:{generation}:fixture",
            metadata.dev(),
            metadata.ino(),
            bytes.len(),
            hash(&bytes)
        );
        let event_id = format!("pi:{generation}:{PI_TURN}:message");
        let db = invalid.root().join("invalid-history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let mut identity = ObservationIdentity::session(PI_SESSION);
        identity.turn_id = Some(PI_TURN.into());
        ObservationStore::commit(
            &mut store,
            entry.source_id,
            None,
            &cursor,
            &[Observation {
                harness_id: ExtensionId::parse(entry.source_id).unwrap(),
                event_id: event_id.clone(),
                revision: 0,
                identity,
                observed_at_unix_ns: BASE_NS,
                kind: ObservationKind::Message {
                    role: "user".into(),
                },
            }],
        )
        .unwrap();
        let resolver = |id: &ExtensionId| -> Result<ResolvedSource, String> {
            if id.as_str() != entry.source_id {
                return Err("source is not configured".into());
            }
            Ok(ResolvedSource {
                source_id: entry.source_id.into(),
                plugin_id: entry.plugin_id.into(),
                plugin_host: invalid.root().join("plugin-host"),
                adapter: invalid.root().join("adapter"),
                artifact_sha256: Some("a".repeat(64)),
                features: Some(FEATURES.iter().map(|feature| (*feature).into()).collect()),
                source_root: path.clone(),
            })
        };
        let mut output = Vec::new();
        let error = reveal_selected_prompt(
            &store,
            &resolver,
            &ExtensionId::parse(entry.source_id).unwrap(),
            PromptSelection {
                session_id: Some(PI_SESSION),
                worker_id: None,
                event_id: &event_id,
                revision: 0,
                snapshot_id: None,
                history_identity: None,
            },
            &mut output,
        )
        .unwrap_err();
        assert!(output.is_empty());
        assert!(error.contains("no longer matches"), "{error}");

        // P-003's 101-prompt Pi fixture lists and proves every exact prompt
        // including the deliberate timestamp tie at indices 50 and 51.
        let base = FixtureRoot::build();
        let many = base.prompts_101();
        assert_canonical_fixture_root(&many);
        let entry = many.provider("pi");
        let path = many.source_root("pi");
        let bytes = fs::read(&path).unwrap();
        let metadata = fs::metadata(&path).unwrap();
        let header_end = bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len(), |index| index + 1);
        let header_digest = hash(&bytes[..header_end]);
        let generation =
            hash(format!("{}:{}:{header_digest}", metadata.dev(), metadata.ino()).as_bytes());
        let cursor = format!(
            "v2:{}:{}:{}:{}:{header_digest}:{generation}:fixture",
            metadata.dev(),
            metadata.ino(),
            bytes.len(),
            hash(&bytes)
        );
        let db = many.root().join("prompts-101.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let expected_turn_ids = expected_101_turn_ids();
        let mut observations = Vec::new();
        for (index, turn_id) in expected_turn_ids.iter().enumerate() {
            let mut identity = ObservationIdentity::session(PI_SESSION);
            identity.turn_id = Some(turn_id.clone());
            observations.push(Observation {
                harness_id: ExtensionId::parse(entry.source_id).unwrap(),
                event_id: format!("pi:{generation}:{turn_id}:message"),
                revision: 0,
                identity,
                observed_at_unix_ns: timestamp_ns(&timestamp_101(index)),
                kind: ObservationKind::Message {
                    role: "user".into(),
                },
            });
        }
        ObservationStore::commit(&mut store, entry.source_id, None, &cursor, &observations)
            .unwrap();
        let resolver = |id: &ExtensionId| -> Result<ResolvedSource, String> {
            if id.as_str() != entry.source_id {
                return Err("source is not configured".into());
            }
            Ok(ResolvedSource {
                source_id: entry.source_id.into(),
                plugin_id: entry.plugin_id.into(),
                plugin_host: many.root().join("plugin-host"),
                adapter: many.root().join("adapter"),
                artifact_sha256: Some("a".repeat(64)),
                features: Some(FEATURES.iter().map(|feature| (*feature).into()).collect()),
                source_root: path.clone(),
            })
        };
        let source = ExtensionId::parse(entry.source_id).unwrap();
        let references = list_for_worker(&store, &resolver, &source, PI_SESSION, None).unwrap();
        assert_eq!(references.len(), 101);
        for (reference, expected_turn) in references.iter().zip(&expected_turn_ids) {
            assert_eq!(&reference.turn_id, expected_turn);
            let index = expected_turn
                .strip_prefix("prompt-")
                .unwrap()
                .parse::<usize>()
                .unwrap();
            let expected_prompt = format!("synthetic prompt {index:03} {PI_SENTINEL}-{index:03}");
            let mut prompt_seen = false;
            with_selected_prompt(
                &store,
                &resolver,
                &source,
                PromptSelection {
                    session_id: Some(PI_SESSION),
                    worker_id: None,
                    event_id: &reference.event_id,
                    revision: reference.revision,
                    snapshot_id: reference.snapshot_id,
                    history_identity: reference.history_identity.as_deref(),
                },
                |prompt| {
                    assert_eq!(prompt.text, expected_prompt);
                    prompt_seen = true;
                },
            )
            .unwrap();
            assert!(prompt_seen);
        }
        assert_eq!(
            references[50].observed_at_unix_ns, references[51].observed_at_unix_ns,
            "fixture tie must stay exact and deterministic"
        );
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod assistant_text_tests {
    use super::*;
    use agenturm_kernel::{Observation, ObservationIdentity, ObservationKind, ObservationStore};
    use std::fs;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "agenturm-content-assistant-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&root).unwrap();
            Self(fs::canonicalize(root).unwrap())
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct SyntheticAssistantProvider;

    impl SyntheticAssistantProvider {
        fn prove(
            &self,
            source_path: &Path,
            selection: &AssistantReplySelection<'_>,
            cancel: Option<&AtomicBool>,
        ) -> Result<ProvenAssistantReplyExcerpt, String> {
            if cancel.is_some_and(|cancel| cancel.load(Ordering::Acquire)) {
                return Err("cancelled".into());
            }
            let bytes = fs::read(source_path).map_err(|_| "source unavailable".to_owned())?;
            let document: serde_json::Value =
                serde_json::from_slice(&bytes).map_err(|_| "source is invalid".to_owned())?;
            if document.get("cursor").and_then(serde_json::Value::as_str) != Some(selection.cursor)
            {
                return Err("source changed".into());
            }
            let rows = document
                .get("messages")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| "source rows are missing".to_owned())?;
            let row = rows
                .iter()
                .find(|row| {
                    row.get("event_id").and_then(serde_json::Value::as_str)
                        == Some(selection.event_id)
                })
                .ok_or_else(|| "reply is missing".to_owned())?;
            if let Some(error) = row.get("error").and_then(serde_json::Value::as_str) {
                return Err(error.to_owned());
            }
            if row.get("turn_id").and_then(serde_json::Value::as_str) != Some(selection.turn_id)
                || row.get("revision").and_then(serde_json::Value::as_u64)
                    != Some(u64::from(selection.revision))
                || row
                    .get("observed_at_unix_ns")
                    .and_then(serde_json::Value::as_u64)
                    != Some(selection.observed_at_unix_ns)
            {
                return Err("reply identity mismatch".into());
            }
            let text = row
                .get("text")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "reply text is missing".to_owned())?
                .to_owned();
            let truncated = row
                .get("truncated")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let full_bytes = row
                .get("full_bytes")
                .and_then(serde_json::Value::as_u64)
                .map(|value| value as usize)
                .unwrap_or(text.len());
            let provider_limit_bytes = row
                .get("provider_limit_bytes")
                .and_then(serde_json::Value::as_u64)
                .map(|value| value as usize);
            let ending = row
                .get("ending")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let finality =
                if row.get("complete").and_then(serde_json::Value::as_bool) == Some(false) {
                    AssistantReplyFinality::Latest
                } else {
                    AssistantReplyFinality::Complete
                };
            Ok(ProvenAssistantReplyExcerpt {
                reply: ProvenAssistantReply {
                    text,
                    event_id: selection.event_id.to_owned(),
                    turn_id: selection.turn_id.to_owned(),
                    revision: selection.revision,
                    observed_at_unix_ns: selection.observed_at_unix_ns,
                    finality,
                    source_binding: format!("{:x}", Sha256::digest(&bytes)),
                },
                bounds: AssistantReplyBounds {
                    truncated,
                    full_bytes,
                    provider_limit_bytes,
                },
                ending,
            })
        }
    }

    impl AssistantTextProvider for SyntheticAssistantProvider {
        fn prove_reply(
            &self,
            source_path: &Path,
            selection: &AssistantReplySelection<'_>,
            cancel: Option<&AtomicBool>,
        ) -> Result<ProvenAssistantReply, String> {
            self.prove(source_path, selection, cancel)
                .map(|proven| proven.reply)
        }

        fn prove_reply_with_bounds(
            &self,
            source_path: &Path,
            selection: &AssistantReplySelection<'_>,
            cancel: Option<&AtomicBool>,
        ) -> Result<ProvenAssistantReplyWithBounds, String> {
            self.prove(source_path, selection, cancel).map(|proven| {
                ProvenAssistantReplyWithBounds {
                    reply: proven.reply,
                    bounds: proven.bounds,
                }
            })
        }

        fn prove_reply_excerpt(
            &self,
            source_path: &Path,
            selection: &AssistantReplySelection<'_>,
            cancel: Option<&AtomicBool>,
        ) -> Result<ProvenAssistantReplyExcerpt, String> {
            self.prove(source_path, selection, cancel)
        }

        fn verify_source(&self, source_path: &Path, source_binding: &str) -> Result<(), String> {
            let bytes = fs::read(source_path).map_err(|_| "source unavailable".to_owned())?;
            if format!("{:x}", Sha256::digest(&bytes)) != source_binding {
                return Err("source binding changed".into());
            }
            Ok(())
        }
    }

    const PLUGIN_ID: &str = "fixture.synthetic-assistant-provider";
    const SOURCE_ID: &str = "harness.synthetic-assistant";
    const SESSION_ID: &str = "synthetic-assistant-session";
    const TURN_ID: &str = "synthetic-assistant-turn";
    const ASSISTANT_SENTINEL: &str = "SYNTHETIC_ASSISTANT_PRIVATE_BODY_1f5c";
    const CURSOR: &str = "v2:1:2:3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc:opaque";

    struct Fixture {
        scratch: Scratch,
        source_root: PathBuf,
        source_path: PathBuf,
        store: Store,
        source: ExtensionId,
        plugin: ExtensionId,
    }

    impl Fixture {
        fn new(label: &str, source_json: serde_json::Value) -> Self {
            let scratch = Scratch::new(label);
            let source_root = scratch.0.join("synthetic-source");
            fs::create_dir(&source_root).unwrap();
            let source_path = source_root.join("source.txt");
            fs::write(&source_path, serde_json::to_vec(&source_json).unwrap()).unwrap();
            let store = Store::open_collector(scratch.0.join("history.sqlite")).unwrap();
            let source = ExtensionId::parse(SOURCE_ID).unwrap();
            let plugin = ExtensionId::parse(PLUGIN_ID).unwrap();
            Self {
                scratch,
                source_root,
                source_path,
                store,
                source,
                plugin,
            }
        }

        fn resolver(&self) -> impl Fn(&ExtensionId) -> Result<ResolvedSource, String> + use<> {
            let source = self.source.clone();
            let plugin_id = self.plugin.as_str().to_owned();
            let root = self.scratch.0.clone();
            let source_root = self.source_root.clone();
            move |id| {
                if id != &source {
                    return Err("source is not configured".into());
                }
                Ok(ResolvedSource {
                    source_id: SOURCE_ID.into(),
                    plugin_id: plugin_id.clone(),
                    plugin_host: root.join("plugin-host"),
                    adapter: root.join("adapter"),
                    artifact_sha256: Some("d".repeat(64)),
                    features: Some(vec!["source-adapter/1".into(), "configured-root/1".into()]),
                    source_root: source_root.clone(),
                })
            }
        }

        fn registry(&self, with_capability: bool) -> ContentProviderRegistry {
            let mut registry = ContentProviderRegistry::new();
            let descriptor = ContentProviderDescriptor::new(
                self.plugin.clone(),
                ContentProviderContract::Generic,
            );
            let descriptor = if with_capability {
                descriptor.with_assistant_text(Arc::new(SyntheticAssistantProvider))
            } else {
                descriptor
            };
            registry.register(descriptor).unwrap();
            registry
        }

        fn commit_messages(&mut self, rows: &[(&str, &str, &str, &str)]) {
            let observations = rows
                .iter()
                .map(|(event_id, turn_id, role, timestamp)| {
                    let mut identity = ObservationIdentity::session(SESSION_ID);
                    identity.turn_id = Some((*turn_id).to_owned());
                    Observation {
                        harness_id: self.source.clone(),
                        event_id: (*event_id).to_owned(),
                        revision: 0,
                        identity,
                        observed_at_unix_ns: (*timestamp).parse().unwrap(),
                        kind: ObservationKind::Message {
                            role: (*role).to_owned(),
                        },
                    }
                })
                .collect::<Vec<_>>();
            ObservationStore::commit(&mut self.store, SOURCE_ID, None, CURSOR, &observations)
                .unwrap();
            let _ = rows.len();
            let _ = &self.source_path;
        }
    }

    fn assistant_document(text: &str) -> serde_json::Value {
        assistant_document_with(text, serde_json::json!({}))
    }

    fn assistant_document_with(text: &str, extra: serde_json::Value) -> serde_json::Value {
        let mut row = serde_json::json!({
            "event_id": "synthetic:assistant-1",
            "turn_id": TURN_ID,
            "revision": 0,
            "observed_at_unix_ns": 200u64,
            "text": text,
        });
        if let (Some(row), Some(extra)) = (row.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                row.insert(key.clone(), value.clone());
            }
        }
        serde_json::json!({
            "cursor": CURSOR,
            "messages": [row],
        })
    }

    fn assistant_fixture(
        label: &str,
        source: serde_json::Value,
    ) -> (Fixture, ContentProviderRegistry, AssistantReference) {
        let mut fixture = Fixture::new(label, source);
        fixture.commit_messages(&[
            ("synthetic:user-1", TURN_ID, "user", "100"),
            ("synthetic:assistant-1", TURN_ID, "assistant", "200"),
        ]);
        let registry = fixture.registry(true);
        let resolver = fixture.resolver();
        let scope = bind_assistant_with_registry(&registry, &resolver, &fixture.source)
            .unwrap()
            .scope()
            .clone();
        fixture.store.grant_content(&scope).unwrap();
        let references = list_assistant_references_with_registry(
            &registry,
            &fixture.store,
            &resolver,
            &fixture.source,
            SESSION_ID,
            None,
        )
        .unwrap();
        assert_eq!(references.len(), 1);
        (fixture, registry, references[0].clone())
    }

    fn read_reply<T>(
        fixture: &Fixture,
        registry: &ContentProviderRegistry,
        reference: &AssistantReference,
        cancel: Option<&AtomicBool>,
        consume: impl FnOnce(&VerifiedAssistantReply) -> T,
    ) -> Result<T, String> {
        let resolver = fixture.resolver();
        with_selected_assistant_reply_with_registry_cancellable(
            registry,
            &fixture.store,
            &resolver,
            &fixture.source,
            AssistantSelection {
                session_id: SESSION_ID,
                worker_id: None,
                turn_id: &reference.turn_id,
                event_id: &reference.event_id,
                revision: reference.revision,
                snapshot_id: reference.snapshot_id,
                history_identity: reference.history_identity.as_deref(),
            },
            cancel,
            consume,
        )
    }

    #[test]
    fn registered_synthetic_provider_negotiates_capability_and_isolation() {
        let mut fixture = Fixture::new("capability", assistant_document(ASSISTANT_SENTINEL));
        fixture.commit_messages(&[
            ("synthetic:user-1", TURN_ID, "user", "100"),
            ("synthetic:assistant-1", TURN_ID, "assistant", "200"),
        ]);
        let registry = fixture.registry(true);
        let resolver = fixture.resolver();
        let references = list_assistant_references_with_registry(
            &registry,
            &fixture.store,
            &resolver,
            &fixture.source,
            SESSION_ID,
            None,
        )
        .unwrap();
        assert_eq!(references.len(), 1);
        assert_eq!(references[0].event_id, "synthetic:assistant-1");
        assert_eq!(references[0].turn_id, TURN_ID);
        assert!(
            !serde_json::to_string(&references)
                .unwrap()
                .contains(ASSISTANT_SENTINEL)
        );

        let assistant_scope = bind_assistant_with_registry(&registry, &resolver, &fixture.source)
            .unwrap()
            .scope()
            .clone();
        assert_eq!(assistant_scope.kind(), ContentKind::OpenCodeAssistantText);
        let user_scope = bind_with_registry(&registry, &resolver, &fixture.source, None)
            .unwrap()
            .scope()
            .clone();
        assert_eq!(user_scope.kind(), ContentKind::GenericUserText);
        assert_ne!(
            assistant_scope.source_fingerprint(),
            user_scope.source_fingerprint()
        );

        let reference = &references[0];
        let read = |store: &Store, cancel: Option<&AtomicBool>| {
            with_selected_assistant_reply_with_registry_cancellable(
                &registry,
                store,
                &resolver,
                &fixture.source,
                AssistantSelection {
                    session_id: SESSION_ID,
                    worker_id: None,
                    turn_id: &reference.turn_id,
                    event_id: &reference.event_id,
                    revision: reference.revision,
                    snapshot_id: reference.snapshot_id,
                    history_identity: reference.history_identity.as_deref(),
                },
                cancel,
                |reply| reply.text().to_owned(),
            )
        };

        // No grant at all is denied with a clear approval error and no body.
        let error = read(&fixture.store, None).unwrap_err();
        assert!(requires_content_approval(&error), "{error}");
        assert!(!error.contains(ASSISTANT_SENTINEL), "{error}");

        // A prompt-only user-text grant never authorizes assistant replies.
        fixture.store.grant_content(&user_scope).unwrap();
        assert!(
            fixture
                .store
                .current_content_grant(&assistant_scope)
                .unwrap()
                .is_none()
        );
        let error = read(&fixture.store, None).unwrap_err();
        assert!(requires_content_approval(&error), "{error}");
        assert!(!error.contains(ASSISTANT_SENTINEL), "{error}");

        // The separate assistant grant authorizes exactly the proved reply.
        fixture.store.grant_content(&assistant_scope).unwrap();
        assert_eq!(read(&fixture.store, None).unwrap(), ASSISTANT_SENTINEL);
        let mut revealed = Vec::new();
        reveal_assistant_reply_with_registry_cancellable(
            &registry,
            &fixture.store,
            &resolver,
            &fixture.source,
            AssistantSelection {
                session_id: SESSION_ID,
                worker_id: None,
                turn_id: &reference.turn_id,
                event_id: &reference.event_id,
                revision: reference.revision,
                snapshot_id: reference.snapshot_id,
                history_identity: reference.history_identity.as_deref(),
            },
            &mut revealed,
            None,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<String>(&revealed).unwrap(),
            ASSISTANT_SENTINEL
        );
        let cancelled = AtomicBool::new(true);
        let error = read(&fixture.store, Some(&cancelled)).unwrap_err();
        assert!(error.contains("cancelled"), "{error}");
        assert!(
            fixture
                .store
                .current_content_grant(&user_scope)
                .unwrap()
                .is_some()
        );

        // Wrong selection coordinates fail closed without body disclosure.
        let error = with_selected_assistant_reply_with_registry_cancellable(
            &registry,
            &fixture.store,
            &resolver,
            &fixture.source,
            AssistantSelection {
                session_id: SESSION_ID,
                worker_id: Some("other-worker"),
                turn_id: &reference.turn_id,
                event_id: &reference.event_id,
                revision: reference.revision,
                snapshot_id: reference.snapshot_id,
                history_identity: reference.history_identity.as_deref(),
            },
            None,
            |reply| reply.text().to_owned(),
        )
        .unwrap_err();
        assert!(!error.contains(ASSISTANT_SENTINEL), "{error}");

        // Revocation denies again while preserving the separate user grant.
        fixture
            .store
            .revoke_content(&fixture.source, ContentKind::OpenCodeAssistantText)
            .unwrap();
        assert!(
            fixture
                .store
                .current_content_grant(&user_scope)
                .unwrap()
                .is_some()
        );
        let error = read(&fixture.store, None).unwrap_err();
        assert!(requires_content_approval(&error), "{error}");
        assert!(!error.contains(ASSISTANT_SENTINEL), "{error}");

        // Re-authorization then a changed source fails the binding recheck.
        fixture.store.grant_content(&assistant_scope).unwrap();
        assert_eq!(read(&fixture.store, None).unwrap(), ASSISTANT_SENTINEL);
        let mut changed = assistant_document("SYNTHETIC_ASSISTANT_CHANGED_2b7e");
        changed["cursor"] = serde_json::json!(format!("{CURSOR}-changed"));
        fs::write(&fixture.source_path, serde_json::to_vec(&changed).unwrap()).unwrap();
        let mut output = Vec::new();
        let error = reveal_assistant_reply_with_registry_cancellable(
            &registry,
            &fixture.store,
            &resolver,
            &fixture.source,
            AssistantSelection {
                session_id: SESSION_ID,
                worker_id: None,
                turn_id: &reference.turn_id,
                event_id: &reference.event_id,
                revision: reference.revision,
                snapshot_id: reference.snapshot_id,
                history_identity: reference.history_identity.as_deref(),
            },
            &mut output,
            None,
        )
        .unwrap_err();
        assert!(output.is_empty());
        assert!(!error.contains(ASSISTANT_SENTINEL), "{error}");
        assert!(!error.contains("SYNTHETIC_ASSISTANT_CHANGED"), "{error}");
    }

    fn excerpt_parts(text: &str) -> (&str, &str, &str) {
        let (_, after_notice) = text.split_once("\n\n").expect("notice separator");
        let marker = after_notice
            .find("\n\n[... omission:")
            .expect("omission marker");
        let beginning = &after_notice[..marker];
        let marker_body = &after_notice[marker + 2..];
        let ending_marker = marker_body.find("]\n\n").expect("marker terminator");
        let marker = &marker_body[..ending_marker + 1];
        let ending = &marker_body[ending_marker + 3..];
        (beginning, marker, ending)
    }

    #[test]
    fn assistant_reply_size_boundaries_keep_complete_and_truncate_with_notice() {
        let cases = [
            (8 * 1024usize, false, None),
            (16 * 1024usize, true, Some("16 KiB")),
            (9_900usize, true, Some("9.7 KiB")),
            (10_137usize, true, Some("9.9 KiB")),
            (18_900usize, true, Some("18.5 KiB")),
            (19_353usize, true, Some("18.9 KiB")),
        ];
        for (index, (len, expect_truncated, expect_full_kib)) in cases.into_iter().enumerate() {
            let tail = format!("TAIL_CANARY_{len}");
            let original = format!("{}{tail}", "a".repeat(len - tail.len()));
            assert_eq!(original.len(), len);
            let (fixture, registry, reference) =
                assistant_fixture(&format!("bounds-{index}"), assistant_document(&original));
            let (
                text,
                truncated,
                full_bytes,
                excerpt_bytes,
                beginning_bytes,
                ending_bytes,
                omitted_bytes,
                content_limit,
                provider_limit,
            ) = read_reply(&fixture, &registry, &reference, None, |reply| {
                (
                    reply.text().to_owned(),
                    reply.truncated(),
                    reply.full_bytes(),
                    reply.excerpt_bytes(),
                    reply.beginning_bytes(),
                    reply.ending_bytes(),
                    reply.omitted_bytes(),
                    reply.content_limit_bytes(),
                    reply.provider_limit_bytes(),
                )
            })
            .unwrap();
            assert_eq!(content_limit, MAX_ASSISTANT_TEXT_BYTES);
            assert_eq!(provider_limit, None);
            assert_eq!(full_bytes, len);
            assert_eq!(truncated, expect_truncated, "len {len}");
            assert!(text.len() <= MAX_ASSISTANT_TEXT_BYTES, "len {len}");
            assert!(
                !text.contains('\u{FFFD}'),
                "valid UTF-8 excerpt at len {len}"
            );
            if expect_truncated {
                assert!(text.starts_with("[Truncated excerpt:"), "{text:.120}");
                assert!(text.contains("Open Work log"), "{text:.180}");
                assert!(
                    text.contains(expect_full_kib.unwrap()),
                    "missing {} in {:.200}",
                    expect_full_kib.unwrap(),
                    text
                );
                assert!(text.contains("the middle is omitted"), "{text:.260}");
                let (beginning, marker, ending) = excerpt_parts(&text);
                assert!(marker.contains("omission") && marker.contains("omitted"));
                assert_eq!(beginning.len(), beginning_bytes);
                assert_eq!(ending.len(), ending_bytes);
                assert_eq!(excerpt_bytes, beginning.len() + ending.len());
                assert_eq!(omitted_bytes, len - excerpt_bytes);
                assert!(omitted_bytes > 0, "len {len}");
                assert!(original.starts_with(beginning));
                assert!(original.ends_with(ending));
                assert!(
                    ending.contains(&tail),
                    "ending must preserve the conclusion at len {len}"
                );
                assert!(text.len() > excerpt_bytes);
                assert!(excerpt_bytes < len);
            } else {
                assert_eq!(text, original);
                assert_eq!(excerpt_bytes, len);
                assert_eq!(beginning_bytes, len);
                assert_eq!(ending_bytes, 0);
                assert_eq!(omitted_bytes, 0);
                assert!(!text.contains("Truncated excerpt"));
            }
        }
    }

    #[test]
    fn long_reply_9_8_kib_shows_beginning_and_do_not_deploy_ending() {
        let opening = "Reviewed the payment retry path. Keep the refund marker before retry.\n\n";
        let conclusion = "Conclusion: Do not deploy.";
        let mut original = opening.to_owned();
        while original.len() < 9_800 {
            original
                .push_str("The retry loop keeps the refund marker for every duplicate payment. ");
        }
        let padding = 9_800usize.saturating_sub(original.len() + 2);
        original.push_str(&" ".repeat(padding));
        original.push_str("\n\n");
        original.push_str(conclusion);
        assert!(original.len() >= 9_800);
        let (fixture, registry, reference) =
            assistant_fixture("do-not-deploy", assistant_document(&original));
        let (text, truncated, omitted, ending_bytes) =
            read_reply(&fixture, &registry, &reference, None, |reply| {
                (
                    reply.text().to_owned(),
                    reply.truncated(),
                    reply.omitted_bytes(),
                    reply.ending_bytes(),
                )
            })
            .unwrap();
        assert!(truncated);
        assert!(omitted > 0);
        assert!(ending_bytes >= conclusion.len());
        assert!(text.len() <= MAX_ASSISTANT_TEXT_BYTES);
        assert!(text.starts_with("[Truncated excerpt:"), "{text:.120}");
        assert!(
            text.contains("Reviewed the payment retry path"),
            "{text:.300}"
        );
        assert!(text.contains("Do not deploy"), "{text:.400}");
        assert!(text.contains("omission"), "{text:.200}");
        assert!(text.contains("omitted"), "{text:.200}");
        assert!(!text.contains('\u{FFFD}'));
        let (beginning, marker, ending) = excerpt_parts(&text);
        assert!(beginning.starts_with("Reviewed the payment retry path"));
        assert!(ending.ends_with(conclusion));
        assert!(marker.contains("omitted"));
        assert!(original.starts_with(beginning));
        assert!(original.ends_with(ending));
    }

    #[test]
    fn seventy_thousand_character_reply_keeps_bounded_beginning_and_verified_ending() {
        let tail = "VERIFIED_END_70K_MARKER";
        let mut original = "SEVENTY_K_CHAR_OPENING ".repeat(2_700);
        while original.len() < 70_000 - tail.len() {
            original.push_str("The long report keeps repeating a bounded synthetic paragraph. ");
        }
        original.truncate(70_000 - tail.len());
        while !original.is_char_boundary(original.len()) {
            original.pop();
        }
        // Pad to the exact target with ASCII so the marker stays at the end.
        while original.len() < 70_000 - tail.len() {
            original.push('x');
        }
        original.push_str(tail);
        assert_eq!(original.len(), 70_000);
        let (fixture, registry, reference) =
            assistant_fixture("seventy-k", assistant_document(&original));
        let (text, truncated, full_bytes, omitted, ending_bytes) =
            read_reply(&fixture, &registry, &reference, None, |reply| {
                (
                    reply.text().to_owned(),
                    reply.truncated(),
                    reply.full_bytes(),
                    reply.omitted_bytes(),
                    reply.ending_bytes(),
                )
            })
            .unwrap();
        assert!(truncated);
        assert_eq!(full_bytes, 70_000);
        assert!(omitted > 0);
        assert!(ending_bytes > 0);
        assert!(text.len() <= MAX_ASSISTANT_TEXT_BYTES);
        assert!(text.starts_with("[Truncated excerpt:"), "{text:.160}");
        assert!(text.contains("68.4 KiB"), "{text:.180}");
        assert!(text.contains("SEVENTY_K_CHAR_OPENING"), "{text:.320}");
        assert!(text.contains(tail), "verified ending must be visible");
        assert!(text.contains("omission"), "{text:.240}");
        assert!(!text.contains('\u{FFFD}'));
        let (beginning, marker, ending) = excerpt_parts(&text);
        assert!(ending.ends_with(tail));
        assert!(marker.contains("omitted"));
        assert!(original.starts_with(beginning));
        assert!(original.ends_with(ending));

        // A provider that returns only a bounded prefix plus a bounded ending
        // still yields both windows in the content excerpt.
        let prefix = "p".repeat(16 * 1024);
        let ending = format!("{}TAIL_70K_ENDING", "q".repeat(16 * 1024 - 15));
        let document = assistant_document_with(
            &prefix,
            serde_json::json!({
                "truncated": true,
                "full_bytes": 70_000,
                "provider_limit_bytes": 16 * 1024,
                "ending": ending,
            }),
        );
        let (fixture, registry, reference) = assistant_fixture("seventy-k-provider", document);
        let (text, truncated, full_bytes, beginning_bytes, ending_bytes) =
            read_reply(&fixture, &registry, &reference, None, |reply| {
                (
                    reply.text().to_owned(),
                    reply.truncated(),
                    reply.full_bytes(),
                    reply.beginning_bytes(),
                    reply.ending_bytes(),
                )
            })
            .unwrap();
        assert!(truncated);
        assert_eq!(full_bytes, 70_000);
        assert!(beginning_bytes > 0 && ending_bytes > 0);
        assert!(text.len() <= MAX_ASSISTANT_TEXT_BYTES);
        assert!(text.contains("TAIL_70K_ENDING"), "{text:.400}");
        assert!(text.contains("16 KiB source limit"), "{text:.260}");
        let (beginning, _, ending) = excerpt_parts(&text);
        assert!(prefix.starts_with(beginning));
        assert!(ending.ends_with("TAIL_70K_ENDING"));
    }

    #[test]
    fn assistant_reply_unicode_cut_keeps_valid_characters_without_replacement() {
        let mut original = String::new();
        while original.len() < 10_000 {
            original.push_str("界 e\u{301} café 🚀 ");
        }
        let marker = "UNICODE_TAIL_CANARY";
        original.push_str(marker);
        let (fixture, registry, reference) =
            assistant_fixture("unicode-cut", assistant_document(&original));
        let (text, truncated, full_bytes, excerpt_bytes, beginning_bytes, ending_bytes) =
            read_reply(&fixture, &registry, &reference, None, |reply| {
                (
                    reply.text().to_owned(),
                    reply.truncated(),
                    reply.full_bytes(),
                    reply.excerpt_bytes(),
                    reply.beginning_bytes(),
                    reply.ending_bytes(),
                )
            })
            .unwrap();
        assert!(truncated);
        assert_eq!(full_bytes, original.len());
        assert!(text.len() <= MAX_ASSISTANT_TEXT_BYTES);
        assert!(!text.contains('\u{FFFD}'));
        let (beginning, marker_text, ending) = excerpt_parts(&text);
        assert!(marker_text.contains("omitted"));
        assert_eq!(beginning.len(), beginning_bytes);
        assert_eq!(ending.len(), ending_bytes);
        assert_eq!(excerpt_bytes, beginning.len() + ending.len());
        assert!(
            original.starts_with(beginning),
            "excerpt must be an exact prefix"
        );
        assert!(
            original.ends_with(ending),
            "excerpt ending must be an exact suffix"
        );
        assert!(ending.contains(marker));
        assert!(original.is_char_boundary(beginning.len()));
        assert!(original.is_char_boundary(original.len() - ending.len()));
        assert!(!text.contains('\u{FFFD}'));
        assert!(text.contains("Truncated excerpt"));
        // Combining marks/emoji/CJK remain present in the source windows
        // without any replacement character introduced by truncation.
        assert!(beginning.contains('界') || beginning.contains("café") || beginning.contains('🚀'));
    }

    #[test]
    fn provider_bounded_prefix_reports_incomplete_source_limit_excerpt() {
        let full_len = 19_353usize;
        let prefix = "b".repeat(16 * 1024);
        let document = assistant_document_with(
            &prefix,
            serde_json::json!({
                "truncated": true,
                "full_bytes": full_len,
                "provider_limit_bytes": 16 * 1024,
            }),
        );
        let (fixture, registry, reference) = assistant_fixture("provider-bounded", document);
        let (text, truncated, full_bytes, excerpt_bytes, provider_limit) =
            read_reply(&fixture, &registry, &reference, None, |reply| {
                (
                    reply.text().to_owned(),
                    reply.truncated(),
                    reply.full_bytes(),
                    reply.excerpt_bytes(),
                    reply.provider_limit_bytes(),
                )
            })
            .unwrap();
        assert!(truncated);
        assert_eq!(full_bytes, full_len);
        assert_eq!(provider_limit, Some(16 * 1024));
        assert!(text.len() <= MAX_ASSISTANT_TEXT_BYTES);
        assert!(text.contains("Truncated excerpt"), "{text:.180}");
        assert!(text.contains("18.9 KiB"), "{text:.200}");
        assert!(text.contains("16 KiB source limit"), "{text:.220}");
        assert!(text.contains("preview limit 8 KiB"), "{text:.240}");
        assert!(text.contains("Open Work log"), "{text:.260}");
        assert!(text.contains("ending is unavailable"), "{text:.260}");
        let (notice, body) = text.split_once("\n\n").expect("notice separator");
        assert!(notice.starts_with("[Truncated excerpt:"), "{notice}");
        assert_eq!(body.len(), excerpt_bytes);
        assert_eq!(body, &prefix[..excerpt_bytes]);
        assert!(!text.contains('\u{FFFD}'));
    }

    #[test]
    fn assistant_reply_over_proof_limit_surfaces_specific_limit_without_body() {
        let canary = "PRIVATE_PROOF_LIMIT_TAIL_CANARY_9d2a";
        let document = assistant_document_with(
            canary,
            serde_json::json!({
                "error": "The selected assistant reply is unavailable: OpenCode assistant reply exceeds its 256 KiB proof limit",
            }),
        );
        let (fixture, registry, reference) = assistant_fixture("proof-limit", document);
        let error = read_reply(&fixture, &registry, &reference, None, |reply| {
            reply.text().to_owned()
        })
        .unwrap_err();
        assert_eq!(error, ASSISTANT_TEXT_PROOF_LIMIT);
        assert!(error.contains("unavailable"), "{error}");
        assert!(error.contains("256 KiB exact proof limit"), "{error}");
        assert!(!error.contains(canary), "{error}");
        assert!(!error.contains("TAIL_CANARY"), "{error}");
    }

    #[test]
    fn old_plugin_without_capability_keeps_prompt_reads_and_refuses_assistant() {
        let prompt = "LEGACY_PROMPT_SENTINEL_73a1";
        let mut fixture = Fixture::new(
            "old-plugin",
            serde_json::json!({"cursor": CURSOR, "messages": []}),
        );
        fs::write(&fixture.source_path, prompt).unwrap();
        fixture.commit_messages(&[("synthetic:user-1", TURN_ID, "user", "100")]);
        let registry = fixture.registry(false);
        let resolver = fixture.resolver();
        let prompt_references = list_with_registry(
            &registry,
            &fixture.store,
            &resolver,
            &fixture.source,
            SESSION_ID,
        )
        .unwrap();
        assert_eq!(prompt_references.len(), 1);
        let mut output = Vec::new();
        reveal_selected_prompt_with_registry(
            &registry,
            &fixture.store,
            &resolver,
            &fixture.source,
            PromptSelection {
                session_id: Some(SESSION_ID),
                worker_id: None,
                event_id: &prompt_references[0].event_id,
                revision: prompt_references[0].revision,
                snapshot_id: prompt_references[0].snapshot_id,
                history_identity: prompt_references[0].history_identity.as_deref(),
            },
            &mut output,
        )
        .unwrap();
        assert_eq!(serde_json::from_slice::<String>(&output).unwrap(), prompt);

        let error = list_assistant_references_with_registry(
            &registry,
            &fixture.store,
            &resolver,
            &fixture.source,
            SESSION_ID,
            None,
        )
        .unwrap_err();
        assert_eq!(error, ASSISTANT_TEXT_UNSUPPORTED);
        assert!(assistant_text_unsupported(&error));
        assert!(!error.contains(prompt));
        let error = bind_assistant_with_registry(&registry, &resolver, &fixture.source)
            .err()
            .unwrap();
        assert_eq!(error, ASSISTANT_TEXT_UNSUPPORTED);
        assert!(!error.contains(prompt));
    }
}
