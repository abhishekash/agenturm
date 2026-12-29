//! Resolve local session files into the same explicit config used by collect.

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

pub(crate) const MAX_SESSIONS_PER_HARNESS: usize =
    agenturm_protocol::observation::BACKFILL_SESSION_LIMIT;
pub(crate) const DEFAULT_SESSIONS_PER_HARNESS: usize =
    agenturm_protocol::observation::BACKFILL_SESSION_LIMIT;
pub(crate) const BACKFILL_WINDOW: Duration = agenturm_protocol::observation::BACKFILL_MAX_AGE;
pub(crate) const PI_PLUGIN_ID: &str = "example.rust-pi-harness";
pub(crate) const CLAUDE_PLUGIN_ID: &str = "example.rust-claude-harness";
pub(crate) const KIRO_PLUGIN_ID: &str = "example.rust-kiro-harness";
pub(crate) const OPENCODE_PLUGIN_ID: &str = "example.rust-opencode-harness";
const MAX_DISCOVERY_ENTRIES: usize = 100_000;
const MAX_DISCOVERY_DEPTH: usize = 8;
const MAX_TRACKED_TRANSCRIPTS: usize = 4_096;
const MAX_RETAINED_AUTHORITY_SOURCES: usize = 256;
const MAX_TRACKED_PATH_BYTES: usize = 2 * 1024 * 1024;
const MAX_SCAN_TIME: Duration = Duration::from_millis(500);
const MAX_CODEX_HEADER_BYTES: u64 = 64 * 1024;

mod open_transcripts;

#[derive(Clone, Debug)]
pub(crate) struct AuthorizedSource {
    pub(crate) source_id: String,
    pub(crate) plugin_id: String,
    pub(crate) source_root: PathBuf,
}

#[derive(Clone, Debug)]
pub(crate) struct SourceAuthority {
    pub(crate) follow: Option<FollowDiscovery>,
    pub(crate) sources: Vec<AuthorizedSource>,
    pub(crate) codex_home: Option<PathBuf>,
    pub(crate) provider_display_names: BTreeMap<String, Box<str>>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) roster_formats: BTreeMap<String, Box<str>>,
}

impl SourceAuthority {
    /// Only an exact, unique configured member can authorize native handoff.
    pub(super) fn handoff_plugin(&self, source_id: &str) -> Option<String> {
        let mut explicit = self
            .sources
            .iter()
            .filter(|source| source.source_id == source_id);
        if let Some(source) = explicit.next() {
            return explicit.next().is_none().then(|| source.plugin_id.clone());
        }
        let wanted = BTreeSet::from([source_id.to_owned()]);
        let mut recovered = self.follow.as_ref()?.retained_sources(&wanted, true).ok()?;
        match recovered.as_mut_slice() {
            [source] if source.source_id == source_id => {
                Some(std::mem::take(&mut source.plugin_id))
            }
            _ => None,
        }
    }

    /// Configured display label for one exact source ID, when this config
    /// binds it to a plugin with a validated display name.
    pub(crate) fn provider_display_name(&self, source_id: &str) -> Option<&str> {
        if self.provider_display_names.is_empty() {
            return None;
        }
        if let Some(source) = self
            .sources
            .iter()
            .find(|source| source.source_id == source_id)
        {
            return self
                .provider_display_names
                .get(&source.plugin_id)
                .map(Box::as_ref);
        }
        let wanted = BTreeSet::from([source_id.to_owned()]);
        let source = self
            .follow
            .as_ref()?
            .authorize_retained_sources(&wanted)
            .ok()?
            .into_iter()
            .next()?;
        self.provider_display_names
            .get(&source.plugin_id)
            .map(Box::as_ref)
    }

