//! Host verification for local prompts and approved private previews.

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;

use agenturm_kernel::{ExtensionId, ReadSnapshot};
use agenturm_store::Store;
use agenturm_ui::{OperationDetailKind, ReviewEditSelection};
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const USAGE: &str = "Usage: agenturm content binding|grant|revoke --kind pi.mcp_payload|codex.mcp_payload|claude.mcp_payload|...\n       agenturm content preview --kind pi.mcp_payload|codex.mcp_payload|claude.mcp_payload --db <path> --config <path> --source-id <id> --session-id <id> --turn-id <id> --operation-id <id> --event-id <id> --revision <revision>";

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
        "revoke" => Action::Revoke { kind },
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

/// Exact identity for one temporary preview result. Every component that can
/// change authorization or retained content is part of the key.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(dead_code)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PreviewIdentity {
    pub(crate) source: ExtensionId,
    pub(crate) session: Option<String>,
    pub(crate) worker: Option<String>,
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
                let source = agenturm_content::bind_with_registry(
                    &registry,
                    &source_resolver(config),
                    &options.source_id,
                    kind.map(content_kind),
                )?;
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
                let source = agenturm_content::bind_with_registry(
                    &registry,
                    &source_resolver(config),
                    &options.source_id,
                    kind.map(content_kind),
                )?;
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
                    content_kind(*kind),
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
    fn content_kind(kind: ContentOperationKind) -> agenturm_content::OperationDetailKind {
        match kind {
            ContentOperationKind::Mcp => agenturm_content::OperationDetailKind::Mcp,
            ContentOperationKind::PiMcp => agenturm_content::OperationDetailKind::PiMcp,
            ContentOperationKind::ClaudeMcp => agenturm_content::OperationDetailKind::Mcp,
            // The edit detail kind is shared across harnesses: the pinned
            // source's plugin decides which provider contract applies.
            ContentOperationKind::Edit
            | ContentOperationKind::PiEdit
            | ContentOperationKind::ClaudeEdit
            | ContentOperationKind::OpenCodeEdit => agenturm_content::OperationDetailKind::Edit,
            ContentOperationKind::Command => agenturm_content::OperationDetailKind::Command,
        }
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
