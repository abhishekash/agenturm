//! Read-only diagnostics for missing local evidence.
//!
//! Every check inspects bounded metadata only. No check creates a store,
//! configuration file, database sidecar, permission or grant.

use crate::discovery::{self, DiscoveryRegistration, FollowDiscovery, FollowTarget, SourceShape};
use rusqlite::OptionalExtension;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

const DOCTOR_SCHEMA_VERSION: u32 = 1;
const MAX_CONFIG_BYTES: u64 = 256 * 1024;
const MAX_METADATA_ROWS: usize = 256;
const MIN_STORE_SCHEMA: i64 = 8;
const STORE_FORMAT_PREFIX: &str = "agenturm.observation-store.v";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DoctorOptions {
    pub json: bool,
    pub db: Option<PathBuf>,
    pub config: Option<PathBuf>,
}

pub(crate) fn parse(args: &[String]) -> Result<DoctorOptions, String> {
    let mut json = false;
    let mut db = None;
    let mut config = None;
    let mut index = 0;
    while let Some(flag) = args.get(index) {
        match flag.as_str() {
            "--json" if !json => {
                json = true;
                index += 1;
            }
            "--db" if db.is_none() => {
                let value = args
                    .get(index + 1)
                    .filter(|value| !value.is_empty() && !value.starts_with("--"))
                    .ok_or_else(crate::usage)?;
                db = Some(PathBuf::from(value));
                index += 2;
            }
            "--config" if config.is_none() => {
                let value = args
                    .get(index + 1)
                    .filter(|value| !value.is_empty() && !value.starts_with("--"))
                    .ok_or_else(crate::usage)?;
                config = Some(PathBuf::from(value));
                index += 2;
            }
            "--json" | "--db" | "--config" => {
                return Err(format!("duplicate option {flag}\n{}", crate::usage()));
            }
            _ => return Err(crate::usage()),
        }
    }
    Ok(DoctorOptions { json, db, config })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorStatus {
    Available,
    Missing,
    Denied,
    Unsupported,
    Invalid,
}

impl DoctorStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Missing => "missing",
            Self::Denied => "denied",
            Self::Unsupported => "unsupported",
            Self::Invalid => "invalid",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorOverall {
    Ok,
    Attention,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DoctorCheck {
    pub id: String,
    pub status: DoctorStatus,
    pub detail: String,
    pub action: Option<String>,
    pub blocking: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DoctorReport {
    pub schema_version: u32,
    pub overall: DoctorOverall,
    pub exit_code: u8,
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    pub fn render(&self, json: bool) -> Result<String, String> {
        if json {
            let mut text = serde_json::to_string_pretty(self)
                .map_err(|error| format!("encode doctor report failed: {error}"))?;
            text.push('\n');
            return Ok(text);
        }
        let mut counts = BTreeMap::<&'static str, usize>::new();
        for check in &self.checks {
            *counts.entry(check.status.label()).or_default() += 1;
        }
        let mut output = format!(
            "Agenturm doctor: {}\n",
            match self.overall {
                DoctorOverall::Ok => "ok",
                DoctorOverall::Attention => "attention needed",
            }
        );
        let summary = ["available", "missing", "denied", "unsupported", "invalid"]
            .into_iter()
            .map(|status| format!("{status} {}", counts.get(status).copied().unwrap_or(0)))
            .collect::<Vec<_>>()
            .join(" · ");
        writeln!(output, "Checks: {summary}").map_err(|_| "render doctor report failed")?;
        for check in &self.checks {
            writeln!(
                output,
                "[{}{}] {}: {}",
                check.status.label(),
                if check.blocking { "!" } else { "" },
                check.id,
                check.detail
            )
            .map_err(|_| "render doctor report failed")?;
            if let Some(action) = &check.action {
                writeln!(output, "    action: {action}")
                    .map_err(|_| "render doctor report failed")?;
            }
        }
        Ok(output)
    }
}

pub fn execute_doctor(options: &DoctorOptions) -> Result<DoctorReport, String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("resolve Agenturm executable failed: {error}"))?;
    let get_env = |name: &str| std::env::var_os(name);
    Ok(inspect(options, &get_env, &executable))
}

fn inspect(
    options: &DoctorOptions,
    get_env: &dyn Fn(&str) -> Option<OsString>,
    executable: &Path,
) -> DoctorReport {
    let mut checks = Vec::new();
    checks.push(platform_check());
    checks.push(architecture_check());
    checks.push(binary_check(executable));
    checks.extend(capability_checks());

    let executable = fs::canonicalize(executable).unwrap_or_else(|_| executable.to_path_buf());
    let bundle_bin = executable.parent().map(Path::to_path_buf);
    let bundle_root = bundle_bin
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    let bundle_host = bundle_bin
        .as_ref()
        .map(|bin| bin.join("agenturm-plugin-host"));
    let bundle_catalog = bundle_root
        .as_ref()
        .map(|root| root.join("agenturm-plugins.json"));

    let home = nonempty_env(get_env, "HOME");
    let state_home = nonempty_env(get_env, "XDG_STATE_HOME");
    let state_directory =
        crate::cockpit_startup::state_directory(state_home.as_deref(), home.as_deref());

    let selection = select_config(options, get_env, state_directory.as_ref());
    let config = inspect_config(&selection);
    checks.push(config.check.clone());
    let catalog = inspect_catalog(&config, bundle_catalog.as_deref());
    checks.push(catalog.check.clone());
    checks.push(inspect_plugin_host(&config, bundle_host.as_deref()));

    let (source_checks, authority) =
        inspect_sources(&selection, &config, catalog.catalog.as_ref(), get_env);
    checks.extend(source_checks);

    let history = inspect_history(options.db.as_deref(), state_directory.as_ref());
    match history {
        HistoryInspection::Available {
            store,
            sessions,
            sources,
        } => {
            checks.push(store);
            checks.push(sessions);
            checks.push(recorded_sources_check(&sources, authority));
        }
        HistoryInspection::Unavailable {
            store,
            sessions,
            recorded,
        } => {
            checks.push(store);
            checks.push(sessions);
            checks.push(recorded);
        }
    }

    let blocking = checks.iter().any(|check| check.blocking);
    DoctorReport {
        schema_version: DOCTOR_SCHEMA_VERSION,
        overall: if blocking {
            DoctorOverall::Attention
        } else {
            DoctorOverall::Ok
        },
        exit_code: u8::from(blocking),
        checks,
    }
}

fn nonempty_env(get_env: &dyn Fn(&str) -> Option<OsString>, name: &str) -> Option<OsString> {
    get_env(name).filter(|value| !value.is_empty())
}

fn check(
    id: impl Into<String>,
    status: DoctorStatus,
    detail: impl Into<String>,
    action: Option<&str>,
    blocking: bool,
) -> DoctorCheck {
    DoctorCheck {
        id: id.into(),
        status,
        detail: detail.into(),
        action: action.map(str::to_owned),
        blocking,
    }
}

fn safe_identifier(value: &str) -> String {
    let mut output = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .take(96)
        .collect::<String>();
    if output.is_empty() {
        output.push_str("configured");
    }
    output
}

fn platform_check() -> DoctorCheck {
    let os = std::env::consts::OS;
    if matches!(os, "linux" | "macos") {
        check("platform", DoctorStatus::Available, os, None, false)
    } else {
        check(
            "platform",
            DoctorStatus::Unsupported,
            format!("{os} is not supported"),
            Some("Use a supported Linux or Apple Silicon macOS build."),
            true,
        )
    }
}

fn architecture_check() -> DoctorCheck {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let supported = match os {
        "linux" => matches!(arch, "x86_64" | "aarch64"),
        "macos" => arch == "aarch64",
        _ => false,
    };
    if supported {
        check("architecture", DoctorStatus::Available, arch, None, false)
    } else {
        check(
            "architecture",
            DoctorStatus::Unsupported,
            format!("{os}/{arch} is not supported"),
            Some("Use a supported Linux x86_64/aarch64 or Apple Silicon macOS arm64 build."),
            true,
        )
    }
}

fn binary_check(executable: &Path) -> DoctorCheck {
    match readable_file_status(executable) {
        Ok(()) => check(
            "binary",
            DoctorStatus::Available,
            format!("agenturm {}", env!("CARGO_PKG_VERSION")),
            None,
            false,
        ),
        Err(FileProblem::Missing) => check(
            "binary",
            DoctorStatus::Missing,
            "installed executable is missing",
            Some("Reinstall Agenturm from the official bundle."),
            true,
        ),
        Err(FileProblem::Denied) => check(
            "binary",
            DoctorStatus::Denied,
            "installed executable is not readable",
            Some("Restore read and execute permission on the installed Agenturm executable."),
            true,
        ),
        Err(FileProblem::Invalid) => check(
            "binary",
            DoctorStatus::Invalid,
            "installed executable path is not a regular file",
            Some("Reinstall Agenturm from the official bundle."),
            true,
        ),
    }
}

fn prompt_history_capability(supported: bool) -> DoctorCheck {
    if supported {
        check(
            "capability.prompt_history",
            DoctorStatus::Available,
            "verified local prompt history is compiled for this platform",
            None,
            false,
        )
    } else {
        check(
            "capability.prompt_history",
            DoctorStatus::Unsupported,
            "verified local prompt history is not compiled for this platform",
            Some(
                "Install a build that provides portable verified prompt history for this platform.",
            ),
            false,
        )
    }
}

fn native_names_capability(supported: bool) -> DoctorCheck {
    if supported {
        check(
            "capability.native_names",
            DoctorStatus::Available,
            "native roster name and project enrichment is compiled for this platform",
            None,
            false,
        )
    } else {
        check(
            "capability.native_names",
            DoctorStatus::Unsupported,
            "native roster name and project enrichment is not compiled for this platform",
            Some(
                "Install a build that provides portable native roster enrichment for this platform.",
            ),
            false,
        )
    }
}

fn capability_checks() -> Vec<DoctorCheck> {
    // These predicates mirror the compile-time gates in the linked
    // application modules rather than claiming a static capability table.
    let linux = cfg!(target_os = "linux");
    let prompt_history = cfg!(any(target_os = "linux", target_os = "macos"));
    let native_names = cfg!(any(target_os = "linux", target_os = "macos"));
    vec![
        prompt_history_capability(prompt_history),
        native_names_capability(native_names),
        if linux {
            check(
                "capability.open_handles",
                DoctorStatus::Available,
                "open transcript handle prioritization is compiled for this platform",
                None,
                false,
            )
        } else {
            check(
                "capability.open_handles",
                DoctorStatus::Unsupported,
                "open transcript handle prioritization is unavailable on this platform; bounded discovery still runs",
                Some(
                    "No action is required for bounded discovery; handle prioritization is optional.",
                ),
                false,
            )
        },
        managed_service_capability_for(std::env::consts::OS),
    ]
}

fn managed_service_capability_for(platform: &str) -> DoctorCheck {
    match platform {
        "linux" => check(
            "capability.managed_service",
            DoctorStatus::Available,
            "systemd user service management is compiled for this platform",
            None,
            false,
        ),
        "macos" => check(
            "capability.managed_service",
            DoctorStatus::Available,
            "launchd user LaunchAgent management is compiled for this platform",
            None,
            false,
        ),
        _ => check(
            "capability.managed_service",
            DoctorStatus::Unsupported,
            "managed background service management is unavailable on this platform",
            Some("Use the foreground cockpit or a configured `agenturm collect --watch` process."),
            false,
        ),
    }
}

#[derive(Clone, Debug)]
enum ConfigSelection {
    Explicit(PathBuf),
    LiveOverride(PathBuf),
    Archive(PathBuf),
    ArchiveMissing,
    Bundled,
}

fn select_config(
    options: &DoctorOptions,
    get_env: &dyn Fn(&str) -> Option<OsString>,
    state_directory: Result<&PathBuf, &String>,
) -> ConfigSelection {
    if let Some(config) = &options.config {
        return ConfigSelection::Explicit(config.clone());
    }
    if let Some(db) = &options.db {
        if let Some(content_config) = nonempty_env(get_env, "AGENTURM_CONTENT_CONFIG") {
            return ConfigSelection::Archive(PathBuf::from(content_config));
        }
        let sibling = db.with_file_name("sources.json");
        return match fs::symlink_metadata(&sibling) {
            Ok(_) => ConfigSelection::Archive(sibling),
            Err(error) if error.kind() == ErrorKind::NotFound => ConfigSelection::ArchiveMissing,
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                ConfigSelection::Archive(sibling)
            }
            Err(_) => ConfigSelection::ArchiveMissing,
        };
    }
    if let Ok(directory) = state_directory {
        let live = directory.join("live-sources.json");
        if fs::symlink_metadata(&live).is_ok() {
            return ConfigSelection::LiveOverride(live);
        }
    }
    ConfigSelection::Bundled
}