    /// Presentation only: join the catalog to exact configured source IDs, never
    /// to a session ID, an event-supplied name, or a source namespace alone.
    pub(super) fn label_sessions(&self, sessions: &mut [agenturm_ui::RecordedSession]) {
        if self.provider_display_names.is_empty() {
            return;
        }
        let explicit = self
            .sources
            .iter()
            .map(|source| (source.source_id.as_str(), source.plugin_id.as_str()))
            .collect::<BTreeMap<_, _>>();
        let recovered = self.follow.as_ref().map_or_else(Vec::new, |follow| {
            let wanted = sessions
                .iter()
                .filter(|row| !explicit.contains_key(row.harness_id.as_str()))
                .map(|row| row.harness_id.clone())
                .collect();
            follow
                .authorize_retained_sources(&wanted)
                .unwrap_or_default()
        });
        let recovered = recovered
            .iter()
            .map(|source| (source.source_id.as_str(), source.plugin_id.as_str()))
            .collect::<BTreeMap<_, _>>();
        for row in sessions {
            row.provider_display_name = explicit
                .get(row.harness_id.as_str())
                .or_else(|| recovered.get(row.harness_id.as_str()))
                .and_then(|plugin| self.provider_display_names.get(*plugin))
                .cloned();
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct DiscoveryCoverage {
    pub(crate) selected: usize,
    pub(crate) eligible: usize,
    pub(crate) open_selected: usize,
    pub(crate) open_found: usize,
    pub(crate) excluded_reviews: usize,
    pub(crate) outside_window: usize,
    pub(crate) outside_cap: usize,
    pub(crate) selected_reviews: usize,
    pub(crate) scan_partial: bool,
    pub(crate) handles_partial: bool,
}

impl DiscoveryCoverage {
    pub(crate) fn notice(self) -> String {
        let omitted = self.eligible.saturating_sub(self.selected);
        let state = if self.scan_partial || self.handles_partial {
            "Discovery partial"
        } else {
            "Discovery"
        };
        let mut text = format!("{state}: {}/{} selected", self.selected, self.eligible);
        if omitted > 0 {
            text.push_str(&format!(" · {omitted} omitted"));
        }
        if self.outside_window > 0 || self.outside_cap > 0 {
            text.push_str(&format!(
                " · {} outside 48 hours · {} outside session cap",
                self.outside_window, self.outside_cap
            ));
        }
        if self.open_found > 0 {
            text.push_str(&format!(
                " · {}/{} open handles",
                self.open_selected, self.open_found
            ));
        }
        if self.excluded_reviews > 0 {
            text.push_str(&format!(
                " · {}/{} internal reviews captured separately",
                self.selected_reviews, self.excluded_reviews
            ));
        }
        if self.scan_partial {
            text.push_str(" · file scan partial");
        }
        if self.handles_partial {
            text.push_str(" · process scan partial");
        }
        text
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FollowSchedule {
    epoch: u64,
    selected: BTreeMap<PathBuf, u64>,
    transcripts: BTreeMap<PathBuf, TranscriptStamp>,
    pending_changes: BTreeMap<PathBuf, u64>,
    reviews: BTreeMap<PathBuf, HeaderStamp>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct HeaderStamp {
    modified: SystemTime,
    len: u64,
    file: Option<open_transcripts::FileIdentity>,
    review: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TranscriptStamp {
    modified: SystemTime,
    len: u64,
    file: Option<open_transcripts::FileIdentity>,
}

#[derive(Debug)]
struct Candidate {
    path: PathBuf,
    modified: SystemTime,
    open: bool,
    stamp: Option<TranscriptStamp>,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct FollowDiscovery {
    /// Registry-backed declarations. New bundled sources use this list; the
    /// named fields below remain solely to read configs written by v2 builds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) targets: Vec<FollowTarget>,
    #[serde(default, skip_serializing_if = "path_buf_is_empty")]
    pub(crate) codex_root: PathBuf,
    #[serde(default, skip_serializing_if = "path_buf_is_empty")]
    pub(crate) pi_root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claude_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kiro_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opencode_db: Option<PathBuf>,
    pub(crate) sessions_per_harness: usize,
}

fn path_buf_is_empty(path: &Path) -> bool {
    path.as_os_str().is_empty()
}

/// Data-only discovery contribution shipped in the adapter catalog. Parsing
/// stays in the child adapter; the app only needs to know how to find bounded
/// candidate files and assign their stable host-owned source identities.
#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct FollowTarget {
    pub(crate) namespace: String,
    pub(crate) plugin_id: String,
    pub(crate) root: PathBuf,
    pub(crate) shape: SourceShape,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SourceShape {
    JsonlTree,
    CodexJsonlTree,
    KiroJsonlTree,
    SqliteFile,
}

impl DiscoveryRegistration {
    pub(crate) fn validate(&self) -> Result<(), String> {
        let slug = |value: &str| {
            !value.is_empty()
                && value.len() <= 32
                && value.as_bytes()[0].is_ascii_lowercase()
                && value.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte)
                })
        };
        if !slug(&self.namespace)
            || !safe_relative_path(&self.default_root)
            || self
                .macos_default_root
                .as_ref()
                .is_some_and(|path| !safe_relative_path(path))
            || !safe_optional_relative_path(&self.env_suffix)
            || !safe_optional_relative_path(&self.fallback_suffix)
            || self
                .root_env
                .as_deref()
                .is_some_and(|name| !valid_env_name(name))
            || self
                .fallback_base_env
                .as_deref()
                .is_some_and(|name| !valid_env_name(name))
        {
            return Err("invalid adapter discovery registration".into());
        }
        Ok(())
    }
}

fn safe_relative_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && !path.is_absolute()
        && path
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
        && path.to_string_lossy().len() <= 1_024
}

fn safe_optional_relative_path(path: &Path) -> bool {
    path.as_os_str().is_empty() || safe_relative_path(path)
}

fn join_optional_suffix(base: PathBuf, suffix: &Path) -> PathBuf {
    if suffix.as_os_str().is_empty() {
        base
    } else {
        base.join(suffix)
    }
}

fn valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DiscoveryPlatform {
    Linux,
    MacOs,
}

impl DiscoveryPlatform {
    fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }
}

/// Resolve the catalog default root for one registration. Explicit follow
/// configuration roots bypass this path; here a nonempty `root_env` wins over
/// `fallback_base_env`, then the platform default under an absolute `HOME`.
fn discovery_root_with(
    registration: &DiscoveryRegistration,
    platform: DiscoveryPlatform,
    get_env: &impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf, String> {
    registration.validate()?;
    let root = if let Some(value) = registration
        .root_env
        .as_deref()
        .and_then(get_env)
        .filter(|value| !value.is_empty())
    {
        let root = PathBuf::from(value);
        if !root.is_absolute() {
            return Err(format!(
                "discovery root environment variable for {} must be absolute",
                registration.namespace
            ));
        }
        join_optional_suffix(root, &registration.env_suffix)
    } else if let Some(value) = registration
        .fallback_base_env
        .as_deref()
        .and_then(get_env)
        .filter(|value| !value.is_empty())
    {
        let root = PathBuf::from(value);
        if !root.is_absolute() {
            return Err(format!(
                "discovery root environment variable for {} must be absolute",
                registration.namespace
            ));
        }
        join_optional_suffix(root, &registration.fallback_suffix)
    } else {
        let home = get_env("HOME").ok_or("set HOME for default harness discovery")?;
        let home = PathBuf::from(home);
        if !home.is_absolute() {
            return Err("HOME must be an absolute path for harness discovery".into());
        }
        let default_root = match platform {
            DiscoveryPlatform::MacOs => registration
                .macos_default_root
                .as_deref()
                .unwrap_or(&registration.default_root),
            DiscoveryPlatform::Linux => &registration.default_root,
        };
        home.join(default_root)
    };
    if root.to_string_lossy().len() > 4_096 {
        return Err("resolved discovery root exceeds the path limit".into());
    }
    Ok(root)
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct DiscoveryRegistration {
    pub(crate) namespace: String,
    pub(crate) root_env: Option<String>,
    /// Relative to HOME when `root_env` is unset.
    pub(crate) default_root: PathBuf,
    pub(crate) macos_default_root: Option<PathBuf>,
    /// Appended to `root_env` when that variable names a base directory.
    #[serde(default)]
    pub(crate) env_suffix: PathBuf,
    pub(crate) fallback_base_env: Option<String>,
    #[serde(default)]
    pub(crate) fallback_suffix: PathBuf,
    pub(crate) shape: SourceShape,
}

impl FollowDiscovery {
    pub(crate) fn roots(&self) -> impl Iterator<Item = &Path> {
        self.targets().into_iter().map(|(_, _, path, _)| path)
    }

    pub(crate) fn resolve_paths(&mut self, resolve: impl Fn(PathBuf) -> PathBuf) {
        for target in &mut self.targets {
            target.root = resolve(std::mem::take(&mut target.root));
        }
        if self.targets.is_empty() {
            for path in [
                Some(&mut self.codex_root),
                Some(&mut self.pi_root),
                self.claude_root.as_mut(),
                self.kiro_root.as_mut(),
                self.opencode_db.as_mut(),
            ]
            .into_iter()
            .flatten()
            {
                *path = resolve(std::mem::take(path));
            }
        }
    }

    pub(crate) fn plugins(&self) -> impl Iterator<Item = String> + '_ {
        self.targets()
            .into_iter()
            .map(|(_, plugin, _, _)| plugin.to_owned())
    }

    pub(crate) fn validate_catalog_targets(
        &self,
        catalog: &BTreeMap<String, super::ValidatedAdapter>,
    ) -> Result<(), String> {
        if self.targets.is_empty() {
            return Ok(());
        }
        let mut namespaces = BTreeSet::new();
        for target in &self.targets {
            let adapter = catalog.get(&target.plugin_id).ok_or_else(|| {
                format!(
                    "follow discovery requires plugin {} in the catalog",
                    target.plugin_id
                )
            })?;
            let registration = adapter.discovery.as_ref().ok_or_else(|| {
                format!(
                    "plugin {} does not declare discovery support",
                    target.plugin_id
                )
            })?;
            if target.namespace != registration.namespace || target.shape != registration.shape {
                return Err(format!(
                    "follow discovery declaration differs from catalog for {}",
                    target.plugin_id
                ));
            }
            if !namespaces.insert(target.namespace.as_str()) {
                return Err("follow discovery contains a duplicate namespace".into());
            }
        }
        Ok(())
    }

    fn targets(&self) -> Vec<(&str, &str, &Path, SourceShape)> {
        if !self.targets.is_empty() {
            return self
                .targets
                .iter()
                .map(|target| {
                    (
                        target.namespace.as_str(),
                        target.plugin_id.as_str(),
                        target.root.as_path(),
                        target.shape,
                    )
                })
                .collect();
        }
        [
            (
                "codex",
                agenturm_runtime::CODEX_PLUGIN_ID,
                Some(self.codex_root.as_path()),
                SourceShape::CodexJsonlTree,
            ),
            (
                "pi",
                PI_PLUGIN_ID,
                Some(self.pi_root.as_path()),
                SourceShape::JsonlTree,
            ),
            (
                "claude",
                CLAUDE_PLUGIN_ID,
                self.claude_root.as_deref(),
                SourceShape::JsonlTree,
            ),
            (
                "kiro",
                KIRO_PLUGIN_ID,
                self.kiro_root.as_deref(),
                SourceShape::KiroJsonlTree,
            ),
            (
                "opencode",
                OPENCODE_PLUGIN_ID,
                self.opencode_db.as_deref(),
                SourceShape::SqliteFile,
            ),
        ]
        .into_iter()
        .filter_map(|(name, plugin, path, shape)| Some((name, plugin, path?, shape)))
        .collect()
    }

    pub(crate) fn from_catalog(
        plugins: &BTreeMap<String, super::ValidatedAdapter>,
        sessions_per_harness: usize,
    ) -> Result<Self, String> {
        Self::from_catalog_with(
            plugins,
            sessions_per_harness,
            DiscoveryPlatform::current(),
            &|name| env::var_os(name),
        )
    }

    fn from_catalog_with(
        plugins: &BTreeMap<String, super::ValidatedAdapter>,
        sessions_per_harness: usize,
        platform: DiscoveryPlatform,
        get_env: &impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self, String> {
        let mut targets = Vec::new();
        for (plugin_id, adapter) in plugins {
            let Some(registration) = &adapter.discovery else {
                continue;
            };
            let root = discovery_root_with(registration, platform, get_env)?;
            targets.push(FollowTarget {
                namespace: registration.namespace.clone(),
                plugin_id: plugin_id.clone(),
                root,
                shape: registration.shape,
            });
        }
        targets.sort_by(|left, right| left.namespace.cmp(&right.namespace));
        if targets
            .windows(2)
            .any(|pair| pair[0].namespace == pair[1].namespace)
        {
            return Err("plugin catalog contains duplicate discovery namespaces".into());
        }
        Ok(Self {
            targets,
            codex_root: PathBuf::new(),
            pi_root: PathBuf::new(),
            claude_root: None,
            kiro_root: None,
            opencode_db: None,
            sessions_per_harness,
        })
    }

    pub(crate) fn claude_root(&self) -> Option<&Path> {
        self.targets()
            .into_iter()
            .find(|(namespace, _, _, _)| *namespace == "claude")
            .map(|(_, _, root, _)| root)
            .or(self.claude_root.as_deref())
    }

    pub(crate) fn codex_home(&self) -> Option<PathBuf> {
        let root = self
            .targets()
            .into_iter()
            .find(|(namespace, _, _, _)| *namespace == "codex")
            .map(|(_, _, root, _)| root)
            .unwrap_or(self.codex_root.as_path());
        (root.file_name()? == "sessions")
            .then(|| root.parent().map(Path::to_owned))
            .flatten()
    }

    pub(crate) fn allows_native_transcript(
        &self,
        plugin: &str,
        path: &Path,
    ) -> Result<bool, String> {
        let Ok(path) = path.canonicalize() else {
            // Let the adapter report an unavailable source using its own contract.
            return Ok(true);
        };
        let Some((namespace, _, root, shape)) =
            self.targets().into_iter().find(|(_, id, root, shape)| {
                *id == plugin
                    && *shape != SourceShape::SqliteFile
                    && root.canonicalize().is_ok_and(|root| path.starts_with(root))
            })
        else {
            return Ok(true);
        };
        let mut coverage = DiscoveryCoverage::default();
        let candidates = TranscriptScan {
            harness: namespace,
            shape,
            open: &Default::default(),
            reviews: &Default::default(),
            next_reviews: &mut BTreeMap::new(),
            coverage: &mut coverage,
        }
        .files(root)?;
        Ok(
            recent_transcripts(candidates, DEFAULT_SESSIONS_PER_HARNESS, &mut coverage)
                .iter()
                .any(|candidate| candidate.path == path),
        )
    }

    pub(crate) fn sources(&self) -> Result<Vec<super::CollectionSourceInput>, String> {
        self.select(
            &mut FollowSchedule::default(),
            &Default::default(),
            super::MAX_CONFIGURED_SOURCES,
        )
        .map(|(sources, _)| sources)
    }

    pub(crate) fn follow_sources(
        &self,
        schedule: &mut FollowSchedule,
        capacity: usize,
    ) -> Result<(Vec<super::CollectionSourceInput>, DiscoveryCoverage), String> {
        self.select(schedule, &open_transcripts::current(), capacity)
    }

    /// Recover configured native members for retained source IDs independently
    /// of polling slots. Callers still verify each member's durable receipt.
    pub(crate) fn authorize_retained_sources(
        &self,
        wanted: &BTreeSet<String>,
    ) -> Result<Vec<AuthorizedSource>, String> {
        self.retained_sources(wanted, false)
    }

    fn retained_sources(
        &self,
        wanted: &BTreeSet<String>,
        require_complete: bool,
    ) -> Result<Vec<AuthorizedSource>, String> {
        if wanted.len() > MAX_RETAINED_AUTHORITY_SOURCES {
            return Err("retained discovery exceeds the 256 source limit".into());
        }
        let open = open_transcripts::OpenTranscripts::default();
        let reviews = BTreeMap::new();
        let mut next_reviews = BTreeMap::new();
        let mut coverage = DiscoveryCoverage::default();
        let mut sources = Vec::new();
        for (kind, plugin, root, shape) in self.targets() {
            if !wanted.iter().any(|id| {
                id.strip_prefix("harness.")
                    .and_then(|rest| rest.split_once('.'))
                    .is_some_and(|(provider, _)| provider == kind)
            }) {
                continue;
            }
            if shape == SourceShape::SqliteFile {
                let paths = match regular_database(root) {
                    Ok(paths) => paths,
                    Err(_) => {
                        coverage.scan_partial = true;
                        continue;
                    }
                };
                for path in paths {
                    let entry = source_entry(kind, plugin, &path)?;
                    if wanted.contains(&entry.source_id) {
                        sources.push(AuthorizedSource {
                            source_id: entry.source_id,
                            plugin_id: entry.plugin_id,
                            source_root: entry.source_root,
                        });
                    }
                }
                continue;
            }
            let mut scan = TranscriptScan {
                harness: kind,
                shape,
                open: &open,
                reviews: &reviews,
                next_reviews: &mut next_reviews,
                coverage: &mut coverage,
            };
            let candidates = match scan.files(root) {
                Ok(candidates) => candidates,
                Err(_) => {
                    coverage.scan_partial = true;
                    continue;
                }
            };
            for candidate in candidates {
                if next_reviews
                    .get(&candidate.path)
                    .is_some_and(|stamp| stamp.review)
                {
                    continue;
                }
                let entry = source_entry(kind, plugin, &candidate.path)?;
                if wanted.contains(&entry.source_id) {
                    sources.push(AuthorizedSource {
                        source_id: entry.source_id,
                        plugin_id: entry.plugin_id,
                        source_root: entry.source_root,
                    });
                }
            }
        }
        if require_complete && coverage.scan_partial {
            return Err("Configured source discovery was incomplete".into());
        }
        Ok(sources)
    }

    fn select(
        &self,
        schedule: &mut FollowSchedule,
        open: &open_transcripts::OpenTranscripts,
        capacity: usize,
    ) -> Result<(Vec<super::CollectionSourceInput>, DiscoveryCoverage), String> {
        let mut openings = Vec::new();
        let mut changed = Vec::new();
        let mut catch_up = Vec::new();
        let mut coverage = DiscoveryCoverage {
            handles_partial: open.partial,
            ..DiscoveryCoverage::default()
        };
        let mut next_reviews = BTreeMap::new();
        let mut available = BTreeSet::new();
        let mut transcripts = BTreeMap::new();
        let mut pending_changes = schedule.pending_changes.clone();
        for (kind, plugin, root, shape) in self.targets() {
            let mut candidates = match shape {
                SourceShape::SqliteFile => match regular_database(root) {
                    Ok(paths) => {
                        coverage.eligible += paths.len();
                        paths
                            .into_iter()
                            .map(|path| Candidate {
                                path,
                                modified: SystemTime::UNIX_EPOCH,
                                open: false,
                                stamp: None,
                            })
                            .collect()
                    }
                    Err(_) => {
                        coverage.scan_partial = true;
                        continue;
                    }
                },
                SourceShape::JsonlTree
                | SourceShape::CodexJsonlTree
                | SourceShape::KiroJsonlTree => {
                    let mut scan = TranscriptScan {
                        harness: kind,
                        shape,
                        open,
                        reviews: &schedule.reviews,
                        next_reviews: &mut next_reviews,
                        coverage: &mut coverage,
                    };
                    match scan.files(root) {
                        Ok(candidates) => candidates,
                        Err(_) => {
                            coverage.scan_partial = true;
                            continue;
                        }
                    }
                }
            };
            if shape != SourceShape::SqliteFile {
                candidates =
                    recent_transcripts(candidates, self.sessions_per_harness, &mut coverage);
            }

            for candidate in &mut candidates {
                if let Some(stamp) = candidate.stamp.take() {
                    if schedule
                        .transcripts
                        .get(&candidate.path)
                        .is_some_and(|previous| previous != &stamp)
                    {
                        pending_changes
                            .entry(candidate.path.clone())
                            .or_insert(schedule.epoch);
                    }
                    transcripts.insert(candidate.path.clone(), stamp);
                }
            }
            candidates.sort_unstable_by(|left, right| {
                let key = |item: &Candidate| {
                    (
                        schedule.selected.get(&item.path).copied().unwrap_or(0),
                        Reverse(item.modified),
                    )
                };
                key(left).cmp(&key(right)).then(left.path.cmp(&right.path))
            });
            available.extend(candidates.iter().map(|candidate| candidate.path.clone()));
            candidates.retain(|candidate| {
                !next_reviews
                    .get(&candidate.path)
                    .is_some_and(|stamp| stamp.review)
            });
            let (opened, historical): (Vec<_>, Vec<_>) =
                candidates.into_iter().partition(|candidate| candidate.open);
            let (mut updated, historical): (Vec<_>, Vec<_>) = historical
                .into_iter()
                .partition(|candidate| pending_changes.contains_key(&candidate.path));
            updated.sort_by_key(|candidate| pending_changes[&candidate.path]);
            coverage.open_found += opened.len();
            openings.push((kind, plugin, opened.into_iter()));
            changed.push((kind, plugin, updated.into_iter()));
            catch_up.push((
                kind,
                plugin,
                historical.into_iter().take(self.sessions_per_harness),
            ));
        }
        let mut sources = Vec::with_capacity(capacity);
        if !openings.is_empty() {
            let first = (schedule.epoch % openings.len() as u64) as usize;
            openings.rotate_left(first);
            changed.rotate_left(first);
            catch_up.rotate_left(first);
        }
        allocate(&mut openings, capacity, &mut sources)?;
        coverage.open_selected = sources.len();
        allocate(&mut changed, capacity, &mut sources)?;
        allocate(&mut catch_up, capacity, &mut sources)?;
        coverage.selected = sources.len();
        // Reserved built-in review slots never displace an ordinary harness.
        let mut review_paths = next_reviews
            .iter()
            .filter(|(_, stamp)| stamp.review)
            .collect::<Vec<_>>();
        review_paths.sort_by_key(|(path, stamp)| {
            (
                schedule.selected.get(*path).copied().unwrap_or(0),
                Reverse(stamp.modified),
                (*path).clone(),
            )
        });
        for (path, _) in review_paths.into_iter().take(2) {
            if !available.contains(path) {
                continue;
            }
            let Some((namespace, plugin, _, _)) =
                self.targets().into_iter().find(|(_, _, root, shape)| {
                    *shape == SourceShape::CodexJsonlTree && path.starts_with(root)
                })
            else {
                continue;
            };
            let mut source = source_entry(namespace, plugin, path)?;
            source.source_id = format!(
                "review.{namespace}.{:x}",
                Sha256::digest(config_path(path)?.as_bytes())
            );
            available.insert(path.clone());
            sources.push(source);
            coverage.selected_reviews += 1;
        }
        schedule.epoch = schedule.epoch.saturating_add(1);
        schedule.selected.retain(|path, _| available.contains(path));
        for source in &sources {
            schedule
                .selected
                .insert(source.source_root.clone(), schedule.epoch);
        }
        pending_changes.retain(|path, _| transcripts.contains_key(path));
        for source in &sources {
            pending_changes.remove(&source.source_root);
        }
        schedule.transcripts = transcripts;
        schedule.pending_changes = pending_changes;
        schedule.reviews = next_reviews;
        Ok((sources, coverage))
    }
}

fn recent_transcripts(
    mut candidates: Vec<Candidate>,
    requested: usize,
    coverage: &mut DiscoveryCoverage,
) -> Vec<Candidate> {
    let cutoff = SystemTime::now() - BACKFILL_WINDOW;
    let before = candidates.len();
    candidates.retain(|candidate| candidate.modified >= cutoff);
    coverage.outside_window += before - candidates.len();
    candidates.sort_unstable_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then(left.path.cmp(&right.path))
    });
    let cap = requested.min(DEFAULT_SESSIONS_PER_HARNESS);
    coverage.outside_cap += candidates.len().saturating_sub(cap);
    candidates.truncate(cap);
    candidates
}

fn allocate(
    groups: &mut [(&str, &str, impl Iterator<Item = Candidate>)],
    capacity: usize,
    sources: &mut Vec<super::CollectionSourceInput>,
) -> Result<(), String> {
    while sources.len() < capacity {
        let before = sources.len();
        for (kind, plugin, paths) in &mut *groups {
            if let Some(candidate) = paths.next() {
                sources.push(source_entry(kind, plugin, &candidate.path)?);
                if sources.len() == capacity {
                    break;
                }
            }
        }
        if sources.len() == before {
            break;
        }
    }
    Ok(())
}

pub fn execute_discover(sessions_per_harness: usize) -> Result<String, String> {
    discover(sessions_per_harness, false)
}

pub fn discover(sessions_per_harness: usize, follow: bool) -> Result<String, String> {
    if !(1..=MAX_SESSIONS_PER_HARNESS).contains(&sessions_per_harness) {
        return Err(format!(
            "discovery requires 1 to {MAX_SESSIONS_PER_HARNESS} sessions per harness"
        ));
    }

    let executable = env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|error| format!("resolve Agenturm executable failed: {error}"))?;
    let bin = executable
        .parent()
        .ok_or("Agenturm executable has no directory")?;
    let plugin_host = bin.join("agenturm-plugin-host");
    let catalog = bin
        .parent()
        .ok_or("Agenturm executable has no bundle directory")?
        .join("agenturm-plugins.json");
    if !plugin_host.is_file() || !catalog.is_file() {
        return Err("discovery requires the bundled plugin host and agenturm-plugins.json".into());
    }

    let installed = super::load_adapter_catalog(&catalog)?;
    let selection = FollowDiscovery::from_catalog(&installed, sessions_per_harness)?;
    let mut config = json!({
        "version": 2,
        "plugin_host": config_path(&plugin_host)?,
        "plugin_catalog": config_path(&catalog)?,
    });
    if follow {
        for root in selection.roots() {
            config_path(root)?;
        }
        config["follow"] = json!(selection);
    } else {
        let sources = selection.sources()?;
        if sources.is_empty() {
            return Err("no supported local harness sessions found".into());
        }
        config["sources"] = json!(sources);
    }
    serde_json::to_string_pretty(&config)
        .map_err(|error| format!("write collection config failed: {error}"))
}

fn regular_database(path: &Path) -> Result<Vec<PathBuf>, String> {
    match fs::canonicalize(path) {
        Ok(path) if path.is_file() => Ok(vec![path]),
        Ok(_) => Err("OpenCode database path is not a regular file".into()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.to_string()),
    }
}

struct TranscriptScan<'a> {
    harness: &'a str,
    shape: SourceShape,
    open: &'a open_transcripts::OpenTranscripts,
    reviews: &'a BTreeMap<PathBuf, HeaderStamp>,
    next_reviews: &'a mut BTreeMap<PathBuf, HeaderStamp>,
    coverage: &'a mut DiscoveryCoverage,
}

impl TranscriptScan<'_> {
    fn files(&mut self, root: &Path) -> Result<Vec<Candidate>, String> {
        let root = match fs::canonicalize(root) {
            Ok(root) => root,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.to_string()),
        };
        let entries = fs::read_dir(root).map_err(|error| error.to_string())?;
        let mut directories = vec![(entries, 0)];
        let mut candidates = Vec::new();
        let mut entries = 0;
        let mut paths = 0;
        let mut path_bytes = 0;
        let started = Instant::now();
        while let Some((directory, depth)) = directories.last_mut() {
            let Some(entry) = directory.next() else {
                directories.pop();
                continue;
            };
            entries += 1;
            if entries > MAX_DISCOVERY_ENTRIES || started.elapsed() > MAX_SCAN_TIME {
                self.coverage.scan_partial = true;
                break;
            }
            let entry = entry.map_err(|error| error.to_string())?;
            let kind = entry.file_type().map_err(|error| error.to_string())?;
            let path = entry.path();
            if kind.is_dir() {
                if matches!(self.shape, SourceShape::KiroJsonlTree)
                    && matches!(
                        entry.file_name().to_str(),
                        Some("cli" | "snapshots" | ".index")
                    )
                {
                    continue;
                }
                if *depth < MAX_DISCOVERY_DEPTH {
                    let next_depth = *depth + 1;
                    match fs::read_dir(path) {
                        Ok(entries) => directories.push((entries, next_depth)),
                        Err(error) if error.kind() == ErrorKind::NotFound => {}
                        Err(error) => return Err(error.to_string()),
                    }
                } else {
                    self.coverage.scan_partial = true;
                }
                continue;
            }
            if !kind.is_file() || !is_transcript(&path, self.shape) {
                continue;
            }
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error.to_string()),
            };
            let modified = metadata.modified().map_err(|error| error.to_string())?;
            let file = open_transcripts::file_identity(&metadata);
            let open = self.open.contains(self.harness, file);
            let Ok(valid_path) = config_path(&path) else {
                self.coverage.scan_partial = true;
                continue;
            };
            if !open
                && (paths >= MAX_TRACKED_TRANSCRIPTS
                    || path_bytes + valid_path.len() > MAX_TRACKED_PATH_BYTES)
            {
                self.coverage.scan_partial = true;
                continue;
            }
            paths += 1;
            path_bytes += valid_path.len();
            if matches!(self.shape, SourceShape::CodexJsonlTree)
                && self.is_review(
                    &path,
                    HeaderStamp {
                        modified,
                        len: metadata.len(),
                        file,
                        review: false,
                    },
                )
            {
                self.coverage.excluded_reviews += 1;
            }
            self.coverage.eligible += 1;
            candidates.push(Candidate {
                path,
                modified,
                open,
                stamp: Some(TranscriptStamp {
                    modified,
                    len: metadata.len(),
                    file,
                }),
            });
        }
        Ok(candidates)
    }

    fn is_review(&mut self, path: &Path, mut stamp: HeaderStamp) -> bool {
        if let Some(prior) = self.reviews.get(path)
            && prior.file == stamp.file
            && prior.len == stamp.len
            && prior.modified == stamp.modified
        {
            stamp.review = prior.review;
        } else {
            match codex_review(path, stamp.file) {
                Ok(review) => stamp.review = review,
                Err(error) if error.kind() == ErrorKind::NotFound => return false,
                Err(_) => {
                    self.coverage.scan_partial = true;
                    return false;
                }
            }
        }
        let review = stamp.review;
        self.next_reviews.insert(path.to_owned(), stamp);
        review
    }
}

