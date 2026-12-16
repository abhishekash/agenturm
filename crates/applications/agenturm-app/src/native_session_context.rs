//! Native roster context remains separate from durable observation identities.

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod registered;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod shared;

use agenturm_kernel::ExtensionId;
use agenturm_store::{SessionPage, Store};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::discovery::{AuthorizedSource, SourceAuthority};

type SessionKey = (ExtensionId, String);

#[derive(Default)]
pub(super) struct NativeContext {
    pub(super) title: Option<String>,
    /// Optional local first-request label, used only when no explicit title is
    /// recorded and `AGENTURM_INFER_TASK_NAMES=1` is set.
    pub(super) inferred_title: Option<String>,
    pub(super) agent_name: Option<String>,
    pub(super) agent_role: Option<String>,
    pub(super) agent_path: Option<String>,
    pub(super) model_provider: Option<String>,
    pub(super) workspace: Option<String>,
    pub(super) partial_title: bool,
    /// Native source's last-update clock, displayed independently of ingestion.
    pub(super) native_updated_at_unix_ns: Option<u64>,
}

pub(super) fn load(
    store: Option<&Store>,
    history: &Path,
    page: &SessionPage,
    authority: Option<&SourceAuthority>,
) -> BTreeMap<SessionKey, NativeContext> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    return shared::load(store, history, page, authority);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        // Unsupported platform: native enrichment is explicitly absent.
        // Missing context is optional and never hides a roster row.
        let _ = (store, history, page, authority);
        BTreeMap::new()
    }
}

/// An explicit local history can use the operator's collection config.
pub(super) fn configured_sources(history: &Path) -> Option<SourceAuthority> {
    let path = std::env::var_os("AGENTURM_CONTENT_CONFIG").map_or_else(
        || history.with_file_name("sources.json"),
        std::path::PathBuf::from,
    );
    sources_from_config(&path)
}

/// Read the roots and pinned adapters without selecting the daemon's batch of
/// follow members. Readers resolve just the retained source IDs they need.
pub(super) fn sources_from_config(path: &Path) -> Option<SourceAuthority> {
    let config = super::load_collection_config_mode(path, false).ok()?;
    let codex_home = config
        .follow
        .as_ref()
        .and_then(|follow| follow.selection.codex_home())
        .or_else(|| {
            config
                .sources
                .iter()
                .find(|source| source.plugin_id == agenturm_runtime::CODEX_PLUGIN_ID)
                .and_then(|source| {
                    source
                        .source_root
                        .ancestors()
                        .find(|path| path.file_name().is_some_and(|name| name == "sessions"))
                        .and_then(codex_home_from_sessions_root)
                })
        });
    Some(SourceAuthority {
        follow: config
            .follow
            .as_ref()
            .map(|follow| follow.selection.clone()),
        sources: config
            .sources
            .into_iter()
            .filter(|source| source.artifact_sha256.is_some())
            .map(|source| AuthorizedSource {
                source_id: source.source_id,
                plugin_id: source.plugin_id,
                source_root: source.source_root,
            })
            .collect(),
        codex_home,
        provider_display_names: config.provider_display_names,
        roster_formats: config.roster_formats,
    })
}

fn codex_home_from_sessions_root(root: &Path) -> Option<PathBuf> {
    (root.file_name()? == "sessions")
        .then(|| root.parent().map(Path::to_owned))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_codex_sources_find_only_a_sessions_ancestor() {
        let home = Path::new("/configured/codex");
        let source = home.join("sessions/2026/11/rollout.jsonl");
        let inferred = source
            .ancestors()
            .find(|path| path.file_name().is_some_and(|name| name == "sessions"))
            .and_then(codex_home_from_sessions_root);
        assert_eq!(inferred, Some(home.to_owned()));
        assert!(codex_home_from_sessions_root(Path::new("/configured/transcripts")).is_none());
        assert!(
            codex_home_from_sessions_root(Path::new("/configured/other/rollout.jsonl")).is_none()
        );
    }
}
