//! Host verification for local prompts and approved private previews.

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;

#[path = "conversation.rs"]
pub(crate) mod conversation;

use agenturm_kernel::{ExtensionId, ReadSnapshot};
use agenturm_store::Store;
use agenturm_ui::{OperationDetailKind, ReviewEditSelection};
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use serde::Serialize;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::sync::{Mutex, OnceLock};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::time::{Duration, Instant};

const USAGE: &str = "Usage: agenturm content binding|grant|revoke --kind pi.mcp_payload|codex.mcp_payload|claude.mcp_payload|opencode.assistant_text|...\n       agenturm content preview --kind pi.mcp_payload|codex.mcp_payload|claude.mcp_payload --db <path> --config <path> --source-id <id> --session-id <id> --turn-id <id> --operation-id <id> --event-id <id> --revision <revision>";

/// Recoverable stale signal when the selected conversation moved beyond the
/// page snapshot the reader requested. The UI refreshes the selected page so
/// ordinary live updates recover without manual action.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) const CONVERSATION_REFRESH_REQUIRED: &str =
    "The selected conversation changed since this page loaded";

#[cfg(any(target_os = "linux", target_os = "macos"))]
const CONVERSATION_CACHE_TTL: Duration = Duration::from_secs(30);
#[cfg(any(target_os = "linux", target_os = "macos"))]
const CONVERSATION_CACHE_CAPACITY: usize = 32;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const CONVERSATION_SOURCE_ENTRY_LIMIT: usize = 64;

/// The configuration that supplied the local source, resolved independently
/// of the writer's source selection and ingestion queue.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub trait ContentSourceConfig {
    fn resolve_content_source(
        &self,
        id: &ExtensionId,
    ) -> Result<agenturm_content::ResolvedSource, String>;

    fn content_provider_registry(&self) -> agenturm_content::ContentProviderRegistry {
        agenturm_content::ContentProviderRegistry::bundled()
    }
}

/// On platforms without portable prompt proofs the trait carries no reads.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub trait ContentSourceConfig {}

impl ContentSourceConfig for Path {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn resolve_content_source(
        &self,
        id: &ExtensionId,
    ) -> Result<agenturm_content::ResolvedSource, String> {
        crate::load_collection_config_mode(self, false)?.content_source(id)
    }

    fn content_provider_registry(&self) -> agenturm_content::ContentProviderRegistry {
        crate::load_collection_config_mode(self, false).map_or_else(
            |_| agenturm_content::ContentProviderRegistry::bundled(),
            |config| config.content_provider_registry(),
        )
    }
}

impl ContentSourceConfig for PathBuf {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn resolve_content_source(
        &self,
        id: &ExtensionId,
    ) -> Result<agenturm_content::ResolvedSource, String> {
        self.as_path().resolve_content_source(id)
    }

    fn content_provider_registry(&self) -> agenturm_content::ContentProviderRegistry {
        self.as_path().content_provider_registry()
    }
}