struct ParsedConfig {
    version: u32,
    plugin_host: PathBuf,
    plugin_catalog: Option<PathBuf>,
}

struct ConfigInspection {
    check: DoctorCheck,
    parsed: Option<ParsedConfig>,
    validated: Option<crate::ValidatedCollectionConfig>,
    base: Option<PathBuf>,
}

fn inspect_config(selection: &ConfigSelection) -> ConfigInspection {
    let path = match selection {
        ConfigSelection::Bundled => {
            return ConfigInspection {
                check: check(
                    "config",
                    DoctorStatus::Available,
                    "no saved live override; bundled discovery defines collection roots",
                    None,
                    false,
                ),
                parsed: None,
                validated: None,
                base: None,
            };
        }
        ConfigSelection::ArchiveMissing => {
            return ConfigInspection {
                check: check(
                    "config",
                    DoctorStatus::Missing,
                    "no archive collection config was found beside the selected history",
                    Some(
                        "Pass --config <json-path> or place sources.json beside the history to authorize retained sources.",
                    ),
                    false,
                ),
                parsed: None,
                validated: None,
                base: None,
            };
        }
        ConfigSelection::Explicit(path)
        | ConfigSelection::LiveOverride(path)
        | ConfigSelection::Archive(path) => path,
    };
    let explicit = matches!(selection, ConfigSelection::Explicit(_));
    let missing_blocking = explicit;
    if let Err(problem) = readable_file_status(path) {
        let (status, detail, action) = match problem {
            FileProblem::Missing => (
                DoctorStatus::Missing,
                "collection config file is missing",
                "Provide an existing collection config or regenerate one with `agenturm discover --follow`.",
            ),
            FileProblem::Denied => (
                DoctorStatus::Denied,
                "collection config file is not readable",
                "Restore read permission on the collection config or provide another config path.",
            ),
            FileProblem::Invalid => (
                DoctorStatus::Invalid,
                "collection config path is not a regular file",
                "Point --config at a regular JSON collection config file.",
            ),
        };
        return ConfigInspection {
            check: check(
                "config",
                status,
                detail,
                Some(action),
                missing_blocking || status != DoctorStatus::Missing,
            ),
            parsed: None,
            validated: None,
            base: config_base(path),
        };
    }
    let mut bytes = Vec::new();
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) => {
            let (status, detail, action) = classify_open_error(&error, "collection config");
            return ConfigInspection {
                check: check("config", status, detail, Some(action), true),
                parsed: None,
                validated: None,
                base: config_base(path),
            };
        }
    };
    if file
        .take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return ConfigInspection {
            check: check(
                "config",
                DoctorStatus::Denied,
                "collection config file could not be read",
                Some("Check read permission and size limits on the collection config."),
                true,
            ),
            parsed: None,
            validated: None,
            base: config_base(path),
        };
    }
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return ConfigInspection {
            check: check(
                "config",
                DoctorStatus::Invalid,
                "collection config exceeds the 256 KiB limit",
                Some(
                    "Reduce the collection config size or regenerate it with `agenturm discover --follow`.",
                ),
                true,
            ),
            parsed: None,
            validated: None,
            base: config_base(path),
        };
    }
    let raw: crate::CollectionConfigFile = match serde_json::from_slice(&bytes) {
        Ok(config) => config,
        Err(_) => {
            return ConfigInspection {
                check: check(
                    "config",
                    DoctorStatus::Invalid,
                    "collection config is not valid JSON",
                    Some(
                        "Fix the collection config or regenerate it with `agenturm discover --follow`.",
                    ),
                    true,
                ),
                parsed: None,
                validated: None,
                base: config_base(path),
            };
        }
    };
    let parsed = ParsedConfig {
        version: raw.version,
        plugin_host: raw.plugin_host.clone(),
        plugin_catalog: raw.plugin_catalog.clone(),
    };
    let base = config_base(path);
    match crate::load_collection_config_mode(path, false) {
        Ok(validated) => {
            let detail = if validated.follow.is_some() {
                format!(
                    "collection config is valid; follow mode with {} target(s)",
                    validated
                        .follow
                        .as_ref()
                        .map(|follow| follow.selection.roots().count())
                        .unwrap_or(0)
                )
            } else {
                format!(
                    "collection config is valid; {} configured source(s)",
                    validated.sources.len()
                )
            };
            ConfigInspection {
                check: check("config", DoctorStatus::Available, detail, None, false),
                parsed: Some(parsed),
                validated: Some(validated),
                base,
            }
        }
        Err(error) => {
            let (detail, action) = classify_config_error(&error);
            ConfigInspection {
                check: check("config", DoctorStatus::Invalid, detail, Some(action), true),
                parsed: Some(parsed),
                validated: None,
                base,
            }
        }
    }
}

fn config_base(path: &Path) -> Option<PathBuf> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::path::absolute(parent).ok()
}

fn resolve_config_path(base: Option<&Path>, value: &Path) -> PathBuf {
    if value.is_absolute() {
        value.to_path_buf()
    } else if let Some(base) = base {
        base.join(value)
    } else {
        value.to_path_buf()
    }
}

fn classify_config_error(error: &str) -> (&'static str, &'static str) {
    if error.contains("hash mismatch") {
        (
            "collection config references a plugin catalog with a pinned adapter mismatch",
            "Repair the catalog pin or reinstall the matching adapter artifacts.",
        )
    } else if error.contains("adapter artifact is unavailable") {
        (
            "collection config references a missing pinned adapter artifact",
            "Reinstall the complete Agenturm bundle or restore the pinned adapter artifacts.",
        )
    } else if error.contains("plugin catalog") || error.contains("plugin_catalog") {
        (
            "collection config references an unavailable or invalid plugin catalog",
            "Restore the plugin catalog or regenerate the collection config.",
        )
    } else if error.contains("absolute") || error.contains("relative") {
        (
            "collection config contains an invalid relative path or root",
            "Use absolute paths or paths relative to the config file that resolve to bounded absolute paths.",
        )
    } else if error.contains("follow discovery") {
        (
            "collection config contains an invalid follow discovery selection",
            "Regenerate the config with `agenturm discover --follow` or repair its targets.",
        )
    } else if error.contains("duplicate") {
        (
            "collection config contains duplicate sources or identities",
            "Remove duplicate source IDs, namespaces or source roots from the collection config.",
        )
    } else {
        (
            "collection config did not pass validation",
            "Repair the collection config or regenerate it with `agenturm discover --follow`.",
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FileProblem {
    Missing,
    Denied,
    Invalid,
}

fn readable_file_status(path: &Path) -> Result<(), FileProblem> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(FileProblem::Invalid),
        Err(error) if error.kind() == ErrorKind::NotFound => return Err(FileProblem::Missing),
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            return Err(FileProblem::Denied);
        }
        Err(_) => return Err(FileProblem::Invalid),
    }
    match File::open(path) {
        Ok(_) => Ok(()),
        Err(error) => Err(file_problem(&error)),
    }
}

fn file_problem(error: &std::io::Error) -> FileProblem {
    match error.kind() {
        ErrorKind::NotFound => FileProblem::Missing,
        ErrorKind::PermissionDenied => FileProblem::Denied,
        _ => FileProblem::Invalid,
    }
}

fn classify_open_error(
    error: &std::io::Error,
    label: &str,
) -> (DoctorStatus, String, &'static str) {
    match error.kind() {
        ErrorKind::NotFound => (
            DoctorStatus::Missing,
            format!("{label} is missing"),
            "Provide the existing file or regenerate it.",
        ),
        ErrorKind::PermissionDenied => (
            DoctorStatus::Denied,
            format!("{label} is not readable"),
            "Restore read permission on the file or directory.",
        ),
        _ => (
            DoctorStatus::Invalid,
            format!("{label} could not be inspected"),
            "Check the path and its filesystem permissions.",
        ),
    }
}

struct CatalogInspection {
    check: DoctorCheck,
    catalog: Option<BTreeMap<String, crate::ValidatedAdapter>>,
}