fn codex_review(
    path: &Path,
    identity: Option<open_transcripts::FileIdentity>,
) -> std::io::Result<bool> {
    #[derive(Deserialize)]
    struct Header {
        #[serde(rename = "type")]
        kind: String,
        payload: MetadataRow,
    }
    #[derive(Deserialize)]
    struct MetadataRow {
        #[serde(default)]
        source: Option<serde_json::Value>,
        #[serde(default)]
        thread_source: Option<String>,
    }

    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || open_transcripts::file_identity(&metadata) != identity {
        return Err(std::io::Error::other(
            "transcript identity changed during discovery",
        ));
    }
    let mut line = Vec::new();
    BufReader::new(file.take(MAX_CODEX_HEADER_BYTES)).read_until(b'\n', &mut line)?;
    if !line.ends_with(b"\n") {
        return Ok(false);
    }
    let Ok(header) = serde_json::from_slice::<Header>(&line) else {
        return Ok(false);
    };
    Ok(header.kind == "session_meta"
        && (header.payload.thread_source.as_deref() == Some("guardian_review")
            || header
                .payload
                .source
                .as_ref()
                .and_then(|source| source.pointer("/subagent/other"))
                .and_then(serde_json::Value::as_str)
                == Some("guardian")))
}

fn is_transcript(path: &Path, shape: SourceShape) -> bool {
    if path.extension().is_none_or(|ext| ext != "jsonl") {
        return false;
    }
    if !matches!(shape, SourceShape::KiroJsonlTree) {
        return true;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    let session = if path
        .file_name()
        .is_some_and(|name| name == "messages.jsonl")
    {
        Some(parent)
    } else if parent
        .file_name()
        .is_some_and(|name| name == "sub-executions")
    {
        parent.parent()
    } else {
        None
    };
    session
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("sess_"))
}