/// Proof-eligible metadata for one locally recorded user prompt.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use agenturm_content::PromptReference;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PromptReference {
    pub event_id: String,
    pub revision: u32,
    pub turn_id: String,
    pub observed_at_unix_ns: u64,
    pub snapshot_id: Option<ReadSnapshot>,
    pub history_identity: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContentOptions {
    action: Action,
    db: PathBuf,
    source_id: ExtensionId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ContentOperationKind {
    Mcp,
    PiMcp,
    ClaudeMcp,
    Edit,
    PiEdit,
    ClaudeEdit,
    OpenCodeEdit,
    Assistant,
    Command,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Action {
    Binding {
        config: PathBuf,
        kind: Option<ContentOperationKind>,
    },
    Grant {
        config: PathBuf,
        kind: Option<ContentOperationKind>,
    },
    Revoke {
        kind: Option<ContentOperationKind>,
    },
    List {
        config: PathBuf,
        session_id: String,
    },
    Preview {
        config: PathBuf,
        session_id: Option<String>,
        event_id: String,
        revision: u32,
    },
    PreviewOperation {
        config: PathBuf,
        kind: ContentOperationKind,
        session_id: String,
        turn_id: Option<String>,
        operation_id: String,
        event_id: String,
        revision: u32,
    },
}

pub(crate) fn parse(args: &[String]) -> Result<ContentOptions, String> {
    let (action, flags) = args.split_first().ok_or(USAGE)?;
    let mut values = std::collections::BTreeMap::new();
    for pair in flags.chunks(2) {
        let [flag, value] = pair else {
            return Err(USAGE.into());
        };
        if value.is_empty()
            || value.starts_with("--")
            || values.insert(flag.as_str(), value.as_str()).is_some()
        {
            return Err(USAGE.into());
        }
    }
    let db = if action == "binding" {
        if values.contains_key("--db") {
            return Err(USAGE.into());
        }
        PathBuf::new()
    } else {
        PathBuf::from(values.remove("--db").ok_or(USAGE)?)
    };
    let source_id = ExtensionId::parse(values.remove("--source-id").ok_or(USAGE)?)
        .map_err(|_| "invalid content source ID")?;
    let kind = match values.remove("--kind") {
        None => None,
        Some("codex.mcp_payload") => Some(ContentOperationKind::Mcp),
        Some("pi.mcp_payload") => Some(ContentOperationKind::PiMcp),
        Some("claude.mcp_payload") => Some(ContentOperationKind::ClaudeMcp),
        Some("codex.edit_detail") => Some(ContentOperationKind::Edit),
        Some("pi.edit_detail") => Some(ContentOperationKind::PiEdit),
        Some("claude.edit_detail") => Some(ContentOperationKind::ClaudeEdit),
        Some("opencode.edit_detail") => Some(ContentOperationKind::OpenCodeEdit),
        Some("opencode.assistant_text") => Some(ContentOperationKind::Assistant),
        Some("codex.command_detail") => Some(ContentOperationKind::Command),
        _ => return Err(USAGE.into()),
    };
    let action = match action.as_str() {
        "binding" => Action::Binding {
            config: PathBuf::from(values.remove("--config").ok_or(USAGE)?),
            kind,
        },
        "grant" => Action::Grant {
            config: PathBuf::from(values.remove("--config").ok_or(USAGE)?),
            kind,
        },
        "revoke" => {
            // The documented manual revoke command accepts --config for
            // symmetry with grant; revocation itself is source+kind based.
            let _ = values.remove("--config");
            Action::Revoke { kind }
        }
        "list" if kind.is_none() => Action::List {
            config: PathBuf::from(values.remove("--config").ok_or(USAGE)?),
            session_id: values.remove("--session-id").ok_or(USAGE)?.to_owned(),
        },
        "preview" => {
            let config = PathBuf::from(values.remove("--config").ok_or(USAGE)?);
            let event_id = values.remove("--event-id").ok_or(USAGE)?;
            if event_id.len() > 256 {
                return Err("Content preview event ID exceeds its limit".into());
            }
            let revision = values
                .remove("--revision")
                .and_then(|value| value.parse::<u32>().ok())
                .ok_or("invalid content revision")?;
            if let Some(kind) = kind {
                if matches!(kind, ContentOperationKind::Assistant) {
                    return Err(
                        "Assistant replies require an explicit scoped conversation read".into(),
                    );
                }
                let turn_id = values.remove("--turn-id");
                if !matches!(
                    kind,
                    ContentOperationKind::Mcp
                        | ContentOperationKind::PiMcp
                        | ContentOperationKind::ClaudeMcp
                ) && turn_id.is_none()
                {
                    return Err(USAGE.into());
                }
                Action::PreviewOperation {
                    config,
                    kind,
                    session_id: values.remove("--session-id").ok_or(USAGE)?.to_owned(),
                    turn_id: turn_id.map(str::to_owned),
                    operation_id: values.remove("--operation-id").ok_or(USAGE)?.to_owned(),
                    event_id: event_id.to_owned(),
                    revision,
                }
            } else {
                Action::Preview {
                    config,
                    session_id: values.remove("--session-id").map(str::to_owned),
                    event_id: event_id.to_owned(),
                    revision,
                }
            }
        }
        _ => return Err(USAGE.into()),
    };
    if !values.is_empty() {
        return Err(USAGE.into());
    }
    Ok(ContentOptions {
        action,
        db,
        source_id,
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_store(db: &Path) -> Result<Store, String> {
    if !db.is_file() {
        return Err("Content commands require an existing observation database".into());
    }
    Store::open_collector(db).map_err(|error| error.to_string())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn source_resolver(
    config: &(impl ContentSourceConfig + ?Sized),
) -> impl Fn(&ExtensionId) -> Result<agenturm_content::ResolvedSource, String> + '_ {
    move |id| config.resolve_content_source(id)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn list_user_prompts(
    db: &Path,
    config: &(impl ContentSourceConfig + ?Sized),
    source: &ExtensionId,
    session: &str,
    worker: Option<&str>,
    writer: Option<&Store>,
) -> Result<Vec<PromptReference>, String> {
    list_user_prompts_cancellable(db, config, source, session, worker, writer, None)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn list_user_prompts_cancellable(
    db: &Path,
    config: &(impl ContentSourceConfig + ?Sized),
    source: &ExtensionId,
    session: &str,
    worker: Option<&str>,
    writer: Option<&Store>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<PromptReference>, String> {
    check_preview_cancel(cancel)?;
    let opened;
    let store = if let Some(writer) = writer {
        writer
    } else {
        opened = Store::open_read_only(db).map_err(|error| error.to_string())?;
        &opened
    };
    let registry = config.content_provider_registry();
    agenturm_content::list_for_worker_with_registry_cancellable(
        &registry,
        store,
        &source_resolver(config),
        source,
        session,
        worker,
        cancel,
    )
}

fn check_preview_cancel(cancel: Option<&AtomicBool>) -> Result<(), String> {
    if cancel.is_some_and(|cancel| cancel.load(Ordering::Acquire)) {
        Err("Prompt read cancelled".into())
    } else {
        Ok(())
    }
}

/// Independent permission state for the request and assistant reply paths.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ConversationPermission {
    Granted,
    ApprovalRequired(String),
    Denied(String),
    Unsupported(String),
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ConversationPermissions {
    pub(crate) request: ConversationPermission,
    pub(crate) reply: ConversationPermission,
}

/// Sanitized failure state for one conversation part. It never carries a body.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ConversationPartFailure {
    PermissionRequired(String),
    Denied(String),
    Unavailable(String),
    Stale(String),
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone)]
pub(crate) struct ConversationExcerpt {
    pub(crate) text: String,
    pub(crate) grant_binding: Option<[u8; 32]>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl fmt::Debug for ConversationExcerpt {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConversationExcerpt")
            .field("text", &"[REDACTED]")
            .field("grant_binding", &self.grant_binding)
            .finish()
    }
}

/// Exact selected assistant reply after current-grant proof. The body is
/// transient and its Debug output is redacted.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) struct AuthorizedAssistantExcerpt {
    pub(crate) text: String,
    pub(crate) identity: PreviewIdentity,
    pub(crate) grant_binding: [u8; 32],
    pub(crate) finality: conversation::ReplyFinality,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl fmt::Debug for AuthorizedAssistantExcerpt {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AuthorizedAssistantExcerpt")
            .field("identity", &self.identity)
            .field("grant_binding", &self.grant_binding)
            .field("finality", &self.finality)
            .field("text", &"[REDACTED]")
            .finish()
    }
}

/// Provider-agnostic description of the single assistant-reply scope shown for
/// the selected conversation source. It never contains private answer text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AssistantAccessInfo {
    pub content_kind: String,
    pub source_label: String,
    pub permits: String,
    pub revoke_hint: String,
    pub can_grant: bool,
    pub granted: bool,
}

/// Backend conversation projection for one exact selected scope. Excerpts
/// exist only where the independent permission/proof succeeded.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(dead_code)]
#[derive(Clone)]
pub(crate) struct ConversationOverview {
    pub(crate) scope: conversation::ConversationScope,
    pub(crate) selection: conversation::ConversationSelection,
    pub(crate) permissions: ConversationPermissions,
    pub(crate) access: AssistantAccessInfo,
    pub(crate) request: Option<ConversationExcerpt>,
    pub(crate) latest_instruction: Option<ConversationExcerpt>,
    pub(crate) pending_question: Option<ConversationExcerpt>,
    pub(crate) reply: Option<ConversationExcerpt>,
    pub(crate) reply_identity: Option<PreviewIdentity>,
    pub(crate) reply_finality: Option<conversation::ReplyFinality>,
    pub(crate) request_failure: Option<ConversationPartFailure>,
    pub(crate) latest_instruction_failure: Option<ConversationPartFailure>,
    pub(crate) pending_question_failure: Option<ConversationPartFailure>,
    pub(crate) reply_failure: Option<ConversationPartFailure>,
    pub(crate) stale: Option<String>,
    pub(crate) truncated: bool,
    pub(crate) notice: Option<String>,
}

/// Exact selected assistant reply coordinates for the local read path.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) struct AssistantSelection<'a> {
    pub(crate) session_id: &'a str,
    pub(crate) worker_id: Option<&'a str>,
    pub(crate) turn_id: &'a str,
    pub(crate) event_id: &'a str,
    pub(crate) revision: u32,
    pub(crate) snapshot_id: Option<ReadSnapshot>,
    pub(crate) history_identity: Option<&'a str>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn list_assistant_references_cancellable(
    db: &Path,
    config: &(impl ContentSourceConfig + ?Sized),
    source: &ExtensionId,
    session: &str,
    worker: Option<&str>,
    writer: Option<&Store>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<agenturm_content::AssistantReference>, String> {
    check_preview_cancel(cancel)?;
    let opened;
    let store = if let Some(writer) = writer {
        writer
    } else {
        opened = Store::open_read_only(db).map_err(|error| error.to_string())?;
        &opened
    };
    let registry = config.content_provider_registry();
    agenturm_content::list_assistant_references_with_registry_cancellable(
        &registry,
        store,
        &source_resolver(config),
        source,
        session,
        worker,
        cancel,
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn user_prompt_permission(
    config: &(impl ContentSourceConfig + ?Sized),
    source: &ExtensionId,
) -> ConversationPermission {
    match config.resolve_content_source(source) {
        Err(error) => ConversationPermission::Denied(error),
        Ok(resolved) => {
            let registry = config.content_provider_registry();
            if registry.provider(&resolved.plugin_id).is_some() {
                ConversationPermission::Granted
            } else {
                ConversationPermission::Unsupported(
                    "Prompt preview requires a supported pinned source".into(),
                )
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn assistant_reply_permission(
    store: &Store,
    config: &(impl ContentSourceConfig + ?Sized),
    source: &ExtensionId,
) -> ConversationPermission {
    assistant_reply_permission_and_access(store, config, source).0
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn content_kind_name(kind: agenturm_store::ContentKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{kind:?}"))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn unavailable_assistant_access(source_id: &ExtensionId) -> AssistantAccessInfo {
    AssistantAccessInfo {
        content_kind: "unavailable".into(),
        source_label: source_id.as_str().to_owned(),
        permits: "No assistant reply access is available for this source; agent answer text is not shown.".into(),
        revoke_hint: format!(
            "No assistant reply content kind is available for {}.",
            source_id.as_str()
        ),
        can_grant: false,
        granted: false,
    }
}

/// Resolves assistant-reply disclosure and its exact, provider-agnostic grant
/// scope together. Prompt access never participates in this decision.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn assistant_reply_permission_and_access(
    store: &Store,
    config: &(impl ContentSourceConfig + ?Sized),
    source_id: &ExtensionId,
) -> (ConversationPermission, AssistantAccessInfo) {
    let registry = config.content_provider_registry();
    let resolver = source_resolver(config);
    match agenturm_content::bind_assistant_with_registry(&registry, &resolver, source_id) {
        Err(error) if agenturm_content::assistant_text_unsupported(&error) => (
            ConversationPermission::Unsupported(error),
            unavailable_assistant_access(source_id),
        ),
        Err(error) => (
            ConversationPermission::Denied(error),
            unavailable_assistant_access(source_id),
        ),
        Ok(bound) => {
            let scope = bound.scope();
            let content_kind = content_kind_name(scope.kind());
            let source_id_text = scope.source_id().as_str().to_owned();
            let source_label = bound.label().to_owned();
            let permits = format!(
                "Shows visible agent answer text from this exact local source only ({source_id_text}). Prompts remain separate; no reasoning or tool output; read-only local source."
            );
            let revoke_hint = format!(
                "agenturm content revoke --kind {content_kind} --source-id {source_id_text} --config <sources.json> --db <history.sqlite>"
            );
            let access = |can_grant: bool, granted: bool| AssistantAccessInfo {
                content_kind: content_kind.clone(),
                source_label: source_label.clone(),
                permits: permits.clone(),
                revoke_hint: revoke_hint.clone(),
                can_grant,
                granted,
            };
            match store.current_content_grant(scope) {
                Ok(Some(_)) => (ConversationPermission::Granted, access(false, true)),
                Ok(None) => (
                    ConversationPermission::ApprovalRequired(
                        "Agent reply needs separate content approval for this source".into(),
                    ),
                    access(true, false),
                ),
                Err(error) => (
                    ConversationPermission::Denied(error.to_string()),
                    access(false, false),
                ),
            }
        }
    }
}

/// Applies an explicit approval or revocation for the exact bound assistant
/// reply scope. It never infers assistant access from prompt access and never
/// grants a different capability.
pub(crate) fn set_assistant_reply_grant(
    db: &Path,
    config: &(impl ContentSourceConfig + ?Sized),
    source_id: &str,
    grant: bool,
    writer: Option<&Store>,
) -> Result<(), String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let _ = writer;
        let source =
            ExtensionId::parse(source_id).map_err(|_| "invalid content source ID".to_owned())?;
        let registry = config.content_provider_registry();
        let resolver = source_resolver(config);
        let bound = agenturm_content::bind_assistant_with_registry(&registry, &resolver, &source)?;
        let scope = bound.scope().clone();
        let mut store = open_store(db)?;
        if grant {
            store
                .grant_content(&scope)
                .map_err(|error| error.to_string())?;
            if store
                .current_content_grant(&scope)
                .map_err(|error| error.to_string())?
                .is_none()
            {
                return Err("Assistant reply approval was not retained".into());
            }
        } else {
            store
                .revoke_content(scope.source_id(), scope.kind())
                .map_err(|error| error.to_string())?;
            if store
                .current_content_grant(&scope)
                .map_err(|error| error.to_string())?
                .is_some()
            {
                return Err("Assistant reply approval is still active".into());
            }
        }
        let fresh = agenturm_content::bind_assistant_with_registry(&registry, &resolver, &source)?;
        if fresh.scope() != &scope {
            return Err("The assistant reply source changed while updating access".into());
        }
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (db, config, source_id, grant, writer);
        Err("Assistant reply access requires Linux or macOS".into())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(dead_code)]
pub(crate) fn resolve_conversation_permissions(
    store: &Store,
    config: &(impl ContentSourceConfig + ?Sized),
    source: &ExtensionId,
) -> ConversationPermissions {
    ConversationPermissions {
        request: user_prompt_permission(config, source),
        reply: assistant_reply_permission(store, config, source),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(dead_code)]
pub(crate) fn read_assistant_reply_excerpt(
    db: &Path,
    config: &(impl ContentSourceConfig + ?Sized),
    source: &ExtensionId,
    selection: AssistantSelection<'_>,
    writer: Option<&Store>,
    cancel: Option<&AtomicBool>,
) -> Result<AuthorizedAssistantExcerpt, String> {
    read_assistant_reply_excerpt_cancellable(db, config, source, selection, writer, cancel)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn read_assistant_reply_excerpt_cancellable(
    db: &Path,
    config: &(impl ContentSourceConfig + ?Sized),
    source_id: &ExtensionId,
    selection: AssistantSelection<'_>,
    writer: Option<&Store>,
    cancel: Option<&AtomicBool>,
) -> Result<AuthorizedAssistantExcerpt, String> {
    check_preview_cancel(cancel)?;
    let owned;
    let store = if let Some(writer) = writer {
        writer
    } else {
        owned = open_store(db)?;
        &owned
    };
    let identity = PreviewIdentity::for_assistant(source_id, &selection);
    let registry = config.content_provider_registry();
    let (text, grant_binding, finality) =
        agenturm_content::with_selected_assistant_reply_with_registry_cancellable(
            &registry,
            store,
            &source_resolver(config),
            source_id,
            agenturm_content::AssistantSelection {
                session_id: selection.session_id,
                worker_id: selection.worker_id,
                turn_id: selection.turn_id,
                event_id: selection.event_id,
                revision: selection.revision,
                snapshot_id: selection.snapshot_id,
                history_identity: selection.history_identity,
            },
            cancel,
            |reply| {
                let finality = match reply.finality() {
                    agenturm_content::AssistantReplyFinality::Complete => {
                        conversation::ReplyFinality::Complete
                    }
                    agenturm_content::AssistantReplyFinality::Latest => {
                        conversation::ReplyFinality::Latest
                    }
                };
                (reply.text().to_owned(), reply.grant_binding(), finality)
            },
        )?;
    check_preview_cancel(cancel)?;
    Ok(AuthorizedAssistantExcerpt {
        text,
        identity,
        grant_binding,
        finality,
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn permission_failure(permission: &ConversationPermission) -> ConversationPartFailure {
    match permission {
        ConversationPermission::Granted => {
            ConversationPartFailure::Unavailable("The selected content is unavailable".into())
        }
        ConversationPermission::ApprovalRequired(reason) => {
            ConversationPartFailure::PermissionRequired(reason.clone())
        }
        ConversationPermission::Denied(reason) => ConversationPartFailure::Denied(reason.clone()),
        ConversationPermission::Unsupported(reason) => {
            ConversationPartFailure::Unavailable(reason.clone())
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn classify_conversation_error(error: &str, prompt: bool) -> ConversationPartFailure {
    if agenturm_content::assistant_text_unsupported(error)
        || error.contains("unsupported")
        || error.contains("unavailable")
        || error.contains("no provable")
    {
        return ConversationPartFailure::Unavailable(error.to_owned());
    }
    if error.contains("source changed")
        || error.contains("no longer matches")
        || error.contains("different history")
        || error.contains("snapshot")
        || error.contains("selected operation changed")
    {
        return ConversationPartFailure::Stale(error.to_owned());
    }
    if agenturm_content::requires_content_approval(error) {
        return ConversationPartFailure::PermissionRequired(error.to_owned());
    }
    if error.contains("cancelled") {
        return ConversationPartFailure::Denied(error.to_owned());
    }
    if prompt && (error.contains("Source is not configured") || error.contains("not configured")) {
        return ConversationPartFailure::Denied(error.to_owned());
    }
    ConversationPartFailure::Denied(error.to_owned())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
fn read_request_excerpt(
    store: &Store,
    config: &(impl ContentSourceConfig + ?Sized),
    source_id: &ExtensionId,
    message: &conversation::ConversationMessageRef,
    snapshot_id: Option<ReadSnapshot>,
    history_identity: Option<&str>,
    cancel: Option<&AtomicBool>,
) -> Result<String, String> {
    check_preview_cancel(cancel)?;
    let registry = config.content_provider_registry();
    let mut output = Vec::new();
    agenturm_content::reveal_selected_prompt_with_registry_cancellable(
        &registry,
        store,
        &source_resolver(config),
        source_id,
        agenturm_content::PromptSelection {
            session_id: Some(&message.session_id),
            worker_id: message.worker_id.as_deref(),
            event_id: &message.event_id,
            revision: message.revision,
            snapshot_id,
            history_identity,
        },
        &mut output,
        cancel,
    )?;
    check_preview_cancel(cancel)?;
    serde_json::from_slice(&output).map_err(|_| "Cannot decode verified prompt excerpt".to_owned())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Debug, Eq, PartialEq)]
struct ConversationCacheKey {
    db: PathBuf,
    history_identity: String,
    source_id: ExtensionId,
    session_id: String,
    worker_id: Option<String>,
    turn_id: Option<String>,
    expected_snapshot: ReadSnapshot,
    expected_history_identity: Option<String>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone)]
struct CachedConversationOverview {
    key: ConversationCacheKey,
    fingerprint: [u8; 32],
    overview: ConversationOverview,
    checked_at: Instant,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn conversation_cache() -> &'static Mutex<Vec<CachedConversationOverview>> {
    static CACHE: OnceLock<Mutex<Vec<CachedConversationOverview>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hash_field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hash_str(hasher: &mut Sha256, value: &str) {
    hash_field(hasher, value.as_bytes());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hash_path(hasher: &mut Sha256, path: &Path) {
    hash_field(hasher, path.as_os_str().to_string_lossy().as_bytes());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hash_metadata(hasher: &mut Sha256, metadata: &std::fs::Metadata) {
    hash_field(hasher, &metadata.len().to_be_bytes());
    if let Ok(modified) = metadata.modified()
        && let Ok(duration) = modified.duration_since(std::time::UNIX_EPOCH)
    {
        hash_field(hasher, &duration.as_secs().to_be_bytes());
        hash_field(hasher, &duration.subsec_nanos().to_be_bytes());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        hash_field(hasher, &metadata.dev().to_be_bytes());
        hash_field(hasher, &metadata.ino().to_be_bytes());
        hash_field(hasher, &metadata.mtime().to_be_bytes());
        hash_field(hasher, &metadata.mtime_nsec().to_be_bytes());
        hash_field(hasher, &metadata.ctime().to_be_bytes());
        hash_field(hasher, &metadata.ctime_nsec().to_be_bytes());
    }
}

/// Cheap stat-based stamp for configured source and provider inputs. It never
/// reads source bodies; any missing or large directory disables the cache.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hash_path_stamp(hasher: &mut Sha256, path: &Path) -> Option<()> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(_) => {
            hash_str(hasher, "missing");
            return Some(());
        }
    };
    if metadata.is_dir() {
        hash_str(hasher, "dir");
        hash_metadata(hasher, &metadata);
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(path).ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let metadata = entry.metadata().ok()?;
            entries.push((name, metadata));
            if entries.len() > CONVERSATION_SOURCE_ENTRY_LIMIT {
                return None;
            }
        }
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        hash_field(hasher, &(entries.len() as u64).to_be_bytes());
        for (name, metadata) in entries {
            hash_str(hasher, &name);
            hash_str(
                hasher,
                if metadata.is_dir() {
                    "dir"
                } else if metadata.is_file() {
                    "file"
                } else {
                    "other"
                },
            );
            hash_metadata(hasher, &metadata);
        }
    } else if metadata.is_file() {
        hash_str(hasher, "file");
        hash_metadata(hasher, &metadata);
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut sidecar = path.as_os_str().to_os_string();
            sidecar.push(suffix);
            match std::fs::metadata(PathBuf::from(sidecar)) {
                Ok(metadata) => {
                    hash_str(hasher, "sidecar");
                    hash_metadata(hasher, &metadata);
                }
                Err(_) => hash_str(hasher, "no-sidecar"),
            }
        }
    } else {
        hash_str(hasher, "other");
        hash_metadata(hasher, &metadata);
    }
    Some(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hash_permission(hasher: &mut Sha256, label: &str, permission: &ConversationPermission) {
    hash_str(hasher, label);
    match permission {
        ConversationPermission::Granted => hash_str(hasher, "granted"),
        ConversationPermission::ApprovalRequired(reason) => {
            hash_str(hasher, "approval-required");
            hash_str(hasher, reason);
        }
        ConversationPermission::Denied(reason) => {
            hash_str(hasher, "denied");
            hash_str(hasher, reason);
        }
        ConversationPermission::Unsupported(reason) => {
            hash_str(hasher, "unsupported");
            hash_str(hasher, reason);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hash_access(hasher: &mut Sha256, access: &AssistantAccessInfo) {
    hash_str(hasher, &access.content_kind);
    hash_str(hasher, &access.source_label);
    hash_str(hasher, &access.permits);
    hash_str(hasher, &access.revoke_hint);
    hash_str(
        hasher,
        if access.can_grant {
            "grantable"
        } else {
            "fixed"
        },
    );
    hash_str(
        hasher,
        if access.granted {
            "granted"
        } else {
            "not-granted"
        },
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hash_reference_rows(
    hasher: &mut Sha256,
    label: &str,
    refs: &[(String, agenturm_store::UserTextEvidence)],
) {
    hash_str(hasher, label);
    hash_field(hasher, &(refs.len() as u64).to_be_bytes());
    for (event_id, row) in refs {
        hash_str(hasher, event_id);
        hash_str(hasher, &row.session_id);
        hash_str(hasher, row.worker_id.as_deref().unwrap_or("\0main"));
        hash_str(hasher, &row.turn_id);
        hash_field(hasher, &row.observed_at_unix_ns.to_be_bytes());
        hash_field(hasher, &row.revision.to_be_bytes());
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
fn conversation_metadata_fingerprint(
    config: &(impl ContentSourceConfig + ?Sized),
    store: &Store,
    scope: &conversation::ConversationScope,
    expected_snapshot: ReadSnapshot,
    actual_history: &str,
    permissions: &ConversationPermissions,
    access: &AssistantAccessInfo,
) -> Option<[u8; 32]> {
    let mut hasher = Sha256::new();
    hash_str(&mut hasher, "agenturm-conversation-metadata/1");
    hash_str(&mut hasher, scope.source_id.as_str());
    hash_str(&mut hasher, &scope.session_id);
    hash_str(&mut hasher, scope.worker_id.as_deref().unwrap_or("\0main"));
    hash_str(&mut hasher, scope.turn_id.as_deref().unwrap_or("\0session"));
    hash_str(&mut hasher, &format!("{expected_snapshot:?}"));
    hash_str(&mut hasher, actual_history);
    hash_permission(&mut hasher, "request", &permissions.request);
    hash_permission(&mut hasher, "reply", &permissions.reply);
    hash_access(&mut hasher, access);
    let registry = config.content_provider_registry();
    let resolver = source_resolver(config);
    match config.resolve_content_source(&scope.source_id) {
        Ok(resolved) => {
            hash_str(&mut hasher, &resolved.source_id);
            hash_str(&mut hasher, &resolved.plugin_id);
            hash_path(&mut hasher, &resolved.plugin_host);
            hash_path(&mut hasher, &resolved.adapter);
            hash_str(
                &mut hasher,
                resolved.artifact_sha256.as_deref().unwrap_or("\0none"),
            );
            for feature in resolved.features.as_deref().unwrap_or_default() {
                hash_str(&mut hasher, feature);
            }
            hash_path(&mut hasher, &resolved.source_root);
            hash_path_stamp(&mut hasher, &resolved.plugin_host)?;
            hash_path_stamp(&mut hasher, &resolved.adapter)?;
            hash_path_stamp(&mut hasher, &resolved.source_root)?;
        }
        Err(error) => {
            hash_str(&mut hasher, "resolve-error");
            hash_str(&mut hasher, &error);
        }
    }
    if matches!(permissions.request, ConversationPermission::Granted) {
        let bound =
            agenturm_content::bind_with_registry(&registry, &resolver, &scope.source_id, None)
                .ok()?;
        hash_field(&mut hasher, &bound.scope().source_fingerprint());
        let refs = store
            .current_user_text_references(
                bound.scope(),
                &scope.session_id,
                scope.worker_id.as_deref(),
            )
            .ok()?;
        hash_reference_rows(&mut hasher, "prompts", &refs);
    }
    if matches!(
        permissions.reply,
        ConversationPermission::Granted | ConversationPermission::ApprovalRequired(_)
    ) {
        let bound =
            agenturm_content::bind_assistant_with_registry(&registry, &resolver, &scope.source_id)
                .ok()?;
        hash_field(&mut hasher, &bound.scope().source_fingerprint());
        match store.current_content_grant(bound.scope()) {
            Ok(Some(grant)) => hash_field(&mut hasher, &grant.binding_fingerprint()),
            Ok(None) => hash_str(&mut hasher, "no-grant"),
            Err(_) => return None,
        }
        let refs = store
            .current_assistant_text_references(
                bound.scope(),
                &scope.session_id,
                scope.worker_id.as_deref(),
            )
            .ok()?;
        hash_str(&mut hasher, "assistant");
        hash_field(&mut hasher, &(refs.len() as u64).to_be_bytes());
        for (event_id, row) in refs {
            hash_str(&mut hasher, &event_id);
            hash_str(&mut hasher, &row.session_id);
            hash_str(&mut hasher, row.worker_id.as_deref().unwrap_or("\0main"));
            hash_str(&mut hasher, &row.turn_id);
            hash_field(&mut hasher, &row.observed_at_unix_ns.to_be_bytes());
            hash_field(&mut hasher, &row.revision.to_be_bytes());
        }
    }
    Some(hasher.finalize().into())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn conversation_cache_key(
    db: &Path,
    history_identity: String,
    scope: &conversation::ConversationScope,
    expected_snapshot: ReadSnapshot,
    expected_history_identity: Option<&str>,
) -> ConversationCacheKey {
    ConversationCacheKey {
        db: std::fs::canonicalize(db).unwrap_or_else(|_| db.to_path_buf()),
        history_identity,
        source_id: scope.source_id.clone(),
        session_id: scope.session_id.clone(),
        worker_id: scope.worker_id.clone(),
        turn_id: scope.turn_id.clone(),
        expected_snapshot,
        expected_history_identity: expected_history_identity.map(str::to_owned),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Copy, Eq, PartialEq)]
enum SnapshotPresence {
    Present,
    Missing,
    Invalid,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn snapshot_presence(
    store: &Store,
    source_id: &ExtensionId,
    message: &conversation::ConversationMessageRef,
    expected_snapshot: ReadSnapshot,
    cache: &mut BTreeMap<(String, u32), SnapshotPresence>,
) -> SnapshotPresence {
    let key = (message.event_id.clone(), message.revision);
    if let Some(presence) = cache.get(&key) {
        return *presence;
    }
    let presence = match store.contains_observation_at_snapshot(
        source_id,
        &message.event_id,
        message.revision,
        expected_snapshot,
    ) {
        Ok(true) => SnapshotPresence::Present,
        Ok(false) => SnapshotPresence::Missing,
        Err(_) => SnapshotPresence::Invalid,
    };
    cache.insert(key, presence);
    presence
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn selected_messages(
    selection: &conversation::ConversationSelection,
) -> Vec<&conversation::ConversationMessageRef> {
    let mut messages = Vec::new();
    if let Some(message) = &selection.original_request {
        messages.push(message);
    }
    if let Some(message) = &selection.latest_instruction {
        messages.push(message);
    }
    if let Some(message) = &selection.pending_question {
        messages.push(message);
    }
    if let Some(reply) = &selection.reply {
        messages.push(&reply.message);
    }
    messages
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn conversation_selection_coherent(
    store: &Store,
    overview: &ConversationOverview,
    expected_snapshot: ReadSnapshot,
) -> Result<bool, String> {
    let source_id = &overview.scope.source_id;
    let mut presence = BTreeMap::new();
    for message in selected_messages(&overview.selection) {
        if snapshot_presence(store, source_id, message, expected_snapshot, &mut presence)
            != SnapshotPresence::Present
        {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cached_conversation_overview(
    key: &ConversationCacheKey,
    fingerprint: [u8; 32],
    store: &Store,
    expected_snapshot: ReadSnapshot,
) -> Option<ConversationOverview> {
    let now = Instant::now();
    let mut cache = conversation_cache().lock().ok()?;
    cache.retain(|entry| now.duration_since(entry.checked_at) < CONVERSATION_CACHE_TTL);
    let index = cache
        .iter()
        .position(|entry| &entry.key == key && entry.fingerprint == fingerprint)?;
    let overview = cache[index].overview.clone();
    match conversation_selection_coherent(store, &overview, expected_snapshot) {
        Ok(true) => {
            cache[index].checked_at = now;
            Some(overview)
        }
        _ => {
            cache.remove(index);
            None
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn store_conversation_overview(
    key: ConversationCacheKey,
    fingerprint: [u8; 32],
    overview: &ConversationOverview,
) {
    if overview.stale.is_some() {
        return;
    }
    let Ok(mut cache) = conversation_cache().lock() else {
        return;
    };
    let now = Instant::now();
    cache.retain(|entry| {
        now.duration_since(entry.checked_at) < CONVERSATION_CACHE_TTL
            && !(entry.key.db == key.db && entry.key.source_id == key.source_id)
    });
    cache.push(CachedConversationOverview {
        key,
        fingerprint,
        overview: overview.clone(),
        checked_at: now,
    });
    if cache.len() > CONVERSATION_CACHE_CAPACITY {
        let overflow = cache.len() - CONVERSATION_CACHE_CAPACITY;
        cache.drain(0..overflow);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_request_excerpt_for_message(
    store: &Store,
    config: &(impl ContentSourceConfig + ?Sized),
    source_id: &ExtensionId,
    message: &conversation::ConversationMessageRef,
    expected_snapshot: ReadSnapshot,
    actual_history: &str,
    cancel: Option<&AtomicBool>,
) -> Result<String, String> {
    read_request_excerpt(
        store,
        config,
        source_id,
        message,
        Some(expected_snapshot),
        Some(actual_history),
        cancel,
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn assistant_selection_for<'a>(
    message: &'a conversation::ConversationMessageRef,
    snapshot: ReadSnapshot,
    history: &'a str,
) -> AssistantSelection<'a> {
    AssistantSelection {
        session_id: &message.session_id,
        worker_id: message.worker_id.as_deref(),
        turn_id: &message.turn_id,
        event_id: &message.event_id,
        revision: message.revision,
        snapshot_id: Some(snapshot),
        history_identity: Some(history),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
fn read_assistant_reply_for_message(
    db: &Path,
    config: &(impl ContentSourceConfig + ?Sized),
    store: &Store,
    source_id: &ExtensionId,
    reply_ref: &conversation::ConversationReplyRef,
    metadata: Option<(Option<ReadSnapshot>, Option<String>)>,
    expected_snapshot: ReadSnapshot,
    expected_history_identity: Option<&str>,
    actual_history: &str,
    cancel: Option<&AtomicBool>,
) -> Result<AuthorizedAssistantExcerpt, String> {
    let message = &reply_ref.message;
    let snapshot = expected_snapshot;
    let history = metadata
        .as_ref()
        .and_then(|(_, history)| history.as_deref())
        .or(expected_history_identity)
        .unwrap_or(actual_history);
    match read_assistant_reply_excerpt_cancellable(
        db,
        config,
        source_id,
        assistant_selection_for(message, snapshot, history),
        Some(store),
        cancel,
    ) {
        Ok(excerpt) => Ok(excerpt),
        Err(error) => {
            // A concurrent ordinary update can advance the store snapshot
            // between metadata listing and proof. Refresh only the exact
            // reference metadata once; every proof check still runs.
            if !error.contains("selected revision is unavailable in the current source commit") {
                return Err(error);
            }
            let references = list_assistant_references_cancellable(
                db,
                config,
                source_id,
                &message.session_id,
                message.worker_id.as_deref(),
                Some(store),
                cancel,
            )?;
            let Some(fresh) = references.iter().find(|reference| {
                reference.event_id == message.event_id
                    && reference.revision == message.revision
                    && reference.turn_id == message.turn_id
            }) else {
                return Err(error);
            };
            let identity = store
                .history_identity()
                .map_err(|error| error.to_string())?;
            let history = fresh.history_identity.as_deref().unwrap_or(&identity);
            read_assistant_reply_excerpt_cancellable(
                db,
                config,
                source_id,
                assistant_selection_for(message, expected_snapshot, history),
                Some(store),
                cancel,
            )
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn load_conversation_overview(
    db: &Path,
    config: &(impl ContentSourceConfig + ?Sized),
    scope: conversation::ConversationScope,
    expected_snapshot: ReadSnapshot,
    expected_history_identity: Option<&str>,
    writer: Option<&Store>,
    cancel: Option<&AtomicBool>,
) -> Result<ConversationOverview, String> {
    check_preview_cancel(cancel)?;
    let opened;
    let store = if let Some(writer) = writer {
        writer
    } else {
        opened = open_store(db)?;
        &opened
    };
    let request_permission = user_prompt_permission(config, &scope.source_id);
    let (reply_permission, mut access) =
        assistant_reply_permission_and_access(store, config, &scope.source_id);
    let permissions = ConversationPermissions {
        request: request_permission.clone(),
        reply: reply_permission.clone(),
    };
    let actual_history = store
        .history_identity()
        .map_err(|error| error.to_string())?;
    let history_changed =
        expected_history_identity.is_some_and(|expected| expected != actual_history);
    let cache_key = conversation_cache_key(
        db,
        actual_history.clone(),
        &scope,
        expected_snapshot,
        expected_history_identity,
    );
    let metadata_fingerprint = (!history_changed)
        .then(|| {
            conversation_metadata_fingerprint(
                config,
                store,
                &scope,
                expected_snapshot,
                &actual_history,
                &permissions,
                &access,
            )
        })
        .flatten();
    if let Some(fingerprint) = metadata_fingerprint
        && let Some(cached) =
            cached_conversation_overview(&cache_key, fingerprint, store, expected_snapshot)
    {
        return Ok(cached);
    }

    let mut request_refs = Vec::new();
    let mut request_list_failure = None;
    if matches!(request_permission, ConversationPermission::Granted) {
        match list_user_prompts_cancellable(
            db,
            config,
            &scope.source_id,
            &scope.session_id,
            scope.worker_id.as_deref(),
            Some(store),
            cancel,
        ) {
            Ok(references) => {
                for reference in &references {
                    if reference
                        .history_identity
                        .as_deref()
                        .is_some_and(|history| history != actual_history)
                    {
                        continue;
                    }
                    request_refs.push(conversation::ConversationMessageRef {
                        source_id: scope.source_id.clone(),
                        session_id: scope.session_id.clone(),
                        worker_id: scope.worker_id.clone(),
                        turn_id: reference.turn_id.clone(),
                        event_id: reference.event_id.clone(),
                        revision: reference.revision,
                        observed_at_unix_ns: reference.observed_at_unix_ns,
                    });
                }
            }
            Err(error) => {
                request_list_failure = Some(classify_conversation_error(&error, true));
            }
        }
    } else {
        request_list_failure = Some(permission_failure(&request_permission));
    }
    let requests_truncated = request_refs.len() >= agenturm_store::MAX_PROMPT_REFERENCES;

    let mut assistant_meta = BTreeMap::new();
    let mut reply_refs = Vec::new();
    let mut reply_list_failure = None;
    let mut effective_reply_permission = reply_permission.clone();
    if matches!(
        effective_reply_permission,
        ConversationPermission::Granted | ConversationPermission::ApprovalRequired(_)
    ) {
        match list_assistant_references_cancellable(
            db,
            config,
            &scope.source_id,
            &scope.session_id,
            scope.worker_id.as_deref(),
            Some(store),
            cancel,
        ) {
            Ok(references) => {
                for reference in &references {
                    if reference
                        .history_identity
                        .as_deref()
                        .is_some_and(|history| history != actual_history)
                    {
                        continue;
                    }
                    assistant_meta.insert(
                        (reference.event_id.clone(), reference.revision),
                        (reference.snapshot_id, reference.history_identity.clone()),
                    );
                    reply_refs.push(conversation::ConversationReplyRef {
                        message: conversation::ConversationMessageRef {
                            source_id: scope.source_id.clone(),
                            session_id: scope.session_id.clone(),
                            worker_id: scope.worker_id.clone(),
                            turn_id: reference.turn_id.clone(),
                            event_id: reference.event_id.clone(),
                            revision: reference.revision,
                            observed_at_unix_ns: reference.observed_at_unix_ns,
                        },
                        in_reply_to: None,
                        visibility: conversation::ReplyVisibility::Visible,
                        finality: None,
                    });
                }
            }
            Err(error) => {
                if agenturm_content::assistant_text_unsupported(&error) {
                    effective_reply_permission = ConversationPermission::Unsupported(error.clone());
                }
                reply_list_failure = Some(classify_conversation_error(&error, false));
            }
        }
    } else {
        reply_list_failure = Some(permission_failure(&effective_reply_permission));
    }
    access.can_grant = matches!(
        effective_reply_permission,
        ConversationPermission::ApprovalRequired(_)
    );
    access.granted = matches!(effective_reply_permission, ConversationPermission::Granted);
    let replies_truncated = reply_refs.len() >= agenturm_store::MAX_ASSISTANT_REFERENCES;

    let references = conversation::ConversationReferences {
        requests: request_refs,
        replies: reply_refs,
        requests_truncated,
        replies_truncated,
    };
    let mut selection = conversation::select_conversation(&scope, &references);
    // When reply metadata could not be listed at all (unsupported capability
    // or a denial), absence of a reply is not evidence of a pending answer;
    // keep observed work and the user request without claiming the agent is
    // still waiting.
    let reply_metadata_unavailable = selection.reply.is_none()
        && selection.reply_absence == conversation::ReplyAbsence::ReplyUnavailable;
    if (reply_list_failure.is_some() || reply_metadata_unavailable) && selection.reply.is_none() {
        selection.pending_question = None;
    }
    let mut presence = BTreeMap::new();
    let selected_available =
        |message: &conversation::ConversationMessageRef,
         presence: &mut BTreeMap<(String, u32), SnapshotPresence>| {
            snapshot_presence(
                store,
                &scope.source_id,
                message,
                expected_snapshot,
                presence,
            ) == SnapshotPresence::Present
        };
    let request_available = !history_changed
        && selection
            .original_request
            .as_ref()
            .is_none_or(|message| selected_available(message, &mut presence));
    let latest_available = !history_changed
        && selection
            .latest_instruction
            .as_ref()
            .is_none_or(|message| selected_available(message, &mut presence));
    let pending_available = !history_changed
        && selection
            .pending_question
            .as_ref()
            .is_none_or(|message| selected_available(message, &mut presence));
    let reply_available = !history_changed
        && selection
            .reply
            .as_ref()
            .is_none_or(|reply| selected_available(&reply.message, &mut presence));
    let stale = (history_changed
        || !request_available
        || !latest_available
        || !pending_available
        || !reply_available)
        .then(|| CONVERSATION_REFRESH_REQUIRED.to_owned());
    let truncated = selection.truncated;
    let notice = if let Some(reason) = &stale {
        Some(reason.clone())
    } else if truncated {
        Some("Older conversation references were truncated".into())
    } else {
        None
    };

    let same_ref = |left: &conversation::ConversationMessageRef,
                    right: &conversation::ConversationMessageRef| {
        left.event_id == right.event_id
            && left.revision == right.revision
            && left.turn_id == right.turn_id
            && left.worker_id == right.worker_id
            && left.source_id == right.source_id
            && left.session_id == right.session_id
    };

    let mut request = None;
    let mut request_failure = request_list_failure.clone();
    if let Some(message) = selection.original_request.as_ref() {
        if !request_available {
            request_failure = Some(ConversationPartFailure::Stale(
                CONVERSATION_REFRESH_REQUIRED.into(),
            ));
        } else if matches!(request_permission, ConversationPermission::Granted) {
            match read_request_excerpt_for_message(
                store,
                config,
                &scope.source_id,
                message,
                expected_snapshot,
                &actual_history,
                cancel,
            ) {
                Ok(text) => {
                    request = Some(ConversationExcerpt {
                        text,
                        grant_binding: None,
                    });
                }
                Err(error) => {
                    request_failure = Some(classify_conversation_error(&error, true));
                }
            }
        } else {
            request_failure = Some(permission_failure(&request_permission));
        }
    }

    let mut latest_instruction = None;
    let mut latest_instruction_failure = request_list_failure.clone();
    if let Some(message) = selection.latest_instruction.as_ref() {
        if let Some(original) = selection.original_request.as_ref()
            && same_ref(original, message)
        {
            latest_instruction = request.as_ref().map(|excerpt| ConversationExcerpt {
                text: excerpt.text.clone(),
                grant_binding: None,
            });
            latest_instruction_failure = request_failure.clone();
        } else if !latest_available {
            latest_instruction_failure = Some(ConversationPartFailure::Stale(
                CONVERSATION_REFRESH_REQUIRED.into(),
            ));
        } else if matches!(request_permission, ConversationPermission::Granted) {
            match read_request_excerpt_for_message(
                store,
                config,
                &scope.source_id,
                message,
                expected_snapshot,
                &actual_history,
                cancel,
            ) {
                Ok(text) => {
                    latest_instruction = Some(ConversationExcerpt {
                        text,
                        grant_binding: None,
                    });
                }
                Err(error) => {
                    latest_instruction_failure = Some(classify_conversation_error(&error, true));
                }
            }
        } else {
            latest_instruction_failure = Some(permission_failure(&request_permission));
        }
    }

    let mut pending_question = None;
    let mut pending_question_failure = request_list_failure.clone();
    if let Some(message) = selection.pending_question.as_ref() {
        if let Some(original) = selection.original_request.as_ref()
            && same_ref(original, message)
        {
            pending_question = request.as_ref().map(|excerpt| ConversationExcerpt {
                text: excerpt.text.clone(),
                grant_binding: None,
            });
            pending_question_failure = request_failure.clone();
        } else if let Some(latest) = selection.latest_instruction.as_ref()
            && same_ref(latest, message)
        {
            pending_question = latest_instruction
                .as_ref()
                .map(|excerpt| ConversationExcerpt {
                    text: excerpt.text.clone(),
                    grant_binding: None,
                });
            pending_question_failure = latest_instruction_failure.clone();
        } else if !pending_available {
            pending_question_failure = Some(ConversationPartFailure::Stale(
                CONVERSATION_REFRESH_REQUIRED.into(),
            ));
        } else if matches!(request_permission, ConversationPermission::Granted) {
            match read_request_excerpt_for_message(
                store,
                config,
                &scope.source_id,
                message,
                expected_snapshot,
                &actual_history,
                cancel,
            ) {
                Ok(text) => {
                    pending_question = Some(ConversationExcerpt {
                        text,
                        grant_binding: None,
                    });
                }
                Err(error) => {
                    pending_question_failure = Some(classify_conversation_error(&error, true));
                }
            }
        } else {
            pending_question_failure = Some(permission_failure(&request_permission));
        }
    }

    let mut reply = None;
    let mut reply_identity = None;
    let mut reply_finality = None;
    let mut reply_failure = reply_list_failure.clone();
    if selection.reply.is_some() {
        if !reply_available {
            reply_failure = Some(ConversationPartFailure::Stale(
                CONVERSATION_REFRESH_REQUIRED.into(),
            ));
        } else {
            match &effective_reply_permission {
                ConversationPermission::Granted => {
                    let mut candidates = conversation::reply_candidates(&selection, &references);
                    if candidates.is_empty()
                        && let Some(current) = selection.reply.clone()
                    {
                        candidates.push(current);
                    }
                    let mut failure: Option<String> = None;
                    for (index, candidate) in candidates.iter().enumerate() {
                        let metadata = assistant_meta
                            .get(&(
                                candidate.message.event_id.clone(),
                                candidate.message.revision,
                            ))
                            .cloned();
                        match read_assistant_reply_for_message(
                            db,
                            config,
                            store,
                            &scope.source_id,
                            candidate,
                            metadata,
                            expected_snapshot,
                            expected_history_identity,
                            &actual_history,
                            cancel,
                        ) {
                            Ok(excerpt) => {
                                reply_finality = Some(excerpt.finality);
                                reply_identity = Some(excerpt.identity);
                                reply = Some(ConversationExcerpt {
                                    text: excerpt.text,
                                    grant_binding: Some(excerpt.grant_binding),
                                });
                                selection.reply = Some(candidate.clone());
                                selection.reply_finality = Some(excerpt.finality);
                                selection.reply_absence = conversation::ReplyAbsence::None;
                                failure = None;
                                break;
                            }
                            Err(error) => {
                                if agenturm_content::requires_content_approval(&error) {
                                    access.can_grant = true;
                                    access.granted = false;
                                }
                                let more = index + 1 < candidates.len();
                                if more && agenturm_content::assistant_text_unavailable(&error) {
                                    failure = Some(error);
                                    continue;
                                }
                                failure = Some(error);
                                break;
                            }
                        }
                    }
                    if let Some(error) = failure {
                        reply_failure = Some(classify_conversation_error(&error, false));
                    }
                }
                ConversationPermission::ApprovalRequired(reason) => {
                    reply_failure =
                        Some(ConversationPartFailure::PermissionRequired(reason.clone()));
                }
                ConversationPermission::Unsupported(reason) => {
                    reply_failure = Some(ConversationPartFailure::Unavailable(reason.clone()));
                }
                ConversationPermission::Denied(reason) => {
                    reply_failure = Some(classify_conversation_error(reason, false));
                }
            }
        }
    }

    let overview = ConversationOverview {
        scope,
        selection,
        permissions: ConversationPermissions {
            request: request_permission,
            reply: effective_reply_permission,
        },
        access,
        request,
        latest_instruction,
        pending_question,
        reply,
        reply_identity,
        reply_finality,
        request_failure,
        latest_instruction_failure,
        pending_question_failure,
        reply_failure,
        stale,
        truncated,
        notice,
    };
    if let Some(fingerprint) = metadata_fingerprint
        && !history_changed
    {
        store_conversation_overview(cache_key, fingerprint, &overview);
    }
    Ok(overview)
}

/// Exact identity for one temporary preview result. Every component that can
/// change authorization or retained content is part of the key.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PreviewKind {
    UserPrompt,
    AssistantReply,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(dead_code)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PreviewIdentity {
    pub(crate) source: ExtensionId,
    pub(crate) session: Option<String>,
    pub(crate) worker: Option<String>,
    pub(crate) turn_id: Option<String>,
    pub(crate) kind: PreviewKind,
    pub(crate) event_id: String,
    pub(crate) revision: u32,
    pub(crate) snapshot_id: Option<ReadSnapshot>,
    pub(crate) history_identity: Option<String>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(dead_code)]
impl PreviewIdentity {
    pub(crate) fn of(source: &ExtensionId, selection: &PromptSelection<'_>) -> Self {
        Self {
            source: source.clone(),
            session: Some(selection.session_id.to_owned()),
            worker: selection.worker_id.map(str::to_owned),
            turn_id: None,
            kind: PreviewKind::UserPrompt,
            event_id: selection.event_id.to_owned(),
            revision: selection.revision,
            snapshot_id: selection.snapshot_id,
            history_identity: selection.history_identity.map(str::to_owned),
        }
    }

    pub(crate) fn for_assistant(source: &ExtensionId, selection: &AssistantSelection<'_>) -> Self {
        Self {
            source: source.clone(),
            session: Some(selection.session_id.to_owned()),
            worker: selection.worker_id.map(str::to_owned),
            turn_id: Some(selection.turn_id.to_owned()),
            kind: PreviewKind::AssistantReply,
            event_id: selection.event_id.to_owned(),
            revision: selection.revision,
            snapshot_id: selection.snapshot_id,
            history_identity: selection.history_identity.map(str::to_owned),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PreviewGeneration(pub(crate) u64);

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(dead_code)]
#[derive(Clone, Debug, Eq, PartialEq)]
struct TemporaryPreview {
    generation: PreviewGeneration,
    grant_binding: [u8; 32],
    text: String,
}

/// Temporary verified previews keyed to exact revision, scope, grant binding
/// and generation. A revocation or source replacement increments the
/// generation and removes matching entries so A -> B -> A cannot paint an old
/// body.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(dead_code)]
#[derive(Debug, Default)]
pub(crate) struct PreviewResults {
    generation: PreviewGeneration,
    entries: Vec<(PreviewIdentity, TemporaryPreview)>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(dead_code)]
impl PreviewResults {
    pub(crate) fn generation(&self) -> PreviewGeneration {
        self.generation
    }

    pub(crate) fn insert(
        &mut self,
        identity: PreviewIdentity,
        grant_binding: [u8; 32],
        text: String,
    ) -> PreviewGeneration {
        let entry = TemporaryPreview {
            generation: self.generation,
            grant_binding,
            text,
        };
        if let Some((_, existing)) = self
            .entries
            .iter_mut()
            .find(|(candidate, _)| *candidate == identity)
        {
            *existing = entry;
        } else {
            self.entries.push((identity, entry));
        }
        self.generation
    }

    pub(crate) fn get(
        &self,
        identity: &PreviewIdentity,
        grant_binding: [u8; 32],
        generation: PreviewGeneration,
    ) -> Option<&str> {
        let (_, entry) = self
            .entries
            .iter()
            .find(|(candidate, _)| candidate == identity)?;
        (entry.generation == generation
            && entry.generation == self.generation
            && entry.grant_binding == grant_binding)
            .then_some(entry.text.as_str())
    }

    pub(crate) fn invalidate(&mut self) -> PreviewGeneration {
        self.entries.clear();
        self.generation = PreviewGeneration(self.generation.0.wrapping_add(1));
        self.generation
    }

    pub(crate) fn revoke_source(&mut self, source: &ExtensionId) -> PreviewGeneration {
        self.entries
            .retain(|(identity, _)| &identity.source != source);
        self.generation = PreviewGeneration(self.generation.0.wrapping_add(1));
        self.generation
    }

    /// Publishes one transient excerpt and returns the exact receipt a late
    /// delivery must present. Generation, grant binding and full selection
    /// identity are all checked on retrieval.
    pub(crate) fn publish(
        &mut self,
        identity: PreviewIdentity,
        grant_binding: [u8; 32],
        text: String,
    ) -> PreviewReceipt {
        let generation = self.insert(identity.clone(), grant_binding, text);
        PreviewReceipt {
            identity,
            grant_binding,
            generation,
        }
    }

    pub(crate) fn resolve(&self, receipt: &PreviewReceipt) -> Option<&str> {
        self.get(&receipt.identity, receipt.grant_binding, receipt.generation)
    }
}

/// Exact token for one transient preview publication. A stale delivery after
/// invalidation, revocation, source replacement or selection change resolves
/// to no body.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(dead_code)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PreviewReceipt {
    pub(crate) identity: PreviewIdentity,
    pub(crate) grant_binding: [u8; 32],
    pub(crate) generation: PreviewGeneration,
}

/// Sends an exact locally selected prompt after proving its source bytes.
pub(super) struct PromptSelection<'a> {
    pub session_id: &'a str,
    pub worker_id: Option<&'a str>,
    pub event_id: &'a str,
    pub revision: u32,
    pub snapshot_id: Option<ReadSnapshot>,
    pub history_identity: Option<&'a str>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(super) fn open_source_authority<'a>(
    db: &Path,
    config: &'a (impl ContentSourceConfig + ?Sized),
) -> Result<(Store, Box<agenturm_content::SourceResolver<'a>>), String> {
    Ok((open_store(db)?, Box::new(source_resolver(config))))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(super) fn with_verified_prompt<T>(
    db: &Path,
    config: &(impl ContentSourceConfig + ?Sized),
    source_id: &ExtensionId,
    selection: PromptSelection<'_>,
    consume: impl FnOnce(&agenturm_content::VerifiedPrompt) -> T,
) -> Result<T, String> {
    let store = open_store(db)?;
    let registry = config.content_provider_registry();
    agenturm_content::with_selected_prompt_with_registry(
        &registry,
        &store,
        &source_resolver(config),
        source_id,
        agenturm_content::PromptSelection {
            session_id: Some(selection.session_id),
            worker_id: selection.worker_id,
            event_id: selection.event_id,
            revision: selection.revision,
            snapshot_id: selection.snapshot_id,
            history_identity: selection.history_identity,
        },
        consume,
    )
}

/// One verified prompt delivery shared by the cockpit and CLI prompt reads.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn reveal_prompt_selection(
    writer: &Store,
    config: &(impl ContentSourceConfig + ?Sized),
    source_id: &ExtensionId,
    selection: agenturm_content::PromptSelection<'_>,
    output: &mut dyn Write,
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    let registry = config.content_provider_registry();
    agenturm_content::reveal_selected_prompt_with_registry_cancellable(
        &registry,
        writer,
        &source_resolver(config),
        source_id,
        selection,
        output,
        cancel,
    )
}

pub(super) fn reveal_user_prompt(
    db: &Path,
    config: &(impl ContentSourceConfig + ?Sized),
    source_id: &ExtensionId,
    selection: PromptSelection<'_>,
    output: &mut dyn Write,
    writer: Option<&Store>,
) -> Result<(), String> {
    reveal_user_prompt_cancellable(db, config, source_id, selection, output, writer, None)
}

pub(super) fn reveal_user_prompt_cancellable(
    db: &Path,
    config: &(impl ContentSourceConfig + ?Sized),
    source_id: &ExtensionId,
    selection: PromptSelection<'_>,
    output: &mut dyn Write,
    writer: Option<&Store>,
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        check_preview_cancel(cancel)?;
        let owned;
        let writer = if let Some(writer) = writer {
            writer
        } else {
            owned = Store::open_read_only(db).map_err(|error| error.to_string())?;
            &owned
        };
        reveal_prompt_selection(
            writer,
            config,
            source_id,
            agenturm_content::PromptSelection {
                session_id: Some(selection.session_id),
                worker_id: selection.worker_id,
                event_id: selection.event_id,
                revision: selection.revision,
                snapshot_id: selection.snapshot_id,
                history_identity: selection.history_identity,
            },
            output,
            cancel,
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (db, config, source_id, selection, output, writer, cancel);
        Err("Prompt preview is unavailable on this platform".into())
    }
}

pub(super) fn reveal_operation_detail(
    db: &Path,
    config: &(impl ContentSourceConfig + ?Sized),
    source_id: &ExtensionId,
    kind: OperationDetailKind,
    selection: &agenturm_store::CodexOperationSelection<'_>,
    output: &mut dyn Write,
    writer: Option<&Store>,
) -> Result<(), String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        if let Some(writer) = writer {
            operations::reveal_operation_fenced(
                writer, config, source_id, kind, selection, output, true,
            )
        } else {
            operations::reveal_operation_fenced(
                &open_store(db)?,
                config,
                source_id,
                kind,
                selection,
                output,
                true,
            )
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (db, config, source_id, kind, selection, output, writer);
        Err("Operation detail preview is unavailable on this platform".into())
    }
}

pub(super) fn reveal_review_edit(
    db: &Path,
    config: &(impl ContentSourceConfig + ?Sized),
    selected: &ReviewEditSelection,
    output: &mut dyn Write,
    writer: Option<&Store>,
) -> Result<(), String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let operation = &selected.operation;
        if operation.kind != OperationDetailKind::Edit {
            return Err("The selected Review occurrence is not a file edit".into());
        }
        let source = ExtensionId::parse(&operation.source_id).map_err(|error| error.to_string())?;
        let opened;
        let store = if let Some(writer) = writer {
            writer
        } else {
            opened = open_store(db)?;
            &opened
        };
        let registry = config.content_provider_registry();
        agenturm_content::with_verified_edit_with_registry(
            &registry,
            store,
            &source_resolver(config),
            &source,
            &agenturm_store::CodexOperationSelection {
                session_id: &operation.session_id,
                worker_id: operation.worker_id.as_deref(),
                turn_id: Some(&operation.turn_id),
                operation_id: &operation.operation_id,
                event_id: &operation.event_id,
                revision: operation.revision,
            },
            |edit| {
                if store
                    .history_identity()
                    .map_err(|error| error.to_string())?
                    != selected.history_identity
                    || !store
                        .contains_observation_at_snapshot(
                            &source,
                            &operation.event_id,
                            operation.revision,
                            selected.snapshot_id,
                        )
                        .map_err(|error| error.to_string())?
                {
                    return Err("The edit is unavailable at the selected Review snapshot".into());
                }
                store
                    .verify_content_writer()
                    .map_err(|error| error.to_string())?;
                edit.write_terminal(output)
            },
        )?
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (db, config, selected, output, writer);
        Err("Review edit preview is unavailable on this platform".into())
    }
}

pub fn execute_content_stdout(options: &ContentOptions) -> Result<(), String> {
    if matches!(
        options.action,
        Action::Preview { .. } | Action::PreviewOperation { .. }
    ) {
        crate::with_private_stdout(|output| execute_content(options, output))
    } else {
        execute_content(options, &mut std::io::stdout().lock())
    }
}

/// The caller's sink must complete all private writes and flush promptly
/// or return an error. The CLI uses a deadline-aware stdout sink.
pub fn execute_content(options: &ContentOptions, output: &mut dyn Write) -> Result<(), String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        match &options.action {
            Action::List { .. } | Action::Preview { .. } => portable::execute(options, output),
            Action::Revoke { .. } => execute_revoke(options, output),
            _ => operations::execute(options, output),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (options, output);
        Err("Content preview is unavailable on this platform".into())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn revoke_kind(kind: ContentOperationKind) -> agenturm_store::ContentKind {
    use agenturm_store::ContentKind;
    match kind {
        ContentOperationKind::Mcp => ContentKind::CodexMcpPayload,
        ContentOperationKind::PiMcp => ContentKind::PiMcpDetail,
        ContentOperationKind::ClaudeMcp => ContentKind::ClaudeMcpPayload,
        ContentOperationKind::Edit => ContentKind::CodexEditDetail,
        ContentOperationKind::PiEdit => ContentKind::PiEditDetail,
        ContentOperationKind::ClaudeEdit => ContentKind::ClaudeEditDetail,
        ContentOperationKind::OpenCodeEdit => ContentKind::OpenCodeEditDetail,
        ContentOperationKind::Assistant => ContentKind::OpenCodeAssistantText,
        ContentOperationKind::Command => ContentKind::CodexCommandDetail,
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn operation_description(kind: ContentOperationKind) -> &'static str {
    match kind {
        ContentOperationKind::Mcp => "MCP payload",
        ContentOperationKind::PiMcp => "MCP payload",
        ContentOperationKind::ClaudeMcp => "MCP payload",
        ContentOperationKind::Edit
        | ContentOperationKind::PiEdit
        | ContentOperationKind::ClaudeEdit
        | ContentOperationKind::OpenCodeEdit => "file edit",
        ContentOperationKind::Assistant => "assistant reply",
        ContentOperationKind::Command => "command invocation",
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn revoke_label(kind: ContentOperationKind) -> &'static str {
    match kind {
        ContentOperationKind::ClaudeMcp => "Claude Code",
        ContentOperationKind::PiMcp => "Pi",
        ContentOperationKind::Mcp | ContentOperationKind::Edit | ContentOperationKind::Command => {
            "Codex"
        }
        ContentOperationKind::ClaudeEdit => "Claude Code",
        ContentOperationKind::PiEdit => "Pi",
        ContentOperationKind::OpenCodeEdit => "OpenCode",
        ContentOperationKind::Assistant => "Assistant reply",
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn write_output(output: &mut dyn Write, bytes: &[u8]) -> Result<(), String> {
    output
        .write_all(bytes)
        .and_then(|()| output.flush())
        .map_err(|_| "cannot write content output".into())
}

/// Deny-only grant revocation, separate from both prompt reads and binding.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn execute_revoke(options: &ContentOptions, output: &mut dyn Write) -> Result<(), String> {
    match &options.action {
        Action::Revoke { kind: Some(kind) } => {
            let mut store = open_store(&options.db)?;
            store
                .revoke_content(&options.source_id, revoke_kind(*kind))
                .map_err(|error| error.to_string())?;
            write_output(
                output,
                format!(
                    "{} {} preview approval is revoked.\n",
                    revoke_label(*kind),
                    operation_description(*kind)
                )
                .as_bytes(),
            )
        }
        Action::Revoke { kind: None } => {
            let mut store = open_store(&options.db)?;
            store
                .revoke_source_content(&options.source_id)
                .map_err(|error| error.to_string())?;
            write_output(output, b"Content preview approval is revoked.\n")
        }
        _ => Err("Unsupported content action".into()),
    }
}

/// Grant-free local prompt reads shared by Linux and macOS. Privileged
/// operation-detail, binding, and grant routes stay separate.
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod portable {
    use super::*;

    pub(super) fn execute(options: &ContentOptions, output: &mut dyn Write) -> Result<(), String> {
        match &options.action {
            Action::List { config, session_id } => {
                let store = open_store(&options.db)?;
                let references = list_user_prompts(
                    &options.db,
                    config,
                    &options.source_id,
                    session_id,
                    None,
                    Some(&store),
                )?;
                let mut line = serde_json::to_vec(&references)
                    .map_err(|_| "cannot encode prompt references")?;
                line.push(b'\n');
                write_output(output, &line)
            }
            Action::Preview {
                config,
                session_id,
                event_id,
                revision,
            } => {
                let store = open_store(&options.db)?;
                reveal_prompt_selection(
                    &store,
                    config,
                    &options.source_id,
                    agenturm_content::PromptSelection {
                        session_id: session_id.as_deref(),
                        worker_id: None,
                        event_id,
                        revision: *revision,
                        snapshot_id: None,
                        history_identity: None,
                    },
                    output,
                    None,
                )
            }
            _ => Err(
                "Privileged content preview operations require an explicit operation route".into(),
            ),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod operations {
    use super::*;
    use agenturm_store::CodexOperationSelection;
    pub(super) fn execute(options: &ContentOptions, output: &mut dyn Write) -> Result<(), String> {
        match &options.action {
            Action::Binding { config, kind } => {
                let registry = config.content_provider_registry();
                let source =
                    bind_selected_source(&registry, config, &options.source_id, kind.as_ref())?;
                verify_kind_harness(kind.as_ref(), &source)?;
                #[cfg(target_os = "linux")]
                let binding = agenturm_storage_service::GrantBinding::from(source.scope());
                #[cfg(target_os = "macos")]
                let binding = {
                    #[derive(serde::Serialize)]
                    struct GrantBinding {
                        source_id: ExtensionId,
                        kind: agenturm_store::ContentKind,
                        source_fingerprint: [u8; 32],
                    }
                    GrantBinding {
                        source_id: source.scope().source_id().clone(),
                        kind: source.scope().kind(),
                        source_fingerprint: source.scope().source_fingerprint(),
                    }
                };
                let mut bytes = serde_json::to_vec(&binding).map_err(|error| error.to_string())?;
                bytes.push(b'\n');
                write_output(output, &bytes)
            }
            Action::Grant { config, kind } => {
                let mut store = open_store(&options.db)?;
                let registry = config.content_provider_registry();
                let source =
                    bind_selected_source(&registry, config, &options.source_id, kind.as_ref())?;
                verify_kind_harness(kind.as_ref(), &source)?;
                store
                    .grant_content(source.scope())
                    .map_err(|error| error.to_string())?;
                let description = kind.map_or("user-text", |kind| operation_description(kind));
                write_output(
                    output,
                    format!(
                        "Approved {} {description} preview for this source.\n",
                        source.label(),
                    )
                    .as_bytes(),
                )
            }
            Action::Revoke { .. } => super::execute_revoke(options, output),
            Action::List { .. } | Action::Preview { .. } => {
                super::portable::execute(options, output)
            }
            Action::PreviewOperation {
                config,
                kind,
                session_id,
                turn_id,
                operation_id,
                event_id,
                revision,
            } => {
                let registry = config.content_provider_registry();
                agenturm_content::reveal_operation_fenced_with_registry(
                    &registry,
                    &open_store(&options.db)?,
                    &source_resolver(config),
                    &options.source_id,
                    operation_detail_kind(*kind)
                        .ok_or("Assistant replies require an explicit scoped conversation read")?,
                    &CodexOperationSelection {
                        session_id,
                        worker_id: None,
                        turn_id: turn_id.as_deref(),
                        operation_id,
                        event_id,
                        revision: *revision,
                    },
                    output,
                    false,
                )
            }
        }
    }

    fn shared_kind(kind: OperationDetailKind) -> agenturm_content::OperationDetailKind {
        match kind {
            OperationDetailKind::Mcp => agenturm_content::OperationDetailKind::Mcp,
            OperationDetailKind::Edit => agenturm_content::OperationDetailKind::Edit,
            OperationDetailKind::Command => agenturm_content::OperationDetailKind::Command,
        }
    }
    fn bind_selected_source(
        registry: &agenturm_content::ContentProviderRegistry,
        config: &(impl ContentSourceConfig + ?Sized),
        source_id: &ExtensionId,
        kind: Option<&ContentOperationKind>,
    ) -> Result<agenturm_content::BoundSource, String> {
        if matches!(kind, Some(ContentOperationKind::Assistant)) {
            agenturm_content::bind_assistant_with_registry(
                registry,
                &source_resolver(config),
                source_id,
            )
        } else {
            agenturm_content::bind_with_registry(
                registry,
                &source_resolver(config),
                source_id,
                kind.and_then(|kind| operation_detail_kind(*kind)),
            )
        }
    }

    fn operation_detail_kind(
        kind: ContentOperationKind,
    ) -> Option<agenturm_content::OperationDetailKind> {
        Some(match kind {
            ContentOperationKind::Mcp => agenturm_content::OperationDetailKind::Mcp,
            ContentOperationKind::PiMcp => agenturm_content::OperationDetailKind::PiMcp,
            ContentOperationKind::ClaudeMcp => agenturm_content::OperationDetailKind::Mcp,
            // The edit detail kind is shared across harnesses: the pinned
            // source's plugin decides which provider contract applies.
            ContentOperationKind::Edit
            | ContentOperationKind::PiEdit
            | ContentOperationKind::ClaudeEdit
            | ContentOperationKind::OpenCodeEdit => agenturm_content::OperationDetailKind::Edit,
            ContentOperationKind::Assistant => return None,
            ContentOperationKind::Command => agenturm_content::OperationDetailKind::Command,
        })
    }

    /// The named CLI kind must resolve to the same durable grant kind the
    /// pinned harness actually defines, so one provider's flag can never
    /// silently approve another provider's private detail.
    fn verify_kind_harness(
        kind: Option<&ContentOperationKind>,
        source: &agenturm_content::BoundSource,
    ) -> Result<(), String> {
        let Some(kind) = kind else {
            return Ok(());
        };
        let expected = revoke_kind(*kind);
        if source.scope().kind() != expected {
            return Err(format!(
                "{} preview requires its matching pinned harness source",
                operation_description(*kind)
            ));
        }
        Ok(())
    }

    pub(super) fn reveal_operation_fenced(
        store: &Store,
        config: &(impl ContentSourceConfig + ?Sized),
        source: &ExtensionId,
        kind: OperationDetailKind,
        selection: &CodexOperationSelection<'_>,
        output: &mut dyn Write,
        terminal: bool,
    ) -> Result<(), String> {
        let provider_kind = if kind == OperationDetailKind::Mcp
            && (selection.event_id.starts_with("pi:")
                || source.as_str() == "harness.pi"
                || source.as_str().starts_with("harness.pi."))
        {
            agenturm_content::OperationDetailKind::PiMcp
        } else {
            shared_kind(kind)
        };
        let registry = config.content_provider_registry();
        agenturm_content::reveal_operation_fenced_with_registry(
            &registry,
            store,
            &source_resolver(config),
            source,
            provider_kind,
            selection,
            output,
            terminal,
        )
    }
}
