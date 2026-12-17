//! Native roster context remains separate from durable observation identities.

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod codex;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[allow(dead_code, clippy::duplicate_mod)]
#[path = "../tests/support/macos_fixtures.rs"]
mod p003_fixtures;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod registered;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod shared;

use agenturm_kernel::ExtensionId;
use agenturm_store::{SessionPage, SessionSummary, Store};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::discovery::{AuthorizedSource, SourceAuthority};

/// Exact source, session and optional worker identity for one native context.
///
/// Worker identity is part of the key: a worker row never borrows a
/// session-level label, and a session-level row never consumes a worker label.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct SessionKey {
    pub(super) source: ExtensionId,
    pub(super) session_id: String,
    pub(super) worker_id: Option<String>,
}

impl SessionKey {
    pub(super) fn new(
        source: ExtensionId,
        session_id: impl Into<String>,
        worker_id: Option<String>,
    ) -> Self {
        Self {
            source,
            session_id: session_id.into(),
            worker_id,
        }
    }

    pub(super) fn for_page_session(session: &SessionSummary) -> Self {
        Self::new(
            session.harness_id.clone(),
            session.session_id.clone(),
            page_worker_id(session),
        )
    }
}

/// The exact worker identity shown for a page row. Shared by context keys and
/// catalog enrichment so both sides resolve the same owner.
pub(super) fn page_worker_id(session: &SessionSummary) -> Option<String> {
    session
        .lifecycle
        .as_ref()
        .and_then(|life| life.worker_id.clone())
        .or_else(|| {
            session
                .parent_session_id
                .as_ref()
                .and_then(|_| session.worker_lifecycles.first())
                .and_then(|life| life.worker_id.clone())
        })
}

#[derive(Debug, Default)]
pub(super) struct NativeContext {
    pub(super) title: Option<String>,
    /// Separately marked opt-in fallback from the provider. Never folded into
    /// `title`; the host resolves explicit title precedence first.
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

/// Projects one already-validated collection config into the native roster
/// authority without re-reading files or re-validating pinned adapters.
pub(super) fn authority_from_config(config: &super::ValidatedCollectionConfig) -> SourceAuthority {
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
    SourceAuthority {
        follow: config
            .follow
            .as_ref()
            .map(|follow| follow.selection.clone()),
        sources: config
            .sources
            .iter()
            .filter(|source| source.artifact_sha256.is_some())
            .map(|source| AuthorizedSource {
                source_id: source.source_id.clone(),
                plugin_id: source.plugin_id.clone(),
                source_root: source.source_root.clone(),
            })
            .collect(),
        codex_home,
        provider_display_names: config.provider_display_names.clone(),
        roster_formats: config.roster_formats.clone(),
    }
}

/// Read the roots and pinned adapters without selecting the daemon's batch of
/// follow members. Readers resolve just the retained source IDs they need.
pub(super) fn sources_from_config(path: &Path) -> Option<SourceAuthority> {
    let config = super::load_collection_config_mode(path, false).ok()?;
    Some(authority_from_config(&config))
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