fn source_entry(
    name: &str,
    plugin_id: &str,
    file: &Path,
) -> Result<super::CollectionSourceInput, String> {
    let path = config_path(file)?;
    let digest = Sha256::digest(path.as_bytes());
    let suffix = u128::from_be_bytes(digest[..16].try_into().expect("16-byte digest prefix"));
    Ok(super::CollectionSourceInput {
        plugin_id: plugin_id.into(),
        adapter: None,
        source_root: file.to_path_buf(),
        source_id: format!("harness.{name}.{suffix:032x}"),
    })
}

fn config_path(path: &Path) -> Result<&str, String> {
    path.to_str()
        .filter(|path| path.len() <= 4_096)
        .ok_or_else(|| "bundle and session paths must be UTF-8 and at most 4096 bytes".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, FileTimes};
    use std::time::Duration;

    #[test]
    fn retained_authority_recovers_exact_configured_members_outside_polling_slots() {
        let directory =
            env::temp_dir().join(format!("agenturm-discover-retained-{}", std::process::id()));
        let codex = directory.join("codex/sessions/2026/11");
        let claude = directory.join("claude/projects/fixture");
        let pi = directory.join("pi");
        for path in [&codex, &claude, &pi] {
            fs::create_dir_all(path).unwrap();
        }
        let codex_header = r#"{"type":"session_meta","payload":{"id":"session"}}"#;
        let write = |path: &Path, first: &str, modified| {
            fs::write(path, format!("{first}\n")).unwrap();
            File::open(path)
                .unwrap()
                .set_times(
                    FileTimes::new()
                        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(modified)),
                )
                .unwrap();
        };
        let retained = codex.join("retained.jsonl");
        let review = codex.join("review.jsonl");
        let claude_retained = claude.join("retained.jsonl");
        let pi_retained = pi.join("retained.jsonl");
        write(&retained, codex_header, 1);
        for index in 0..20 {
            write(
                &codex.join(format!("newer-{index}.jsonl")),
                codex_header,
                10 + index,
            );
        }
        write(
            &review,
            r#"{"type":"session_meta","payload":{"source":{"subagent":{"other":"guardian"}}}}"#,
            100,
        );
        write(
            &claude_retained,
            r#"{"type":"user","sessionId":"native-claude"}"#,
            1,
        );
        write(&pi_retained, r#"{"type":"session","id":"native-pi"}"#, 1);
        let selection = FollowDiscovery {
            targets: vec![],
            codex_root: directory.join("codex/sessions"),
            pi_root: pi,
            claude_root: Some(directory.join("claude/projects")),
            kiro_root: None,
            opencode_db: None,
            sessions_per_harness: 4,
        };
        let selected = selection.sources().unwrap();
        assert!(!selected.iter().any(|entry| entry.source_root == retained));
        let expected = [
            source_entry("codex", agenturm_runtime::CODEX_PLUGIN_ID, &retained).unwrap(),
            source_entry("claude", CLAUDE_PLUGIN_ID, &claude_retained).unwrap(),
            source_entry("pi", PI_PLUGIN_ID, &pi_retained).unwrap(),
        ];
        let mut wanted = expected
            .iter()
            .map(|entry| entry.source_id.clone())
            .collect::<BTreeSet<_>>();
        wanted.insert(
            source_entry("codex", agenturm_runtime::CODEX_PLUGIN_ID, &review)
                .unwrap()
                .source_id,
        );
        wanted.insert(
            source_entry("pi", PI_PLUGIN_ID, &pi_retained)
                .unwrap()
                .source_id,
        );
        wanted.insert("harness.codex.unconfigured".into());
        let authorized = selection.authorize_retained_sources(&wanted).unwrap();
        assert_eq!(authorized.len(), expected.len());
        for entry in &expected {
            assert!(authorized.iter().any(|source| (
                source.source_id.as_str(),
                source.plugin_id.as_str(),
                source.source_root.as_path()
            ) == (
                entry.source_id.as_str(),
                entry.plugin_id.as_str(),
                entry.source_root.as_path()
            )));
        }
        let over_limit = (0..=MAX_RETAINED_AUTHORITY_SOURCES)
            .map(|index| format!("harness.codex.{index}"))
            .collect();
        assert!(selection.authorize_retained_sources(&over_limit).is_err());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn follow_discovery_budgets_all_harnesses_and_filters_kiro_paths() {
        let directory =
            env::temp_dir().join(format!("agenturm-discover-all-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let make_files = |paths: Vec<PathBuf>| {
            for path in paths {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                File::create(path).unwrap();
            }
        };
        let selection = FollowDiscovery {
            targets: vec![],
            codex_root: directory.join("codex"),
            pi_root: directory.join("pi"),
            claude_root: Some(directory.join("claude")),
            kiro_root: Some(directory.join("kiro")),
            opencode_db: Some(directory.join("opencode/opencode.db")),
            sessions_per_harness: MAX_SESSIONS_PER_HARNESS,
        };
        for root in [
            &selection.codex_root,
            &selection.pi_root,
            selection.claude_root.as_ref().unwrap(),
        ] {
            make_files(
                (0..8)
                    .map(|index| root.join(format!("{index}.jsonl")))
                    .collect(),
            );
        }
        let kiro = selection.kiro_root.as_ref().unwrap();
        make_files(vec![
            kiro.join("workspace/sess_1/messages.jsonl"),
            kiro.join("workspace/sess_1/sub-executions/worker.jsonl"),
            kiro.join("workspace/sess_1/unrelated.jsonl"),
            kiro.join("cli/sess_2/messages.jsonl"),
            kiro.join("workspace/unknown/messages.jsonl"),
            selection.opencode_db.clone().unwrap(),
        ]);
        let found = selection.sources().unwrap();
        fs::remove_dir_all(directory).unwrap();
        assert_eq!(found.len(), super::super::MAX_CONFIGURED_SOURCES);
        assert_eq!(
            found
                .iter()
                .take(5)
                .map(|source| source.plugin_id.as_str())
                .collect::<Vec<_>>(),
            [
                agenturm_runtime::CODEX_PLUGIN_ID,
                PI_PLUGIN_ID,
                CLAUDE_PLUGIN_ID,
                KIRO_PLUGIN_ID,
                OPENCODE_PLUGIN_ID
            ]
        );
        let kiro: BTreeSet<_> = found
            .iter()
            .filter(|source| source.plugin_id == KIRO_PLUGIN_ID)
            .map(|source| source.source_root.file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(kiro, BTreeSet::from(["messages.jsonl", "worker.jsonl"]));
    }

    #[test]
    fn discovery_selects_the_latest_nested_jsonl_files_with_stable_source_ids() {
        let directory = env::temp_dir().join(format!("agenturm-discover-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let root = directory.join("sessions");
        let nested = root.join("2026/11");
        fs::create_dir_all(&nested).unwrap();
        let base = SystemTime::now() - Duration::from_secs(60);
        for (file, seconds) in [
            (root.join("older.jsonl"), 1),
            (nested.join("recent.jsonl"), 2),
            (root.join("newer.jsonl"), 3),
            (root.join("ignored.txt"), 4),
        ] {
            File::create(file)
                .unwrap()
                .set_times(FileTimes::new().set_modified(base + Duration::from_secs(seconds)))
                .unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("newer.jsonl"), root.join("link.jsonl")).unwrap();

        let mut selection = FollowDiscovery {
            targets: vec![],
            codex_root: root.clone(),
            pi_root: directory.join("pi-missing"),
            claude_root: None,
            kiro_root: None,
            opencode_db: None,
            sessions_per_harness: 2,
        };
        let result: Vec<_> = selection
            .sources()
            .unwrap()
            .into_iter()
            .map(|source| source.source_root)
            .collect();
        selection.codex_root = root.join("missing");
        assert!(selection.sources().unwrap().is_empty());
        fs::remove_dir_all(&directory).unwrap();

        assert_eq!(
            result
                .iter()
                .map(|path| path.file_name().unwrap())
                .collect::<Vec<_>>(),
            ["newer.jsonl", "recent.jsonl"]
        );
        let first = source_entry("codex", "example.rust-codex-harness", &result[0]).unwrap();
        let second = source_entry("codex", "example.rust-codex-harness", &result[1]).unwrap();
        assert_ne!(first.source_id, second.source_id);
        assert_eq!(
            source_entry("codex", "example.rust-codex-harness", &result[0])
                .unwrap()
                .source_id,
            first.source_id
        );
        assert!(agenturm_kernel::ExtensionId::parse(&first.source_id).is_ok());
    }

    #[test]
    fn follow_selects_the_same_ten_and_reports_omitted_candidates() {
        let directory =
            env::temp_dir().join(format!("agenturm-discover-cap-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let now = SystemTime::now();
        for index in 0..13 {
            File::create(directory.join(format!("{index:02}.jsonl")))
                .unwrap()
                .set_times(FileTimes::new().set_modified(if index == 12 {
                    now - BACKFILL_WINDOW - Duration::from_secs(1)
                } else {
                    now
                }))
                .unwrap();
        }
        let selection = FollowDiscovery {
            targets: vec![],
            codex_root: directory.join("absent"),
            pi_root: directory.clone(),
            claude_root: None,
            kiro_root: None,
            opencode_db: None,
            sessions_per_harness: MAX_SESSIONS_PER_HARNESS,
        };
        let mut schedule = FollowSchedule::default();
        for _ in 0..2 {
            let (sources, coverage) = selection.follow_sources(&mut schedule, 16).unwrap();
            let names = sources
                .into_iter()
                .map(|source| {
                    source
                        .source_root
                        .file_stem()
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .parse::<usize>()
                        .unwrap()
                })
                .collect::<BTreeSet<_>>();
            assert_eq!(names, (0..10).collect());
            assert_eq!(coverage.outside_window, 1);
            assert_eq!(coverage.outside_cap, 2);
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn old_open_transcripts_do_not_displace_recent_sessions() {
        let directory =
            env::temp_dir().join(format!("agenturm-discover-open-age-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let old = directory.join("old.jsonl");
        File::create(&old)
            .unwrap()
            .set_times(FileTimes::new().set_modified(SystemTime::UNIX_EPOCH))
            .unwrap();
        let recent = directory.join("recent.jsonl");
        File::create(&recent).unwrap();
        let open = open_transcripts::OpenTranscripts::from_files("pi", &[old]);
        let selection = FollowDiscovery {
            targets: vec![],
            codex_root: directory.join("absent"),
            pi_root: directory.clone(),
            claude_root: None,
            kiro_root: None,
            opencode_db: None,
            sessions_per_harness: DEFAULT_SESSIONS_PER_HARNESS,
        };
        let (sources, coverage) = selection
            .select(&mut FollowSchedule::default(), &open, 10)
            .unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].source_root, recent);
        assert_eq!(coverage.outside_window, 1);
        fs::remove_dir_all(directory).unwrap();
    }

    fn test_directory(label: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let directory = env::temp_dir().join(format!(
            "agenturm-discovery-{label}-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn registration(value: serde_json::Value) -> DiscoveryRegistration {
        serde_json::from_value(value).unwrap()
    }

    fn write_recent(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
        File::open(path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(SystemTime::now()))
            .unwrap();
    }

    fn lookup_root(
        registration: &DiscoveryRegistration,
        platform: DiscoveryPlatform,
        variables: &[(&str, &str)],
    ) -> Result<PathBuf, String> {
        discovery_root_with(registration, platform, &|name| {
            variables
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        })
    }

    fn packaged_descriptor(name: &str) -> serde_json::Value {
        match name {
            "codex" => serde_json::json!({
                "namespace": "codex",
                "root_env": "CODEX_HOME",
                "default_root": ".codex/sessions",
                "env_suffix": "sessions",
                "shape": "codex_jsonl_tree"
            }),
            "pi" => serde_json::json!({
                "namespace": "pi",
                "root_env": "PI_CODING_AGENT_DIR",
                "default_root": ".pi/agent/sessions",
                "env_suffix": "sessions",
                "shape": "jsonl_tree"
            }),
            "claude" => serde_json::json!({
                "namespace": "claude",
                "root_env": "CLAUDE_CONFIG_DIR",
                "default_root": ".claude/projects",
                "env_suffix": "projects",
                "shape": "jsonl_tree"
            }),
            "kiro" => serde_json::json!({
                "namespace": "kiro",
                "root_env": "KIRO_HOME",
                "default_root": ".kiro/sessions",
                "env_suffix": "sessions",
                "shape": "kiro_jsonl_tree"
            }),
            "opencode" => serde_json::json!({
                "namespace": "opencode",
                "root_env": "OPENCODE_DB",
                "default_root": ".local/share/opencode/opencode.db",
                "macos_default_root": "Library/Application Support/opencode/opencode.db",
                "fallback_base_env": "XDG_DATA_HOME",
                "fallback_suffix": "opencode/opencode.db",
                "shape": "sqlite_file"
            }),
            _ => unreachable!(),
        }
    }

    fn synthetic_plugin(
        directory: &Path,
        plugin_id: &str,
        adapter_name: &str,
        discovery: serde_json::Value,
    ) -> serde_json::Value {
        let adapter = directory.join(adapter_name);
        fs::write(&adapter, format!("synthetic adapter {adapter_name}")).unwrap();
        let digest = <Sha256 as sha2::Digest>::digest(fs::read(&adapter).unwrap());
        serde_json::json!({
            "plugin_id": plugin_id,
            "adapter": adapter,
            "sha256": format!("{digest:x}"),
            "protocol": 1,
            "features": ["source-adapter/1", "configured-root/1"],
            "observation_format": "agenturm-observations/1",
            "discovery": discovery,
        })
    }

    fn write_catalog(directory: &Path, plugins: Vec<serde_json::Value>) -> PathBuf {
        let path = directory.join("agenturm-plugins.json");
        fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "version": 1,
                "plugins": plugins,
            }))
            .unwrap(),
        )
        .unwrap();
        path
    }

    fn catalog_selection(
        catalog: &BTreeMap<String, crate::ValidatedAdapter>,
        platform: DiscoveryPlatform,
        variables: &[(&str, &str)],
    ) -> Result<FollowDiscovery, String> {
        FollowDiscovery::from_catalog_with(catalog, 10, platform, &|name| {
            variables
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        })
    }

    #[test]
    fn discovery_root_resolves_precedence_suffixes_and_platform_defaults() {
        assert_eq!(
            join_optional_suffix(PathBuf::from("/a/b"), Path::new("")).as_os_str(),
            std::ffi::OsStr::new("/a/b")
        );
        assert_eq!(
            join_optional_suffix(PathBuf::from("/a/b"), Path::new("nested/data")),
            PathBuf::from("/a/b/nested/data")
        );
        let opencode = registration(packaged_descriptor("opencode"));
        assert_eq!(
            lookup_root(
                &opencode,
                DiscoveryPlatform::MacOs,
                &[("HOME", "/Users/A B")]
            )
            .unwrap(),
            PathBuf::from("/Users/A B/Library/Application Support/opencode/opencode.db")
        );
        assert_eq!(
            lookup_root(
                &opencode,
                DiscoveryPlatform::Linux,
                &[("HOME", "/home/A B")]
            )
            .unwrap(),
            PathBuf::from("/home/A B/.local/share/opencode/opencode.db")
        );
        assert_eq!(
            lookup_root(
                &opencode,
                DiscoveryPlatform::MacOs,
                &[
                    ("HOME", "/Users/A B"),
                    ("OPENCODE_DB", "/custom root/ü/opencode.db"),
                ],
            )
            .unwrap(),
            PathBuf::from("/custom root/ü/opencode.db")
        );
        assert_eq!(
            lookup_root(
                &opencode,
                DiscoveryPlatform::MacOs,
                &[("HOME", "/Users/A B"), ("OPENCODE_DB", "")],
            )
            .unwrap(),
            PathBuf::from("/Users/A B/Library/Application Support/opencode/opencode.db")
        );
        assert_eq!(
            lookup_root(
                &opencode,
                DiscoveryPlatform::Linux,
                &[("HOME", "/home/A B"), ("XDG_DATA_HOME", "/data base")],
            )
            .unwrap(),
            PathBuf::from("/data base/opencode/opencode.db")
        );
        assert_eq!(
            lookup_root(
                &opencode,
                DiscoveryPlatform::MacOs,
                &[
                    ("HOME", "/Users/A B"),
                    ("OPENCODE_DB", ""),
                    ("XDG_DATA_HOME", "/data base"),
                ],
            )
            .unwrap(),
            PathBuf::from("/data base/opencode/opencode.db")
        );
        assert_eq!(
            lookup_root(
                &opencode,
                DiscoveryPlatform::MacOs,
                &[
                    ("HOME", "/Users/A B"),
                    ("OPENCODE_DB", ""),
                    ("XDG_DATA_HOME", ""),
                ],
            )
            .unwrap(),
            PathBuf::from("/Users/A B/Library/Application Support/opencode/opencode.db")
        );

        let pi = registration(packaged_descriptor("pi"));
        assert_eq!(
            lookup_root(
                &pi,
                DiscoveryPlatform::Linux,
                &[("HOME", "/home/a"), ("PI_CODING_AGENT_DIR", "/custom pi")],
            )
            .unwrap(),
            PathBuf::from("/custom pi/sessions")
        );

        let plain = registration(serde_json::json!({
            "namespace": "fixture",
            "root_env": "FIXTURE_ROOT",
            "default_root": ".fixture/sessions",
            "env_suffix": "nested",
            "shape": "jsonl_tree"
        }));
        assert_eq!(
            lookup_root(&plain, DiscoveryPlatform::MacOs, &[("HOME", "/Users/a")]).unwrap(),
            PathBuf::from("/Users/a/.fixture/sessions")
        );
        assert_eq!(
            lookup_root(&plain, DiscoveryPlatform::Linux, &[("HOME", "/home/a")]).unwrap(),
            PathBuf::from("/home/a/.fixture/sessions")
        );
        assert!(
            lookup_root(
                &plain,
                DiscoveryPlatform::Linux,
                &[("HOME", "/home/a"), ("FIXTURE_ROOT", "relative")],
            )
            .unwrap_err()
            .contains("must be absolute")
        );
        assert!(
            lookup_root(
                &plain,
                DiscoveryPlatform::Linux,
                &[("HOME", "/home/a"), ("FIXTURE_ROOT", "")],
            )
            .is_ok()
        );
        for variables in [vec![], vec![("HOME", "relative/home")], vec![("HOME", "")]] {
            assert!(
                lookup_root(&plain, DiscoveryPlatform::Linux, &variables).is_err(),
                "{variables:?}"
            );
        }
        let fallback = registration(serde_json::json!({
            "namespace": "opencode",
            "root_env": "OPENCODE_DB",
            "default_root": ".local/share/opencode/opencode.db",
            "fallback_base_env": "XDG_DATA_HOME",
            "fallback_suffix": "opencode/opencode.db",
            "shape": "sqlite_file"
        }));
        assert!(
            lookup_root(
                &fallback,
                DiscoveryPlatform::Linux,
                &[("HOME", "/home/a"), ("XDG_DATA_HOME", "relative/xdg")],
            )
            .unwrap_err()
            .contains("must be absolute")
        );
        let long_root = "/".repeat(4_100);
        assert!(
            lookup_root(
                &plain,
                DiscoveryPlatform::Linux,
                &[("HOME", "/home/a"), ("FIXTURE_ROOT", &long_root)],
            )
            .unwrap_err()
            .contains("path limit")
        );
    }

    #[test]
    fn discovery_registration_validates_components_and_environment_names() {
        let valid = registration(serde_json::json!({
            "namespace": "fixture",
            "root_env": "FIXTURE_ROOT",
            "default_root": "Library/Application Support/Fixture Data/セッション",
            "macos_default_root": "Library/Application Support/Fixture Data/Mac セッション",
            "env_suffix": "nested/data",
            "fallback_base_env": "FIXTURE_FALLBACK",
            "fallback_suffix": "fallback/data",
            "shape": "jsonl_tree"
        }));
        assert!(valid.validate().is_ok());
        let assert_invalid = |registration: DiscoveryRegistration| {
            assert_eq!(
                registration.validate().unwrap_err(),
                "invalid adapter discovery registration"
            );
        };
        let mutations: [fn(&mut DiscoveryRegistration); 20] = [
            |r| r.namespace = "Fixture".into(),
            |r| r.namespace.clear(),
            |r| r.namespace = "a".repeat(33),
            |r| r.default_root = PathBuf::from("/absolute"),
            |r| r.default_root = PathBuf::from("../escape"),
            |r| r.default_root = PathBuf::from("nested/../escape"),
            |r| r.default_root = PathBuf::from("."),
            |r| r.default_root.clear(),
            |r| r.macos_default_root = Some(PathBuf::from("/absolute")),
            |r| r.macos_default_root = Some(PathBuf::from("../escape")),
            |r| r.macos_default_root = Some(PathBuf::new()),
            |r| r.env_suffix = PathBuf::from("/absolute"),
            |r| r.env_suffix = PathBuf::from("nested/../escape"),
            |r| r.fallback_suffix = PathBuf::from("/absolute"),
            |r| r.fallback_suffix = PathBuf::from("../escape"),
            |r| r.root_env = Some("lowercase".into()),
            |r| r.root_env = Some("HAS-DASH".into()),
            |r| r.root_env = Some(String::new()),
            |r| r.root_env = Some("A".repeat(65)),
            |r| r.fallback_base_env = Some("lowercase".into()),
        ];
        for mutate in mutations {
            let mut bad = valid.clone();
            mutate(&mut bad);
            assert_invalid(bad);
        }
        assert!(
            serde_json::from_value::<DiscoveryRegistration>(serde_json::json!({
                "namespace": "fixture",
                "default_root": "ok",
                "shape": "jsonl_tree",
                "unknown": true
            }))
            .is_err()
        );
    }

    #[test]
    fn packaged_descriptors_register_defaults_ordering_and_overrides() {
        let directory = test_directory("packaged");
        let plugins = ["codex", "pi", "claude", "kiro", "opencode"]
            .into_iter()
            .map(|name| {
                synthetic_plugin(
                    &directory,
                    &format!("example.rust-{name}-harness"),
                    &format!("{name}-adapter"),
                    packaged_descriptor(name),
                )
            })
            .collect();
        let catalog_path = write_catalog(&directory, plugins);
        let catalog = crate::load_adapter_catalog(&catalog_path).unwrap();
        assert_eq!(catalog.len(), 5);
        assert!(catalog.values().all(|adapter| adapter.discovery.is_some()));

        let home = "/Users/Fixture User";
        let selection =
            catalog_selection(&catalog, DiscoveryPlatform::Linux, &[("HOME", home)]).unwrap();
        assert_eq!(
            selection
                .targets
                .iter()
                .map(|target| target.namespace.as_str())
                .collect::<Vec<_>>(),
            ["claude", "codex", "kiro", "opencode", "pi"]
        );
        let roots = |selection: &FollowDiscovery| {
            selection
                .targets
                .iter()
                .map(|target| (target.namespace.clone(), target.root.clone()))
                .collect::<BTreeMap<_, _>>()
        };
        let linux = roots(&selection);
        assert_eq!(
            linux["codex"],
            PathBuf::from("/Users/Fixture User/.codex/sessions")
        );
        assert_eq!(
            linux["pi"],
            PathBuf::from("/Users/Fixture User/.pi/agent/sessions")
        );
        assert_eq!(
            linux["claude"],
            PathBuf::from("/Users/Fixture User/.claude/projects")
        );
        assert_eq!(
            linux["kiro"],
            PathBuf::from("/Users/Fixture User/.kiro/sessions")
        );
        assert_eq!(
            linux["opencode"],
            PathBuf::from("/Users/Fixture User/.local/share/opencode/opencode.db")
        );

        let macos =
            catalog_selection(&catalog, DiscoveryPlatform::MacOs, &[("HOME", home)]).unwrap();
        assert_eq!(
            roots(&macos)["opencode"],
            PathBuf::from("/Users/Fixture User/Library/Application Support/opencode/opencode.db")
        );
        assert_eq!(macos.targets.len(), 5);

        let overridden = catalog_selection(
            &catalog,
            DiscoveryPlatform::MacOs,
            &[
                ("HOME", home),
                ("CODEX_HOME", "/Custom Roots/codex"),
                ("PI_CODING_AGENT_DIR", "/Custom Roots/pi"),
                ("CLAUDE_CONFIG_DIR", "/Custom Roots/claude"),
                ("KIRO_HOME", "/Custom Roots/kiro"),
                ("OPENCODE_DB", "/Custom Roots/opencode data.db"),
            ],
        )
        .unwrap();
        let overridden = roots(&overridden);
        assert_eq!(
            overridden["codex"],
            PathBuf::from("/Custom Roots/codex/sessions")
        );
        assert_eq!(overridden["pi"], PathBuf::from("/Custom Roots/pi/sessions"));
        assert_eq!(
            overridden["claude"],
            PathBuf::from("/Custom Roots/claude/projects")
        );
        assert_eq!(
            overridden["kiro"],
            PathBuf::from("/Custom Roots/kiro/sessions")
        );
        assert_eq!(
            overridden["opencode"],
            PathBuf::from("/Custom Roots/opencode data.db")
        );

        let fallback = catalog_selection(
            &catalog,
            DiscoveryPlatform::Linux,
            &[
                ("HOME", home),
                ("OPENCODE_DB", ""),
                ("XDG_DATA_HOME", "/Fallback Root"),
            ],
        )
        .unwrap();
        assert_eq!(
            roots(&fallback)["opencode"],
            PathBuf::from("/Fallback Root/opencode/opencode.db")
        );

        let tampered = directory.join("pi-adapter");
        fs::write(&tampered, b"changed artifact").unwrap();
        assert!(
            crate::load_adapter_catalog(&catalog_path)
                .unwrap_err()
                .contains("hash mismatch")
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn synthetic_catalog_descriptor_discovers_once_and_rejects_escapes_and_duplicates() {
        let directory = test_directory("synthetic");
        let home = directory.join("home");
        let root = home.join("Library/Application Support/Agenturm Fixture/セッション Data");
        let recent = root.join("recent one.jsonl");
        write_recent(&recent, "{}\n");
        let unrelated = home.join("Library/Application Support/Unrelated/secret.jsonl");
        write_recent(&unrelated, "{}\n");
        let outside = directory.join("outside/escaped.jsonl");
        write_recent(&outside, "{}\n");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("escaped-file.jsonl")).unwrap();
            std::os::unix::fs::symlink(outside.parent().unwrap(), root.join("escaped-dir"))
                .unwrap();
        }
        let plugin = synthetic_plugin(
            &directory,
            "fixture.synthetic-discovery",
            "synthetic-adapter",
            serde_json::json!({
                "namespace": "synthetic",
                "root_env": "SYNTHETIC_ROOT",
                "default_root": ".synthetic/sessions",
                "macos_default_root": "Library/Application Support/Agenturm Fixture/セッション Data",
                "env_suffix": "nested",
                "fallback_base_env": "SYNTHETIC_FALLBACK",
                "fallback_suffix": "fallback/nested",
                "shape": "jsonl_tree"
            }),
        );
        let catalog_path = write_catalog(&directory, vec![plugin]);
        let catalog = crate::load_adapter_catalog(&catalog_path).unwrap();
        let home_string = home.to_str().unwrap();
        let selection =
            catalog_selection(&catalog, DiscoveryPlatform::MacOs, &[("HOME", home_string)])
                .unwrap();
        let sources = selection.sources().unwrap();
        assert_eq!(sources.len(), 1);
        let canonical_recent = fs::canonicalize(&recent).unwrap();
        assert_eq!(sources[0].source_root, canonical_recent);
        assert_eq!(sources[0].plugin_id, "fixture.synthetic-discovery");
        assert!(sources[0].source_id.starts_with("harness.synthetic."));
        let source_id = sources[0].source_id.clone();
        let second = selection.sources().unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].source_id, source_id);
        assert!(
            !second
                .iter()
                .any(|source| source.source_root.ends_with("secret.jsonl"))
        );
        assert!(
            !second
                .iter()
                .any(|source| source.source_root.ends_with("escaped.jsonl"))
        );

        let mut schedule = FollowSchedule::default();
        let (followed, coverage) = selection.follow_sources(&mut schedule, 16).unwrap();
        assert_eq!(followed.len(), 1);
        assert_eq!(followed[0].source_id, source_id);
        assert_eq!(coverage.selected, 1);
        let authorized = selection
            .authorize_retained_sources(&BTreeSet::from([source_id.clone()]))
            .unwrap();
        assert_eq!(authorized.len(), 1);
        assert_eq!(authorized[0].source_id, source_id);
        assert_eq!(authorized[0].source_root, canonical_recent);
        let escaped_id = source_entry("synthetic", "fixture.synthetic-discovery", &outside)
            .unwrap()
            .source_id;
        assert!(
            selection
                .authorize_retained_sources(&BTreeSet::from([escaped_id]))
                .unwrap()
                .is_empty()
        );
        let duplicate_targets = FollowDiscovery {
            targets: vec![
                FollowTarget {
                    namespace: "synthetic".into(),
                    plugin_id: "fixture.synthetic-discovery".into(),
                    root: root.clone(),
                    shape: SourceShape::JsonlTree,
                },
                FollowTarget {
                    namespace: "synthetic".into(),
                    plugin_id: "fixture.synthetic-discovery".into(),
                    root: root.join("nested"),
                    shape: SourceShape::JsonlTree,
                },
            ],
            codex_root: PathBuf::new(),
            pi_root: PathBuf::new(),
            claude_root: None,
            kiro_root: None,
            opencode_db: None,
            sessions_per_harness: 4,
        };
        assert_eq!(
            duplicate_targets
                .validate_catalog_targets(&catalog)
                .unwrap_err(),
            "follow discovery contains a duplicate namespace"
        );

        let override_base = directory.join("custom root ü");
        let override_file = override_base.join("nested/override.jsonl");
        write_recent(&override_file, "{}\n");
        let override_selection = catalog_selection(
            &catalog,
            DiscoveryPlatform::MacOs,
            &[
                ("HOME", home_string),
                ("SYNTHETIC_ROOT", override_base.to_str().unwrap()),
            ],
        )
        .unwrap();
        let overridden = override_selection.sources().unwrap();
        assert_eq!(overridden.len(), 1);
        assert_eq!(
            overridden[0].source_root,
            fs::canonicalize(&override_file).unwrap()
        );

        let duplicate_catalog = write_catalog(
            &directory,
            vec![
                synthetic_plugin(
                    &directory,
                    "fixture.synthetic-one",
                    "synthetic-one-adapter",
                    serde_json::json!({
                        "namespace": "duplicate",
                        "default_root": ".duplicate/one",
                        "shape": "jsonl_tree"
                    }),
                ),
                synthetic_plugin(
                    &directory,
                    "fixture.synthetic-two",
                    "synthetic-two-adapter",
                    serde_json::json!({
                        "namespace": "duplicate",
                        "default_root": ".duplicate/two",
                        "shape": "jsonl_tree"
                    }),
                ),
            ],
        );
        let duplicate_catalog = crate::load_adapter_catalog(&duplicate_catalog).unwrap();
        assert!(
            catalog_selection(
                &duplicate_catalog,
                DiscoveryPlatform::Linux,
                &[("HOME", "/home/a")]
            )
            .unwrap_err()
            .contains("duplicate discovery namespaces")
        );

        let invalid_catalog = write_catalog(
            &directory,
            vec![synthetic_plugin(
                &directory,
                "fixture.invalid-descriptor",
                "invalid-descriptor-adapter",
                serde_json::json!({
                    "namespace": "invalid",
                    "default_root": "../escape",
                    "shape": "jsonl_tree"
                }),
            )],
        );
        assert!(
            crate::load_adapter_catalog(&invalid_catalog)
                .unwrap_err()
                .contains("invalid adapter discovery registration")
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn unavailable_provider_does_not_hide_valid_siblings() {
        let directory = test_directory("unavailable");
        let codex_root = directory.join("codex-root-file");
        fs::write(&codex_root, b"not a directory").unwrap();
        let pi_root = directory.join("pi/sessions");
        let now = SystemTime::now();
        for (index, seconds) in [(0, 60), (1, 2), (2, 1)] {
            let path = pi_root.join(format!("session-{index}.jsonl"));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "{}\n").unwrap();
            File::open(&path)
                .unwrap()
                .set_times(FileTimes::new().set_modified(now - Duration::from_secs(seconds)))
                .unwrap();
        }
        let opencode_root = directory.join("opencode-dir");
        fs::create_dir_all(&opencode_root).unwrap();
        let selection = FollowDiscovery {
            targets: vec![],
            codex_root,
            pi_root: pi_root.clone(),
            claude_root: Some(directory.join("claude-missing")),
            kiro_root: None,
            opencode_db: Some(opencode_root),
            sessions_per_harness: 2,
        };
        let found = selection.sources().unwrap();
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|source| source.plugin_id == PI_PLUGIN_ID));
        let selected_ids = found
            .iter()
            .map(|source| source.source_id.as_str())
            .collect::<BTreeSet<_>>();
        assert_eq!(selected_ids.len(), 2);
        let mut schedule = FollowSchedule::default();
        let (followed, coverage) = selection.follow_sources(&mut schedule, 16).unwrap();
        assert_eq!(followed.len(), 2);
        assert!(coverage.scan_partial);
        assert_eq!(coverage.selected, 2);

        let oldest = fs::canonicalize(pi_root.join("session-0.jsonl")).unwrap();
        assert!(!found.iter().any(|source| source.source_root == oldest));
        let oldest_id = source_entry("pi", PI_PLUGIN_ID, &oldest).unwrap().source_id;
        let authorized = selection
            .authorize_retained_sources(&BTreeSet::from([
                oldest_id.clone(),
                "harness.codex.unavailable".into(),
            ]))
            .unwrap();
        assert_eq!(authorized.len(), 1);
        assert_eq!(authorized[0].source_id, oldest_id);
        assert_eq!(authorized[0].plugin_id, PI_PLUGIN_ID);
        assert_eq!(authorized[0].source_root, oldest);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn legacy_follow_configs_remain_readable_and_targets_round_trip() {
        let legacy: FollowDiscovery = serde_json::from_value(serde_json::json!({
            "codex_root": "/legacy/codex/sessions",
            "pi_root": "/legacy/pi/sessions",
            "claude_root": "/legacy/claude/projects",
            "kiro_root": "/legacy/kiro/sessions",
            "opencode_db": "/legacy/opencode.db",
            "sessions_per_harness": 3
        }))
        .unwrap();
        assert!(legacy.targets.is_empty());
        assert_eq!(legacy.codex_root, PathBuf::from("/legacy/codex/sessions"));
        assert_eq!(legacy.pi_root, PathBuf::from("/legacy/pi/sessions"));
        assert_eq!(
            legacy.claude_root,
            Some(PathBuf::from("/legacy/claude/projects"))
        );
        assert_eq!(
            legacy.kiro_root,
            Some(PathBuf::from("/legacy/kiro/sessions"))
        );
        assert_eq!(
            legacy.opencode_db,
            Some(PathBuf::from("/legacy/opencode.db"))
        );
        assert_eq!(legacy.sessions_per_harness, 3);

        let modern = FollowDiscovery {
            targets: vec![FollowTarget {
                namespace: "fixture".into(),
                plugin_id: "fixture.synthetic".into(),
                root: PathBuf::from("/custom root/ü"),
                shape: SourceShape::JsonlTree,
            }],
            codex_root: PathBuf::new(),
            pi_root: PathBuf::new(),
            claude_root: None,
            kiro_root: None,
            opencode_db: None,
            sessions_per_harness: 4,
        };
        let encoded = serde_json::to_value(&modern).unwrap();
        assert!(encoded.get("codex_root").is_none());
        assert!(encoded.get("pi_root").is_none());
        let decoded: FollowDiscovery = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, modern);
    }
}