fn inspect_catalog(config: &ConfigInspection, bundle_catalog: Option<&Path>) -> CatalogInspection {
    let path = if let Some(parsed) = &config.parsed {
        match parsed.version {
            1 => {
                return CatalogInspection {
                    check: check(
                        "plugin_catalog",
                        DoctorStatus::Unsupported,
                        "version 1 collection config uses direct adapter paths; no plugin catalog is configured",
                        None,
                        false,
                    ),
                    catalog: None,
                };
            }
            2 => match &parsed.plugin_catalog {
                Some(value) => Some(resolve_config_path(config.base.as_deref(), value)),
                None => {
                    return CatalogInspection {
                        check: check(
                            "plugin_catalog",
                            DoctorStatus::Invalid,
                            "collection config does not declare a plugin catalog",
                            Some(
                                "Set plugin_catalog to the bundled catalog or regenerate the config with `agenturm discover --follow`.",
                            ),
                            true,
                        ),
                        catalog: None,
                    };
                }
            },
            _ => {
                return CatalogInspection {
                    check: check(
                        "plugin_catalog",
                        DoctorStatus::Invalid,
                        "collection config version does not define a plugin catalog",
                        Some("Use collection config version 2 with a plugin catalog."),
                        true,
                    ),
                    catalog: None,
                };
            }
        }
    } else {
        bundle_catalog.map(Path::to_path_buf)
    };
    let Some(path) = path else {
        return CatalogInspection {
            check: check(
                "plugin_catalog",
                DoctorStatus::Missing,
                "bundled plugin catalog location cannot be resolved",
                Some("Run doctor from the installed Agenturm bundle."),
                true,
            ),
            catalog: None,
        };
    };
    if let Err(problem) = readable_file_status(&path) {
        let (status, detail, action) = match problem {
            FileProblem::Missing => (
                DoctorStatus::Missing,
                "plugin catalog is missing",
                "Install the complete Agenturm bundle or point the collection config at a valid plugin catalog.",
            ),
            FileProblem::Denied => (
                DoctorStatus::Denied,
                "plugin catalog is not readable",
                "Restore read permission on the plugin catalog or reinstall the bundle.",
            ),
            FileProblem::Invalid => (
                DoctorStatus::Invalid,
                "plugin catalog path is not a regular file",
                "Install the complete Agenturm bundle or point the collection config at its catalog file.",
            ),
        };
        return CatalogInspection {
            check: check("plugin_catalog", status, detail, Some(action), true),
            catalog: None,
        };
    }
    let catalog = match crate::load_adapter_catalog(&path) {
        Ok(catalog) => catalog,
        Err(error) => {
            let (detail, action) = classify_catalog_error(&error);
            return CatalogInspection {
                check: check(
                    "plugin_catalog",
                    DoctorStatus::Invalid,
                    detail,
                    Some(action),
                    true,
                ),
                catalog: None,
            };
        }
    };
    let mut namespaces = BTreeSet::new();
    let mut discovery_capable = 0usize;
    for adapter in catalog.values() {
        if let Some(registration) = &adapter.discovery {
            discovery_capable += 1;
            if !namespaces.insert(registration.namespace.as_str()) {
                return CatalogInspection {
                    check: check(
                        "plugin_catalog",
                        DoctorStatus::Invalid,
                        "plugin catalog contains duplicate discovery namespaces",
                        Some(
                            "Remove duplicate provider discovery declarations from the plugin catalog.",
                        ),
                        true,
                    ),
                    catalog: None,
                };
            }
        }
    }
    CatalogInspection {
        check: check(
            "plugin_catalog",
            DoctorStatus::Available,
            format!(
                "plugin catalog is valid; {} plugin(s) registered, {} discovery-capable",
                catalog.len(),
                discovery_capable
            ),
            None,
            false,
        ),
        catalog: Some(catalog),
    }
}

fn classify_catalog_error(error: &str) -> (String, &'static str) {
    if let Some(plugin) = error.strip_prefix("adapter artifact hash mismatch for ") {
        (
            format!(
                "pinned adapter artifact does not match for plugin {}",
                safe_identifier(plugin)
            ),
            "Reinstall the matching adapter artifact or repair the plugin catalog pin.",
        )
    } else if let Some(plugin) = error.strip_prefix("adapter artifact is unavailable for ") {
        (
            format!(
                "pinned adapter artifact is missing for plugin {}",
                safe_identifier(plugin)
            ),
            "Reinstall the complete Agenturm bundle or restore the pinned adapter artifacts.",
        )
    } else if error.contains("invalid JSON") {
        (
            "plugin catalog is not valid JSON".into(),
            "Reinstall the bundled plugin catalog or repair the collection configuration catalog.",
        )
    } else if error.contains("exceeds") {
        (
            "plugin catalog exceeds the 64 KiB limit".into(),
            "Reinstall the bundled plugin catalog or point the config at the catalog shipped with Agenturm.",
        )
    } else if error.contains("invalid adapter discovery registration") {
        (
            "plugin catalog contains an invalid discovery registration".into(),
            "Repair the provider discovery declaration in the plugin catalog.",
        )
    } else if error.contains("invalid SHA-256") {
        (
            "plugin catalog contains an invalid SHA-256 pin".into(),
            "Reinstall the bundle or repair the invalid plugin catalog pin.",
        )
    } else if error.contains("unsupported observation format") {
        (
            "plugin catalog contains an unsupported observation format".into(),
            "Use the catalog shipped with this Agenturm version.",
        )
    } else if error.contains("duplicate plugin IDs") {
        (
            "plugin catalog contains duplicate plugin IDs".into(),
            "Remove duplicate plugin entries from the plugin catalog.",
        )
    } else if error.contains("unsupported or empty") {
        (
            "plugin catalog has an unsupported version or is empty".into(),
            "Reinstall the bundled plugin catalog.",
        )
    } else {
        (
            "plugin catalog validation failed".into(),
            "Reinstall the bundled plugin catalog and pinned adapter artifacts.",
        )
    }
}

fn inspect_plugin_host(config: &ConfigInspection, bundle_host: Option<&Path>) -> DoctorCheck {
    let path = match config.parsed.as_ref() {
        Some(parsed) if !parsed.plugin_host.as_os_str().is_empty() => Some(resolve_config_path(
            config.base.as_deref(),
            &parsed.plugin_host,
        )),
        _ => bundle_host.map(Path::to_path_buf),
    };
    let Some(path) = path else {
        return check(
            "plugin_host",
            DoctorStatus::Missing,
            "plugin host location cannot be resolved",
            Some("Run doctor from the installed Agenturm bundle."),
            true,
        );
    };
    if let Err(problem) = readable_file_status(&path) {
        let (status, detail, action) = match problem {
            FileProblem::Missing => (
                DoctorStatus::Missing,
                "plugin host is missing",
                "Install the complete Agenturm bundle or regenerate the config with the bundled plugin host.",
            ),
            FileProblem::Denied => (
                DoctorStatus::Denied,
                "plugin host is not readable",
                "Restore read permission on the plugin host or reinstall the bundle.",
            ),
            FileProblem::Invalid => (
                DoctorStatus::Invalid,
                "plugin host path is not a regular file",
                "Reinstall the complete Agenturm bundle or fix the configured plugin host path.",
            ),
        };
        return check("plugin_host", status, detail, Some(action), true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = fs::metadata(&path)
            && metadata.permissions().mode() & 0o111 == 0
        {
            return check(
                "plugin_host",
                DoctorStatus::Denied,
                "plugin host is not executable",
                Some("Restore execute permission on the plugin host or reinstall the bundle."),
                true,
            );
        }
    }
    check(
        "plugin_host",
        DoctorStatus::Available,
        "plugin host is present and executable",
        None,
        false,
    )
}

#[derive(Clone, Debug)]
struct ProviderCandidate {
    namespace: String,
    plugin_id: String,
    root: PathBuf,
    shape: Option<SourceShape>,
    check_id: String,
}

enum ProviderItem {
    Resolved(ProviderCandidate),
    Failure {
        namespace: String,
        failure: RootFailure,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RootFailure {
    InvalidRegistration,
    MissingHome,
    RelativeHome,
    RelativeOverride,
    TooLong,
}

fn resolve_provider_root(
    registration: &DiscoveryRegistration,
    get_env: &dyn Fn(&str) -> Option<OsString>,
) -> Result<PathBuf, RootFailure> {
    if registration.validate().is_err() {
        return Err(RootFailure::InvalidRegistration);
    }
    let root = if let Some(value) = registration
        .root_env
        .as_deref()
        .and_then(get_env)
        .filter(|value| !value.is_empty())
    {
        let base = PathBuf::from(value);
        if !base.is_absolute() {
            return Err(RootFailure::RelativeOverride);
        }
        join_suffix(base, &registration.env_suffix)
    } else if let Some(value) = registration
        .fallback_base_env
        .as_deref()
        .and_then(get_env)
        .filter(|value| !value.is_empty())
    {
        let base = PathBuf::from(value);
        if !base.is_absolute() {
            return Err(RootFailure::RelativeOverride);
        }
        join_suffix(base, &registration.fallback_suffix)
    } else {
        let home = get_env("HOME")
            .filter(|value| !value.is_empty())
            .ok_or(RootFailure::MissingHome)?;
        let home = PathBuf::from(home);
        if !home.is_absolute() {
            return Err(RootFailure::RelativeHome);
        }
        let default_root = if cfg!(target_os = "macos") {
            registration
                .macos_default_root
                .as_deref()
                .unwrap_or(&registration.default_root)
        } else {
            &registration.default_root
        };
        home.join(default_root)
    };
    if root.to_string_lossy().len() > 4_096 {
        return Err(RootFailure::TooLong);
    }
    Ok(root)
}

fn join_suffix(base: PathBuf, suffix: &Path) -> PathBuf {
    if suffix.as_os_str().is_empty() {
        base
    } else {
        base.join(suffix)
    }
}

fn provider_root_failure_check(namespace: &str, failure: RootFailure) -> DoctorCheck {
    let id = format!("source.{namespace}");
    match failure {
        RootFailure::RelativeOverride => check(
            id,
            DoctorStatus::Invalid,
            format!("{namespace} discovery override is relative"),
            Some("Set the provider directory override to an absolute path or unset it."),
            true,
        ),
        RootFailure::MissingHome => check(
            id,
            DoctorStatus::Invalid,
            format!("{namespace} discovery root cannot be resolved because HOME is not set"),
            Some("Set an absolute HOME before running Agenturm."),
            true,
        ),
        RootFailure::RelativeHome => check(
            id,
            DoctorStatus::Invalid,
            format!("{namespace} discovery root cannot be resolved because HOME is not absolute"),
            Some("Set HOME to an absolute directory before running Agenturm."),
            true,
        ),
        RootFailure::InvalidRegistration => check(
            id,
            DoctorStatus::Invalid,
            format!("{namespace} discovery registration is invalid"),
            Some("Repair the provider discovery declaration in the plugin catalog."),
            true,
        ),
        RootFailure::TooLong => check(
            id,
            DoctorStatus::Invalid,
            format!("{namespace} discovery root exceeds the path limit"),
            Some("Use a shorter HOME or provider directory override."),
            true,
        ),
    }
}

fn target_selection(candidate: &ProviderCandidate) -> Option<FollowDiscovery> {
    let shape = candidate.shape?;
    let target = FollowTarget {
        namespace: candidate.namespace.clone(),
        plugin_id: candidate.plugin_id.clone(),
        root: candidate.root.clone(),
        shape,
    };
    let value = serde_json::json!({
        "targets": [target],
        "sessions_per_harness": discovery::DEFAULT_SESSIONS_PER_HARNESS,
    });
    serde_json::from_value(value).ok()
}

fn selection_for_candidates(candidates: &[ProviderCandidate]) -> Option<FollowDiscovery> {
    let mut targets = Vec::new();
    for candidate in candidates {
        let shape = candidate.shape?;
        targets.push(FollowTarget {
            namespace: candidate.namespace.clone(),
            plugin_id: candidate.plugin_id.clone(),
            root: candidate.root.clone(),
            shape,
        });
    }
    if targets.is_empty() {
        return None;
    }
    serde_json::from_value(serde_json::json!({
        "targets": targets,
        "sessions_per_harness": discovery::DEFAULT_SESSIONS_PER_HARNESS,
    }))
    .ok()
}

fn descriptor_for_plugin(
    catalog: Option<&BTreeMap<String, crate::ValidatedAdapter>>,
    plugin_id: &str,
) -> Option<(String, SourceShape)> {
    let registration = catalog?.get(plugin_id)?.discovery.as_ref()?;
    Some((registration.namespace.clone(), registration.shape))
}

fn inspect_provider(candidate: &ProviderCandidate) -> DoctorCheck {
    let namespace = &candidate.namespace;
    let path = &candidate.root;
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return if candidate.shape == Some(SourceShape::SqliteFile) {
                check(
                    candidate.check_id.clone(),
                    DoctorStatus::Missing,
                    format!("{namespace} database is missing"),
                    Some(
                        "Start the provider or set its documented database override if records live elsewhere.",
                    ),
                    false,
                )
            } else {
                check(
                    candidate.check_id.clone(),
                    DoctorStatus::Missing,
                    format!("{namespace} source directory is missing"),
                    Some(
                        "Start the provider or set its documented directory override if records live elsewhere.",
                    ),
                    false,
                )
            };
        }
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            return check(
                candidate.check_id.clone(),
                DoctorStatus::Denied,
                format!("{namespace} source is not readable"),
                Some(
                    "Grant read permission to the source location or run Agenturm as the same user as the provider.",
                ),
                true,
            );
        }
        Err(_) => {
            return check(
                candidate.check_id.clone(),
                DoctorStatus::Invalid,
                format!("{namespace} source location could not be inspected"),
                Some("Check the source location and its filesystem permissions."),
                true,
            );
        }
    };
    match candidate.shape {
        Some(SourceShape::SqliteFile) => {
            if !metadata.is_file() {
                return check(
                    candidate.check_id.clone(),
                    DoctorStatus::Invalid,
                    format!("{namespace} database path is not a regular file"),
                    Some("Point the provider override at its SQLite database file."),
                    true,
                );
            }
            if let Err(error) = File::open(path) {
                return match file_problem(&error) {
                    FileProblem::Missing => check(
                        candidate.check_id.clone(),
                        DoctorStatus::Missing,
                        format!("{namespace} database is missing"),
                        Some(
                            "Start the provider or set its documented database override if records live elsewhere.",
                        ),
                        false,
                    ),
                    FileProblem::Denied => check(
                        candidate.check_id.clone(),
                        DoctorStatus::Denied,
                        format!("{namespace} database is not readable"),
                        Some(
                            "Grant read permission to the provider database or run Agenturm as the same user as the provider.",
                        ),
                        true,
                    ),
                    FileProblem::Invalid => check(
                        candidate.check_id.clone(),
                        DoctorStatus::Invalid,
                        format!("{namespace} database could not be inspected"),
                        Some("Check the provider database path and its filesystem permissions."),
                        true,
                    ),
                };
            }
            bounded_discovery_check(candidate)
        }
        Some(SourceShape::JsonlTree | SourceShape::CodexJsonlTree | SourceShape::KiroJsonlTree) => {
            if !metadata.is_dir() {
                return check(
                    candidate.check_id.clone(),
                    DoctorStatus::Invalid,
                    format!("{namespace} source path is not a directory"),
                    Some("Point the provider directory override at its session directory."),
                    true,
                );
            }
            match fs::read_dir(path) {
                Ok(_) => bounded_discovery_check(candidate),
                Err(error) if error.kind() == ErrorKind::PermissionDenied => check(
                    candidate.check_id.clone(),
                    DoctorStatus::Denied,
                    format!("{namespace} source directory is not readable"),
                    Some(
                        "Grant read permission to the source directory or run Agenturm as the same user as the provider.",
                    ),
                    true,
                ),
                Err(error) if error.kind() == ErrorKind::NotFound => check(
                    candidate.check_id.clone(),
                    DoctorStatus::Missing,
                    format!("{namespace} source directory is missing"),
                    Some(
                        "Start the provider or set its documented directory override if records live elsewhere.",
                    ),
                    false,
                ),
                Err(_) => check(
                    candidate.check_id.clone(),
                    DoctorStatus::Invalid,
                    format!("{namespace} source directory could not be inspected"),
                    Some("Check the source directory and its filesystem permissions."),
                    true,
                ),
            }
        }
        None => {
            if metadata.is_dir() {
                match fs::read_dir(path) {
                    Ok(_) => check(
                        candidate.check_id.clone(),
                        DoctorStatus::Available,
                        format!("{namespace} source directory is readable"),
                        None,
                        false,
                    ),
                    Err(error) if error.kind() == ErrorKind::PermissionDenied => check(
                        candidate.check_id.clone(),
                        DoctorStatus::Denied,
                        format!("{namespace} source directory is not readable"),
                        Some(
                            "Grant read permission to the source directory or run Agenturm as the same user as the provider.",
                        ),
                        true,
                    ),
                    Err(_) => check(
                        candidate.check_id.clone(),
                        DoctorStatus::Invalid,
                        format!("{namespace} source directory could not be inspected"),
                        Some("Check the source directory and its filesystem permissions."),
                        true,
                    ),
                }
            } else if metadata.is_file() {
                match File::open(path) {
                    Ok(_) => check(
                        candidate.check_id.clone(),
                        DoctorStatus::Available,
                        format!("{namespace} configured source is readable"),
                        None,
                        false,
                    ),
                    Err(error) if error.kind() == ErrorKind::PermissionDenied => check(
                        candidate.check_id.clone(),
                        DoctorStatus::Denied,
                        format!("{namespace} configured source is not readable"),
                        Some(
                            "Grant read permission to the configured source or run Agenturm as the same user as the provider.",
                        ),
                        true,
                    ),
                    Err(_) => check(
                        candidate.check_id.clone(),
                        DoctorStatus::Invalid,
                        format!("{namespace} configured source could not be inspected"),
                        Some("Check the configured source path and its filesystem permissions."),
                        true,
                    ),
                }
            } else {
                check(
                    candidate.check_id.clone(),
                    DoctorStatus::Invalid,
                    format!("{namespace} configured source is not a regular file or directory"),
                    Some(
                        "Point the collection config at a provider session directory or SQLite database.",
                    ),
                    true,
                )
            }
        }
    }
}

fn bounded_discovery_check(candidate: &ProviderCandidate) -> DoctorCheck {
    let namespace = &candidate.namespace;
    let Some(selection) = target_selection(candidate) else {
        return check(
            candidate.check_id.clone(),
            DoctorStatus::Available,
            format!("{namespace} source is readable"),
            None,
            false,
        );
    };
    match selection.sources() {
        Ok(sources) if sources.is_empty() => check(
            candidate.check_id.clone(),
            DoctorStatus::Available,
            format!("{namespace} source is readable; 0 eligible sessions discovered"),
            Some(
                "Start a provider session or verify the provider stores records in this location; records older than 48 hours are outside live discovery.",
            ),
            false,
        ),
        Ok(sources) => check(
            candidate.check_id.clone(),
            DoctorStatus::Available,
            format!(
                "{namespace} source is readable; {} eligible session(s) discovered",
                sources.len()
            ),
            None,
            false,
        ),
        Err(_) => check(
            candidate.check_id.clone(),
            DoctorStatus::Invalid,
            format!("{namespace} bounded discovery scan failed"),
            Some("Check the source location contents and filesystem permissions."),
            true,
        ),
    }
}

enum Authority {
    Follow(FollowDiscovery),
    Explicit(BTreeSet<String>),
    None,
}

fn inspect_sources(
    selection: &ConfigSelection,
    config: &ConfigInspection,
    catalog: Option<&BTreeMap<String, crate::ValidatedAdapter>>,
    get_env: &dyn Fn(&str) -> Option<OsString>,
) -> (Vec<DoctorCheck>, Authority) {
    if let Some(validated) = &config.validated {
        if let Some(follow) = &validated.follow {
            let mut candidates = Vec::new();
            if !follow.selection.targets.is_empty() {
                for target in &follow.selection.targets {
                    candidates.push(ProviderCandidate {
                        namespace: target.namespace.clone(),
                        plugin_id: target.plugin_id.clone(),
                        root: target.root.clone(),
                        shape: Some(target.shape),
                        check_id: format!("source.{}", target.namespace),
                    });
                }
            } else {
                for (plugin_id, root) in follow.selection.plugins().zip(follow.selection.roots()) {
                    let descriptor = descriptor_for_plugin(catalog, &plugin_id);
                    let namespace = descriptor
                        .as_ref()
                        .map(|(namespace, _)| namespace.clone())
                        .unwrap_or_else(|| safe_identifier(&plugin_id));
                    candidates.push(ProviderCandidate {
                        namespace: namespace.clone(),
                        plugin_id: plugin_id.clone(),
                        root: root.to_path_buf(),
                        shape: descriptor.map(|(_, shape)| shape),
                        check_id: format!("source.{namespace}"),
                    });
                }
            }
            candidates.sort_by(|left, right| {
                left.check_id
                    .cmp(&right.check_id)
                    .then(left.plugin_id.cmp(&right.plugin_id))
                    .then(left.root.cmp(&right.root))
            });
            let checks = candidates.iter().map(inspect_provider).collect();
            return (checks, Authority::Follow(follow.selection.clone()));
        }
        if !validated.sources.is_empty() {
            let mut candidates = validated
                .sources
                .iter()
                .map(|source| {
                    let descriptor = descriptor_for_plugin(catalog, &source.plugin_id);
                    let namespace = descriptor
                        .as_ref()
                        .map(|(namespace, _)| namespace.clone())
                        .unwrap_or_else(|| safe_identifier(&source.plugin_id));
                    ProviderCandidate {
                        namespace,
                        plugin_id: source.plugin_id.clone(),
                        root: source.source_root.clone(),
                        shape: descriptor.map(|(_, shape)| shape),
                        check_id: format!("source.{}", safe_identifier(&source.source_id)),
                    }
                })
                .collect::<Vec<_>>();
            candidates.sort_by(|left, right| left.check_id.cmp(&right.check_id));
            let checks = candidates.iter().map(inspect_provider).collect();
            let allowed = validated
                .sources
                .iter()
                .map(|source| source.source_id.clone())
                .collect();
            return (checks, Authority::Explicit(allowed));
        }
        return (Vec::new(), Authority::None);
    }
    if params_are_unconfigured_bundled(selection, config)
        && let Some(catalog) = catalog
    {
        let mut items = Vec::new();
        for (plugin_id, adapter) in catalog {
            let Some(registration) = &adapter.discovery else {
                continue;
            };
            let namespace = registration.namespace.clone();
            match resolve_provider_root(registration, get_env) {
                Ok(root) => items.push(ProviderItem::Resolved(ProviderCandidate {
                    namespace,
                    plugin_id: plugin_id.clone(),
                    root,
                    shape: Some(registration.shape),
                    check_id: String::new(),
                })),
                Err(failure) => items.push(ProviderItem::Failure { namespace, failure }),
            }
        }
        items.sort_by(|left, right| provider_namespace(left).cmp(provider_namespace(right)));
        let mut checks = Vec::new();
        let mut resolved = Vec::new();
        for item in items {
            match item {
                ProviderItem::Failure { namespace, failure } => {
                    checks.push(provider_root_failure_check(&namespace, failure));
                }
                ProviderItem::Resolved(mut candidate) => {
                    candidate.check_id = format!("source.{}", candidate.namespace);
                    checks.push(inspect_provider(&candidate));
                    resolved.push(candidate);
                }
            }
        }
        let authority = selection_for_candidates(&resolved)
            .map(Authority::Follow)
            .unwrap_or(Authority::None);
        return (checks, authority);
    }
    (Vec::new(), Authority::None)
}

fn provider_namespace(item: &ProviderItem) -> &str {
    match item {
        ProviderItem::Resolved(candidate) => &candidate.namespace,
        ProviderItem::Failure { namespace, .. } => namespace,
    }
}

fn params_are_unconfigured_bundled(selection: &ConfigSelection, config: &ConfigInspection) -> bool {
    matches!(selection, ConfigSelection::Bundled)
        && config.validated.is_none()
        && config.parsed.is_none()
}

enum HistoryInspection {
    Available {
        store: DoctorCheck,
        sessions: DoctorCheck,
        sources: Vec<String>,
    },
    Unavailable {
        store: DoctorCheck,
        sessions: DoctorCheck,
        recorded: DoctorCheck,
    },
}

fn inspect_history(
    db: Option<&Path>,
    state_directory: Result<&PathBuf, &String>,
) -> HistoryInspection {
    let path = match db {
        Some(path) => path.to_path_buf(),
        None => match state_directory {
            Ok(directory) => directory.join("history.sqlite"),
            Err(_) => {
                let detail = "metadata store location cannot be resolved; set an absolute HOME or XDG_STATE_HOME";
                let action = Some("Set an absolute HOME or XDG_STATE_HOME, or pass --db <path>.");
                return HistoryInspection::Unavailable {
                    store: check("history_store", DoctorStatus::Invalid, detail, action, true),
                    sessions: check(
                        "history_sessions",
                        DoctorStatus::Invalid,
                        "metadata store location cannot be resolved",
                        action,
                        true,
                    ),
                    recorded: check(
                        "recorded_sources",
                        DoctorStatus::Invalid,
                        "recorded sources cannot be checked without a metadata store location",
                        action,
                        true,
                    ),
                };
            }
        },
    };
    let metadata = match fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let detail = "metadata store is missing";
            let action =
                Some("Start the cockpit or collector to create local history when you are ready.");
            return HistoryInspection::Unavailable {
                store: check(
                    "history_store",
                    DoctorStatus::Missing,
                    detail,
                    action,
                    false,
                ),
                sessions: check(
                    "history_sessions",
                    DoctorStatus::Missing,
                    "metadata store is missing; sessions cannot be counted yet",
                    action,
                    false,
                ),
                recorded: check(
                    "recorded_sources",
                    DoctorStatus::Missing,
                    "no metadata store is available to check recorded source authorization",
                    None,
                    false,
                ),
            };
        }
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            return history_denied();
        }
        Err(_) => return history_invalid("metadata store could not be inspected"),
    };
    if !metadata.is_file() {
        return history_invalid("metadata store path is not a regular file");
    }
    if let Err(error) = File::open(&path) {
        return match file_problem(&error) {
            FileProblem::Missing => {
                let action = Some(
                    "Start the cockpit or collector to create local history when you are ready.",
                );
                HistoryInspection::Unavailable {
                    store: check(
                        "history_store",
                        DoctorStatus::Missing,
                        "metadata store is missing",
                        action,
                        false,
                    ),
                    sessions: check(
                        "history_sessions",
                        DoctorStatus::Missing,
                        "metadata store is missing; sessions cannot be counted yet",
                        action,
                        false,
                    ),
                    recorded: check(
                        "recorded_sources",
                        DoctorStatus::Missing,
                        "no metadata store is available to check recorded source authorization",
                        None,
                        false,
                    ),
                }
            }
            FileProblem::Denied => history_denied(),
            FileProblem::Invalid => history_invalid("metadata store could not be read"),
        };
    }
    match inspect_history_metadata(&path) {
        Ok((version, count, capped, sources)) => {
            let store = check(
                "history_store",
                DoctorStatus::Available,
                format!("metadata store is readable (schema version {version})"),
                None,
                false,
            );
            let sessions = if count == 0 {
                check(
                    "history_sessions",
                    DoctorStatus::Available,
                    "metadata store is readable; 0 sessions recorded",
                    Some(
                        "Collect a provider session or open a supported provider session to create history.",
                    ),
                    false,
                )
            } else if capped {
                check(
                    "history_sessions",
                    DoctorStatus::Available,
                    format!(
                        "metadata store is readable; more than {MAX_METADATA_ROWS} sessions recorded"
                    ),
                    None,
                    false,
                )
            } else {
                check(
                    "history_sessions",
                    DoctorStatus::Available,
                    format!("metadata store is readable; {count} session(s) recorded"),
                    None,
                    false,
                )
            };
            HistoryInspection::Available {
                store,
                sessions,
                sources,
            }
        }
        Err(HistoryReadError::Busy) => HistoryInspection::Unavailable {
            store: check(
                "history_store",
                DoctorStatus::Denied,
                "metadata store is locked by another process",
                Some("Wait for the active collector to finish its write or retry."),
                true,
            ),
            sessions: check(
                "history_sessions",
                DoctorStatus::Denied,
                "session metadata cannot be read while the metadata store is locked",
                Some("Wait for the active collector to finish its write or retry."),
                true,
            ),
            recorded: check(
                "recorded_sources",
                DoctorStatus::Denied,
                "recorded source authorization cannot be checked while the metadata store is locked",
                Some("Wait for the active collector to finish its write or retry."),
                true,
            ),
        },
        Err(HistoryReadError::Invalid) => {
            history_invalid("metadata store is not a recognized Agenturm history database")
        }
    }
}

fn history_denied() -> HistoryInspection {
    let action = Some("Check read permission on the metadata store and its directory.");
    HistoryInspection::Unavailable {
        store: check(
            "history_store",
            DoctorStatus::Denied,
            "metadata store is not readable",
            action,
            true,
        ),
        sessions: check(
            "history_sessions",
            DoctorStatus::Denied,
            "session metadata cannot be read because the metadata store is not readable",
            action,
            true,
        ),
        recorded: check(
            "recorded_sources",
            DoctorStatus::Denied,
            "recorded source authorization cannot be checked because the metadata store is not readable",
            action,
            true,
        ),
    }
}

fn history_invalid(detail: &str) -> HistoryInspection {
    let action =
        Some("Point --db at a valid Agenturm history database or restore a compatible backup.");
    HistoryInspection::Unavailable {
        store: check("history_store", DoctorStatus::Invalid, detail, action, true),
        sessions: check(
            "history_sessions",
            DoctorStatus::Invalid,
            "session metadata cannot be read from this metadata store",
            action,
            true,
        ),
        recorded: check(
            "recorded_sources",
            DoctorStatus::Invalid,
            "recorded source authorization cannot be checked without a readable metadata store",
            action,
            true,
        ),
    }
}

enum HistoryReadError {
    Busy,
    Invalid,
}

fn inspect_history_metadata(
    path: &Path,
) -> Result<(i64, usize, bool, Vec<String>), HistoryReadError> {
    let wal = sidecar_path(path, "-wal");
    let shm = sidecar_path(path, "-shm");
    let wal_exists = fs::symlink_metadata(&wal).is_ok();
    let shm_exists = fs::symlink_metadata(&shm).is_ok();
    let query = if wal_exists && shm_exists {
        "mode=ro&readonly_shm=1"
    } else {
        "mode=ro&immutable=1"
    };
    let uri = sqlite_uri(path, query);
    let connection = rusqlite::Connection::open_with_flags(
        &uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_URI
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(classify_history_error)?;
    let _ = connection.busy_timeout(Duration::from_millis(250));
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(classify_history_error)?;
    if version < MIN_STORE_SCHEMA {
        return Err(HistoryReadError::Invalid);
    }
    let format = connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = 'format'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten();
    if format
        .as_deref()
        .is_none_or(|format| !format.starts_with(STORE_FORMAT_PREFIX))
    {
        return Err(HistoryReadError::Invalid);
    }
    let table_exists = |name: &str| -> Result<bool, HistoryReadError> {
        connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
                [name],
                |row| row.get(0),
            )
            .map_err(classify_history_error)
    };
    let summaries = table_exists("agenturm_session_summaries")?;
    let observations = table_exists("agenturm_observations")?;
    if !summaries && !observations {
        return Err(HistoryReadError::Invalid);
    }
    let summary_count = if summaries {
        connection
            .query_row(
                "SELECT COUNT(*) FROM (SELECT 1 FROM agenturm_session_summaries LIMIT 257)",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(classify_history_error)? as usize
    } else {
        0
    };
    let (count, sources) = if summary_count > 0 {
        let mut statement = connection
            .prepare("SELECT DISTINCT source_id FROM agenturm_session_summaries ORDER BY source_id LIMIT 257")
            .map_err(classify_history_error)?;
        let sources = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(classify_history_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(classify_history_error)?;
        (summary_count, sources)
    } else if observations {
        let count = connection
            .query_row(
                "SELECT COUNT(*) FROM (SELECT DISTINCT source_id, session_id FROM agenturm_observations WHERE session_id IS NOT NULL LIMIT 257)",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(classify_history_error)? as usize;
        let mut statement = connection
            .prepare("SELECT DISTINCT source_id FROM agenturm_observations WHERE session_id IS NOT NULL ORDER BY source_id LIMIT 257")
            .map_err(classify_history_error)?;
        let sources = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(classify_history_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(classify_history_error)?;
        (count, sources)
    } else {
        (0, Vec::new())
    };
    let capped = count > MAX_METADATA_ROWS;
    Ok((version, count, capped, sources))
}

fn classify_history_error(error: rusqlite::Error) -> HistoryReadError {
    if let rusqlite::Error::SqliteFailure(failure, _) = &error
        && matches!(
            failure.code,
            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
        )
    {
        return HistoryReadError::Busy;
    }
    HistoryReadError::Invalid
}

fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

fn sqlite_uri(path: &Path, query: &str) -> String {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let bytes = absolute.as_os_str().as_encoded_bytes();
    let mut uri = String::from("file:");
    for byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            uri.push(*byte as char);
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri.push('?');
    uri.push_str(query);
    uri
}

fn recorded_sources_check(sources: &[String], authority: Authority) -> DoctorCheck {
    let wanted = sources.iter().cloned().collect::<BTreeSet<_>>();
    if wanted.is_empty() {
        return check(
            "recorded_sources",
            DoctorStatus::Available,
            "no recorded session sources to authorize",
            None,
            false,
        );
    }
    let authorized = match authority {
        Authority::Explicit(allowed) => wanted.intersection(&allowed).cloned().collect(),
        Authority::Follow(selection) => match selection.authorize_retained_sources(&wanted) {
            Ok(list) => list
                .into_iter()
                .map(|source| source.source_id)
                .collect::<BTreeSet<_>>(),
            Err(_) => {
                return check(
                    "recorded_sources",
                    DoctorStatus::Denied,
                    "recorded source authorization could not be established",
                    Some("Repair the active collection config or discovery roots, then retry."),
                    true,
                );
            }
        },
        Authority::None => BTreeSet::new(),
    };
    let unauthorized = wanted.difference(&authorized).cloned().collect::<Vec<_>>();
    if unauthorized.is_empty() {
        return check(
            "recorded_sources",
            DoctorStatus::Available,
            format!(
                "{} recorded source(s) authorized by active configuration",
                wanted.len()
            ),
            None,
            false,
        );
    }
    let sample = unauthorized
        .iter()
        .take(4)
        .map(|source| safe_identifier(source))
        .collect::<Vec<_>>()
        .join(", ");
    let detail = if unauthorized.len() <= 4 {
        format!(
            "{} of {} recorded source(s) are not authorized: {sample}",
            unauthorized.len(),
            wanted.len()
        )
    } else {
        format!(
            "{} of {} recorded source(s) are not authorized, including {sample}",
            unauthorized.len(),
            wanted.len()
        )
    };
    check(
        "recorded_sources",
        DoctorStatus::Denied,
        detail,
        Some(
            "Restore the collection config or source root that authorizes these retained sources, then reopen history.",
        ),
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::ObservationStore;
    use agenturm_store::Store;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "agenturm-doctor-{label}-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn env_lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        }
    }

    fn descriptor(name: &str) -> serde_json::Value {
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
            _ => panic!("unknown provider {name}"),
        }
    }

    fn bundle(root: &Path, providers: &[(&str, &str, serde_json::Value)]) -> PathBuf {
        let bundle = root.join("bundle");
        let bin = bundle.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let app = bin.join("agenturm");
        fs::write(&app, b"doctor fixture binary").unwrap();
        fs::set_permissions(&app, fs::Permissions::from_mode(0o755)).unwrap();
        let host = bin.join("agenturm-plugin-host");
        fs::write(&host, b"doctor fixture host").unwrap();
        fs::set_permissions(&host, fs::Permissions::from_mode(0o755)).unwrap();
        let mut plugins = Vec::new();
        for (plugin_id, adapter_name, discovery) in providers {
            let relative = format!("bin/{adapter_name}");
            let adapter = bundle.join(&relative);
            fs::write(&adapter, format!("adapter {adapter_name}")).unwrap();
            let digest = format!("{:x}", Sha256::digest(fs::read(&adapter).unwrap()));
            plugins.push(serde_json::json!({
                "plugin_id": plugin_id,
                "adapter": relative,
                "sha256": digest,
                "protocol": 1,
                "features": ["source-adapter/1", "configured-root/1"],
                "observation_format": "agenturm-observations/1",
                "discovery": discovery,
            }));
        }
        fs::write(
            bundle.join("agenturm-plugins.json"),
            serde_json::to_vec(&serde_json::json!({
                "version": 1,
                "plugins": plugins,
            }))
            .unwrap(),
        )
        .unwrap();
        app
    }

    fn standard_providers() -> Vec<(&'static str, &'static str, serde_json::Value)> {
        vec![
            (
                "example.rust-codex-harness",
                "agenturm-codex-harness",
                descriptor("codex"),
            ),
            (
                "example.rust-pi-harness",
                "agenturm-pi-harness",
                descriptor("pi"),
            ),
            (
                "example.rust-claude-harness",
                "agenturm-claude-harness",
                descriptor("claude"),
            ),
            (
                "example.rust-kiro-harness",
                "agenturm-kiro-harness",
                descriptor("kiro"),
            ),
            (
                "example.rust-opencode-harness",
                "agenturm-opencode-harness",
                descriptor("opencode"),
            ),
        ]
    }

    fn options() -> DoctorOptions {
        DoctorOptions {
            json: false,
            db: None,
            config: None,
        }
    }

    fn status<'a>(report: &'a DoctorReport, id: &str) -> &'a DoctorCheck {
        report
            .checks
            .iter()
            .find(|check| check.id == id)
            .unwrap_or_else(|| panic!("missing check {id}: {:?}", report.checks))
    }

    fn write_session(root: &Path, relative: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "{}\n").unwrap();
    }

    #[test]
    fn good_fixture_reports_available_capabilities_and_no_global_failure_for_missing_optional_provider()
     {
        let scratch = Scratch::new("good");
        let app = bundle(&scratch.0, &standard_providers());
        let home = scratch.0.join("home");
        write_session(&home, ".codex/sessions/2026/11/20/session.jsonl");
        write_session(&home, ".pi/agent/sessions/project/session.jsonl");
        let home_text = home.to_str().unwrap();
        let report = inspect(&options(), &env_lookup(&[("HOME", home_text)]), &app);
        assert_eq!(report.overall, DoctorOverall::Ok, "{:?}", report.checks);
        assert_eq!(report.exit_code, 0);
        assert_eq!(status(&report, "platform").status, DoctorStatus::Available);
        assert_eq!(
            status(&report, "architecture").status,
            DoctorStatus::Available
        );
        assert_eq!(status(&report, "binary").status, DoctorStatus::Available);
        assert_eq!(
            status(&report, "plugin_catalog").status,
            DoctorStatus::Available
        );
        assert_eq!(
            status(&report, "plugin_host").status,
            DoctorStatus::Available
        );
        assert_eq!(status(&report, "config").status, DoctorStatus::Available);
        assert_eq!(
            status(&report, "source.codex").status,
            DoctorStatus::Available
        );
        assert_eq!(status(&report, "source.pi").status, DoctorStatus::Available);
        assert_eq!(
            status(&report, "source.claude").status,
            DoctorStatus::Missing
        );
        assert!(!status(&report, "source.claude").blocking);
        assert_eq!(status(&report, "source.kiro").status, DoctorStatus::Missing);
        assert_eq!(
            status(&report, "history_store").status,
            DoctorStatus::Missing
        );
        assert_eq!(
            status(&report, "history_sessions").status,
            DoctorStatus::Missing
        );
        assert_eq!(
            status(&report, "recorded_sources").status,
            DoctorStatus::Missing
        );
        let json = report.render(true).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["schema_version"], 1);
        assert_eq!(parsed["overall"], "ok");
        assert_eq!(parsed["exit_code"], 0);
        assert!(parsed["checks"].is_array());
        let human = report.render(false).unwrap();
        assert!(human.starts_with("Agenturm doctor: ok\n"));
        assert!(human.contains("[available] source.codex:"));
        assert!(!human.contains(home_text));
        assert!(!human.contains("codex/sessions"));
        assert!(!human.contains("session.jsonl"));
    }

    #[test]
    fn missing_catalog_invalid_pin_and_missing_host_are_distinct_blocking_failures() {
        let scratch = Scratch::new("catalog");
        let app = bundle(&scratch.0, &standard_providers());
        let bundle_root = scratch.0.join("bundle");
        let home = scratch.0.join("home");
        let home_text = home.to_str().unwrap();
        fs::remove_file(bundle_root.join("agenturm-plugins.json")).unwrap();
        let report = inspect(&options(), &env_lookup(&[("HOME", home_text)]), &app);
        assert_eq!(report.overall, DoctorOverall::Attention);
        assert_eq!(report.exit_code, 1);
        let catalog = status(&report, "plugin_catalog");
        assert_eq!(catalog.status, DoctorStatus::Missing);
        assert!(catalog.blocking);
        assert!(!report.render(false).unwrap().contains(home_text));

        let scratch = Scratch::new("pin");
        let app = bundle(&scratch.0, &standard_providers());
        let bundle_root = scratch.0.join("bundle");
        fs::write(bundle_root.join("bin/agenturm-codex-harness"), b"tampered").unwrap();
        let report = inspect(
            &options(),
            &env_lookup(&[("HOME", scratch.0.join("home").to_str().unwrap())]),
            &app,
        );
        let catalog = status(&report, "plugin_catalog");
        assert_eq!(catalog.status, DoctorStatus::Invalid);
        assert!(catalog.blocking);
        assert!(catalog.detail.contains("does not match"));
        assert_eq!(report.exit_code, 1);

        let scratch = Scratch::new("host");
        let app = bundle(&scratch.0, &standard_providers());
        fs::remove_file(scratch.0.join("bundle/bin/agenturm-plugin-host")).unwrap();
        let report = inspect(
            &options(),
            &env_lookup(&[("HOME", scratch.0.join("home").to_str().unwrap())]),
            &app,
        );
        let host = status(&report, "plugin_host");
        assert_eq!(host.status, DoctorStatus::Missing);
        assert!(host.blocking);
        assert_eq!(report.exit_code, 1);
    }

    #[test]
    fn relative_override_and_unreadable_directory_are_explained_without_echoing_values() {
        let scratch = Scratch::new("override");
        let app = bundle(&scratch.0, &standard_providers());
        let home = scratch.0.join("home");
        let private_pi = scratch.0.join("private pi value");
        write_session(&private_pi.join("sessions"), "session.jsonl");
        let home_text = home.to_str().unwrap();
        let pi_text = private_pi.to_str().unwrap();
        let report = inspect(
            &options(),
            &env_lookup(&[
                ("HOME", home_text),
                ("CODEX_HOME", "relative/private-codex"),
                ("PI_CODING_AGENT_DIR", pi_text),
            ]),
            &app,
        );
        let codex = status(&report, "source.codex");
        assert_eq!(codex.status, DoctorStatus::Invalid);
        assert!(codex.blocking);
        assert!(codex.detail.contains("relative"));
        assert!(!codex.detail.contains("private-codex"));
        let pi = status(&report, "source.pi");
        assert_eq!(pi.status, DoctorStatus::Available, "{pi:?}");
        let rendered = report.render(true).unwrap();
        assert!(!rendered.contains("private-codex"));
        assert!(!rendered.contains(pi_text));
        assert!(!rendered.contains("/custom"));
        assert_eq!(report.exit_code, 1);

        let scratch = Scratch::new("denied");
        let app = bundle(&scratch.0, &standard_providers());
        let home = scratch.0.join("home");
        let codex_root = home.join(".codex/sessions");
        fs::create_dir_all(&codex_root).unwrap();
        write_session(&codex_root, "session.jsonl");
        fs::set_permissions(&codex_root, fs::Permissions::from_mode(0o000)).unwrap();
        let report = inspect(
            &options(),
            &env_lookup(&[("HOME", home.to_str().unwrap())]),
            &app,
        );
        fs::set_permissions(&codex_root, fs::Permissions::from_mode(0o700)).unwrap();
        let codex = status(&report, "source.codex");
        assert_eq!(codex.status, DoctorStatus::Denied, "{codex:?}");
        assert!(codex.blocking);
        assert_eq!(report.exit_code, 1);
        assert!(codex.detail.contains("not readable"));
    }

    #[test]
    fn configured_synthetic_provider_is_inspected_through_the_registration_contract() {
        let scratch = Scratch::new("synthetic");
        let discovery = serde_json::json!({
            "namespace": "fixture",
            "root_env": "FIXTURE_DISCOVERY_ROOT",
            "default_root": ".fixture/sessions",
            "env_suffix": "nested sessions",
            "shape": "jsonl_tree"
        });
        let app = bundle(
            &scratch.0,
            &[("fixture.synthetic-harness", "fixture-adapter", discovery)],
        );
        let home = scratch.0.join("home");
        let custom = scratch.0.join("custom fixture root");
        write_session(&custom.join("nested sessions"), "fixture.jsonl");
        let home_text = home.to_str().unwrap();
        let custom_text = custom.to_str().unwrap();
        let report = inspect(
            &options(),
            &env_lookup(&[("HOME", home_text), ("FIXTURE_DISCOVERY_ROOT", custom_text)]),
            &app,
        );
        let source = status(&report, "source.fixture");
        assert_eq!(source.status, DoctorStatus::Available, "{source:?}");
        assert!(source.detail.contains("1 eligible session"));
        assert_eq!(report.overall, DoctorOverall::Ok, "{:?}", report.checks);
        assert!(!report.render(true).unwrap().contains(custom_text));
    }

    #[test]
    fn explicit_follow_config_overrides_environment_and_reports_duplicates_and_missing_roots() {
        let scratch = Scratch::new("config");
        let app = bundle(&scratch.0, &standard_providers());
        let bundle = scratch.0.join("bundle");
        let home = scratch.0.join("home");
        let explicit = scratch.0.join("explicit roots");
        fs::create_dir_all(explicit.join("pi")).unwrap();
        let config = scratch.0.join("sources.json");
        fs::write(
            &config,
            serde_json::to_vec(&serde_json::json!({
                "version": 2,
                "plugin_host": bundle.join("bin/agenturm-plugin-host"),
                "plugin_catalog": bundle.join("agenturm-plugins.json"),
                "follow": {
                    "targets": [
                        {
                            "namespace": "pi",
                            "plugin_id": "example.rust-pi-harness",
                            "root": explicit.join("pi"),
                            "shape": "jsonl_tree"
                        },
                        {
                            "namespace": "codex",
                            "plugin_id": "example.rust-codex-harness",
                            "root": explicit.join("missing codex"),
                            "shape": "codex_jsonl_tree"
                        }
                    ],
                    "sessions_per_harness": 4
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let home_text = home.to_str().unwrap();
        let start = explicit.to_str().unwrap();
        let report = inspect(
            &DoctorOptions {
                json: false,
                db: None,
                config: Some(config.clone()),
            },
            &env_lookup(&[
                ("HOME", home_text),
                ("CODEX_HOME", start),
                ("PI_CODING_AGENT_DIR", start),
            ]),
            &app,
        );
        assert_eq!(status(&report, "config").status, DoctorStatus::Available);
        assert_eq!(status(&report, "source.pi").status, DoctorStatus::Available);
        assert_eq!(
            status(&report, "source.codex").status,
            DoctorStatus::Missing
        );
        assert_eq!(report.exit_code, 0, "{:?}", report.checks);

        let duplicate = serde_json::json!({
            "version": 2,
            "plugin_host": bundle.join("bin/agenturm-plugin-host"),
            "plugin_catalog": bundle.join("agenturm-plugins.json"),
            "follow": {
                "targets": [
                    {
                        "namespace": "pi",
                        "plugin_id": "example.rust-pi-harness",
                        "root": explicit.join("pi"),
                        "shape": "jsonl_tree"
                    },
                    {
                        "namespace": "pi",
                        "plugin_id": "example.rust-pi-harness",
                        "root": explicit.join("pi"),
                        "shape": "jsonl_tree"
                    }
                ],
                "sessions_per_harness": 4
            }
        });
        fs::write(&config, serde_json::to_vec(&duplicate).unwrap()).unwrap();
        let report = inspect(
            &DoctorOptions {
                json: false,
                db: None,
                config: Some(config.clone()),
            },
            &env_lookup(&[("HOME", home_text)]),
            &app,
        );
        assert_eq!(status(&report, "config").status, DoctorStatus::Invalid);
        assert!(status(&report, "config").blocking);
        assert_eq!(report.exit_code, 1);
        assert!(!report.render(false).unwrap().contains(home_text));
    }

    #[test]
    fn isolated_empty_home_reports_missing_optional_providers_without_global_failure() {
        let scratch = Scratch::new("isolated");
        let app = bundle(&scratch.0, &standard_providers());
        let home = scratch.0.join("empty-home");
        fs::create_dir_all(&home).unwrap();
        let report = inspect(
            &options(),
            &env_lookup(&[("HOME", home.to_str().unwrap())]),
            &app,
        );
        assert_eq!(report.overall, DoctorOverall::Ok, "{:?}", report.checks);
        assert_eq!(report.exit_code, 0);
        for namespace in ["claude", "codex", "kiro", "opencode", "pi"] {
            let source = status(&report, &format!("source.{namespace}"));
            assert_eq!(source.status, DoctorStatus::Missing, "{source:?}");
            assert!(!source.blocking);
        }
        assert_eq!(
            status(&report, "history_store").status,
            DoctorStatus::Missing
        );
        assert!(!status(&report, "history_store").blocking);
        assert_eq!(
            status(&report, "plugin_catalog").status,
            DoctorStatus::Available
        );
        assert_eq!(status(&report, "config").status, DoctorStatus::Available);
    }

    #[test]
    fn active_wal_history_is_read_without_creating_or_changing_files() {
        let scratch = Scratch::new("wal");
        let app = bundle(&scratch.0, &standard_providers());
        let home = scratch.0.join("home");
        let db = scratch.0.join("history.sqlite");
        let mut writer = Store::open(&db).unwrap();
        let source = agenturm_kernel::ExtensionId::parse("harness.pi").unwrap();
        writer
            .commit(
                "harness.pi",
                None,
                "cursor-one",
                &[agenturm_kernel::Observation {
                    harness_id: source,
                    event_id: "event-one".into(),
                    revision: 0,
                    identity: agenturm_kernel::ObservationIdentity::session("session-one"),
                    observed_at_unix_ns: 10,
                    kind: agenturm_kernel::ObservationKind::SessionStarted,
                }],
            )
            .unwrap();
        assert!(scratch.0.join("history.sqlite-wal").exists());
        assert!(scratch.0.join("history.sqlite-shm").exists());
        let before = directory_inventory(&scratch.0);
        let report = inspect(
            &DoctorOptions {
                json: false,
                db: Some(db.clone()),
                config: None,
            },
            &env_lookup(&[("HOME", home.to_str().unwrap())]),
            &app,
        );
        assert_eq!(
            status(&report, "history_store").status,
            DoctorStatus::Available,
            "{:?}",
            report.checks
        );
        assert!(
            status(&report, "history_sessions")
                .detail
                .contains("1 session")
        );
        let after = directory_inventory(&scratch.0);
        assert_eq!(
            before.keys().collect::<Vec<_>>(),
            after.keys().collect::<Vec<_>>(),
            "doctor must not create or remove files"
        );
        for (path, entry) in &before {
            if path.ends_with("history.sqlite-shm") {
                // SQLite updates the existing shared-memory read mark for an
                // active WAL reader; the database, WAL and inventory stay intact.
                continue;
            }
            assert_eq!(after.get(path), Some(entry), "{} changed", path.display());
        }
        drop(writer);
    }

    #[test]
    fn history_distinguishes_missing_store_zero_sessions_and_unauthorized_sources() {
        let scratch = Scratch::new("history");
        let app = bundle(&scratch.0, &standard_providers());
        let home = scratch.0.join("home");
        write_session(&home, ".pi/agent/sessions/project/session.jsonl");
        let home_text = home.to_str().unwrap();
        let db = scratch.0.join("history.sqlite");

        let missing = inspect(
            &DoctorOptions {
                json: false,
                db: Some(db.clone()),
                config: None,
            },
            &env_lookup(&[("HOME", home_text)]),
            &app,
        );
        assert_eq!(
            status(&missing, "history_store").status,
            DoctorStatus::Missing
        );
        assert!(!status(&missing, "history_store").blocking);
        assert_eq!(
            status(&missing, "history_sessions").status,
            DoctorStatus::Missing
        );
        assert!(!db.exists());

        let zero = Store::open(&db).unwrap();
        drop(zero);
        let before = directory_inventory(&scratch.0);
        let report = inspect(
            &DoctorOptions {
                json: false,
                db: Some(db.clone()),
                config: None,
            },
            &env_lookup(&[("HOME", home_text)]),
            &app,
        );
        assert_eq!(
            status(&report, "history_store").status,
            DoctorStatus::Available
        );
        let sessions = status(&report, "history_sessions");
        assert_eq!(sessions.status, DoctorStatus::Available);
        assert!(sessions.detail.contains("0 sessions"));
        assert_eq!(
            status(&report, "recorded_sources").status,
            DoctorStatus::Available
        );
        assert_eq!(before, directory_inventory(&scratch.0));

        let mut store = Store::open(&db).unwrap();
        let source = agenturm_kernel::ExtensionId::parse("harness.retained").unwrap();
        store
            .commit(
                "harness.retained",
                None,
                "cursor-one",
                &[agenturm_kernel::Observation {
                    harness_id: source,
                    event_id: "event-one".into(),
                    revision: 0,
                    identity: agenturm_kernel::ObservationIdentity::session("session-one"),
                    observed_at_unix_ns: 10,
                    kind: agenturm_kernel::ObservationKind::SessionStarted,
                }],
            )
            .unwrap();
        drop(store);
        let report = inspect(
            &DoctorOptions {
                json: false,
                db: Some(db.clone()),
                config: None,
            },
            &env_lookup(&[("HOME", home_text)]),
            &app,
        );
        assert_eq!(
            status(&report, "history_sessions").status,
            DoctorStatus::Available
        );
        let recorded = status(&report, "recorded_sources");
        assert_eq!(recorded.status, DoctorStatus::Denied, "{recorded:?}");
        assert!(recorded.detail.contains("harness.retained"));
        assert!(recorded.blocking);
        assert_eq!(report.exit_code, 1);
    }

    #[test]
    fn history_rejects_unrecognized_and_unreadable_stores_and_preserves_inventory() {
        let scratch = Scratch::new("bad-history");
        let app = bundle(&scratch.0, &standard_providers());
        let home = scratch.0.join("home");
        let home_text = home.to_str().unwrap();
        let db = scratch.0.join("not-a-store.sqlite");
        fs::write(&db, b"not a sqlite database").unwrap();
        let original_mode = fs::metadata(&db).unwrap().permissions().mode() & 0o777;
        let before = directory_inventory(&scratch.0);
        let report = inspect(
            &DoctorOptions {
                json: false,
                db: Some(db.clone()),
                config: None,
            },
            &env_lookup(&[("HOME", home_text)]),
            &app,
        );
        assert_eq!(
            status(&report, "history_store").status,
            DoctorStatus::Invalid
        );
        assert!(status(&report, "history_store").blocking);
        assert_eq!(report.exit_code, 1);
        assert_eq!(before, directory_inventory(&scratch.0));

        fs::set_permissions(&db, fs::Permissions::from_mode(0o000)).unwrap();
        let report = inspect(
            &DoctorOptions {
                json: false,
                db: Some(db.clone()),
                config: None,
            },
            &env_lookup(&[("HOME", home_text)]),
            &app,
        );
        fs::set_permissions(&db, fs::Permissions::from_mode(original_mode)).unwrap();
        assert_eq!(
            status(&report, "history_store").status,
            DoctorStatus::Denied
        );
        assert_eq!(report.exit_code, 1);
        assert_eq!(before, directory_inventory(&scratch.0));
    }

    #[test]
    fn prompt_history_capability_matches_supported_platforms_and_keeps_unsupported_message() {
        let supported = prompt_history_capability(true);
        assert_eq!(supported.id, "capability.prompt_history");
        assert_eq!(supported.status, DoctorStatus::Available);
        assert_eq!(
            supported.detail,
            "verified local prompt history is compiled for this platform"
        );
        assert!(supported.action.is_none());
        assert!(!supported.blocking);

        let unsupported = prompt_history_capability(false);
        assert_eq!(unsupported.id, "capability.prompt_history");
        assert_eq!(unsupported.status, DoctorStatus::Unsupported);
        assert_eq!(
            unsupported.detail,
            "verified local prompt history is not compiled for this platform"
        );
        assert!(
            unsupported
                .action
                .as_deref()
                .is_some_and(|action| action.contains("portable verified prompt history"))
        );
        assert!(!unsupported.blocking);

        let checks = capability_checks();
        let current = checks
            .iter()
            .find(|check| check.id == "capability.prompt_history")
            .unwrap();
        let expected =
            prompt_history_capability(cfg!(any(target_os = "linux", target_os = "macos")));
        assert_eq!(current, &expected);
    }

    #[test]
    fn native_names_capability_matches_linux_and_macos_composition() {
        let supported = native_names_capability(true);
        assert_eq!(supported.id, "capability.native_names");
        assert_eq!(supported.status, DoctorStatus::Available);
        assert!(supported.action.is_none());
        let unsupported = native_names_capability(false);
        assert_eq!(unsupported.status, DoctorStatus::Unsupported);
        assert!(
            unsupported
                .action
                .as_deref()
                .is_some_and(|action| action.contains("portable native roster enrichment"))
        );
        let checks = capability_checks();
        let current = checks
            .iter()
            .find(|check| check.id == "capability.native_names")
            .unwrap();
        assert_eq!(
            current,
            &native_names_capability(cfg!(any(target_os = "linux", target_os = "macos")))
        );
    }

    #[test]
    fn managed_service_capability_reports_systemd_launchd_or_unsupported() {
        let linux = managed_service_capability_for("linux");
        assert_eq!(linux.status, DoctorStatus::Available);
        assert!(linux.detail.contains("systemd"));
        assert!(linux.action.is_none());
        let macos = managed_service_capability_for("macos");
        assert_eq!(macos.status, DoctorStatus::Available);
        assert!(macos.detail.contains("launchd"));
        assert!(macos.action.is_none());
        let unsupported = managed_service_capability_for("windows");
        assert_eq!(unsupported.status, DoctorStatus::Unsupported);
        assert!(
            unsupported
                .action
                .as_deref()
                .is_some_and(|action| action.contains("foreground cockpit"))
        );
        let checks = capability_checks();
        let current = checks
            .iter()
            .find(|check| check.id == "capability.managed_service")
            .unwrap();
        assert_eq!(
            current,
            &managed_service_capability_for(std::env::consts::OS)
        );
    }

    #[test]
    fn parser_accepts_json_db_and_config_flags_and_rejects_duplicates() {
        assert_eq!(
            parse(&[
                "--json".into(),
                "--db".into(),
                "history.sqlite".into(),
                "--config".into(),
                "sources.json".into()
            ])
            .unwrap(),
            DoctorOptions {
                json: true,
                db: Some(PathBuf::from("history.sqlite")),
                config: Some(PathBuf::from("sources.json")),
            }
        );
        assert_eq!(
            crate::parse_command(&["doctor".into(), "--json".into()]).unwrap(),
            crate::Command::Doctor(DoctorOptions {
                json: true,
                db: None,
                config: None,
            })
        );
        assert!(crate::render(crate::Command::Help).contains("agenturm doctor"));
        assert!(parse(&["--json".into(), "--json".into()]).is_err());
        assert!(parse(&["--db".into()]).is_err());
        assert!(parse(&["--db".into(), "a".into(), "--db".into(), "b".into()]).is_err());
        assert!(parse(&["--unknown".into()]).is_err());
    }

    fn directory_inventory(root: &Path) -> BTreeMap<PathBuf, (String, u32)> {
        let mut entries = BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(path) = pending.pop() {
            for entry in fs::read_dir(&path).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                let metadata = fs::symlink_metadata(&path).unwrap();
                let relative = path.strip_prefix(root).unwrap().to_path_buf();
                let mode = metadata.permissions().mode();
                if metadata.is_dir() {
                    pending.push(path);
                    entries.insert(relative, (String::new(), mode));
                } else if metadata.is_file() {
                    let mut file = File::open(&path).unwrap();
                    let mut hasher = Sha256::new();
                    let mut buffer = [0u8; 64 * 1024];
                    loop {
                        let read = std::io::Read::read(&mut file, &mut buffer).unwrap();
                        if read == 0 {
                            break;
                        }
                        hasher.update(&buffer[..read]);
                    }
                    entries.insert(relative, (format!("{:x}", hasher.finalize()), mode));
                }
            }
        }
        entries
    }
}
