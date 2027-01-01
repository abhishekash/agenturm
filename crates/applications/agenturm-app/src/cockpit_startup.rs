//! Start or attach to live collection without delaying saved-history reads.

use super::{
    CollectionReport, ConfiguredCollector, Store, discovery, load_collection_config,
    local_collector, native_session_context,
};
use agenturm_store::StoreError;
use agenturm_ui::{WorkCommand, WorkResult};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(super) struct CockpitStartup {
    pub(super) db: PathBuf,
    live: Option<Arc<LiveStartup>>,
    prompt_content: PromptContentCache,
    prompt_store: Mutex<Option<Store>>,
}

/// A validated collection config shared by roster enrichment and prompt
/// reads. Validation pins the adapter artifact hashes once instead of hashing
/// every configured adapter again for each prompt page or reveal.
struct CachedPromptContent {
    config: super::ValidatedCollectionConfig,
    authority: discovery::SourceAuthority,
    watch: Vec<(PathBuf, Option<FileStamp>)>,
}

#[derive(Clone, Eq, PartialEq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    Some(FileStamp {
        len: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

fn prompt_config_watch(
    path: &Path,
    config: &super::ValidatedCollectionConfig,
) -> Vec<(PathBuf, Option<FileStamp>)> {
    let mut watch = vec![(path.to_path_buf(), file_stamp(path))];
    if let Ok(bytes) = fs::read(path)
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes)
        && let Some(catalog) = value.get("plugin_catalog").and_then(|value| value.as_str())
    {
        let catalog = PathBuf::from(catalog);
        let catalog = if catalog.is_absolute() {
            catalog
        } else {
            path.parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .join(catalog)
        };
        watch.push((catalog.clone(), file_stamp(&catalog)));
    }
    for source in &config.sources {
        watch.push((source.adapter.clone(), file_stamp(&source.adapter)));
    }
    watch
}

impl CachedPromptContent {
    fn unchanged(&self, path: &Path) -> bool {
        self.watch == prompt_config_watch(path, &self.config)
    }
}

impl super::content_preview::ContentSourceConfig for CachedPromptContent {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn resolve_content_source(
        &self,
        id: &agenturm_kernel::ExtensionId,
    ) -> Result<agenturm_content::ResolvedSource, String> {
        self.config.content_source(id)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn content_provider_registry(&self) -> agenturm_content::ContentProviderRegistry {
        self.config.content_provider_registry()
    }
}

#[derive(Default)]
struct PromptContentCache {
    loaded: Mutex<Option<(PathBuf, Arc<CachedPromptContent>)>>,
}

impl PromptContentCache {
    fn load(&self, db: &Path) -> Result<Arc<CachedPromptContent>, String> {
        let path = env::var_os("AGENTURM_CONTENT_CONFIG")
            .map_or_else(|| db.with_file_name("sources.json"), PathBuf::from);
        self.load_path(&path)
    }

    fn load_path(&self, path: &Path) -> Result<Arc<CachedPromptContent>, String> {
        let mut loaded = self
            .loaded
            .lock()
            .map_err(|_| "Collection config cache unavailable".to_owned())?;
        if let Some((cached_path, content)) = loaded.as_ref()
            && cached_path == path
            && content.unchanged(path)
        {
            return Ok(Arc::clone(content));
        }
        *loaded = None;
        let config = super::load_collection_config_mode(path, false)?;
        let watch = prompt_config_watch(path, &config);
        let authority = native_session_context::authority_from_config(&config);
        let content = Arc::new(CachedPromptContent {
            config,
            authority,
            watch,
        });
        *loaded = Some((path.to_path_buf(), Arc::clone(&content)));
        Ok(content)
    }
}

struct LiveStartup {
    stop: Arc<AtomicBool>,
    status: Mutex<StartupStatus>,
    config_ready: Condvar,
}

struct StartupStatus {
    notice: String,
    receiver_error: Option<String>,
    config: Option<PathBuf>,
    authority: Option<discovery::SourceAuthority>,
    content: Option<Result<Arc<super::ValidatedCollectionConfig>, String>>,
    startup_error: Option<String>,
    private_requests: Option<mpsc::SyncSender<PrivateRequest>>,
}

struct PrivateRequest {
    command: WorkCommand,
    reply: mpsc::SyncSender<Result<WorkResult, String>>,
}

impl LiveStartup {
    fn set_config(&self, path: PathBuf) {
        // Validate once outside both the ingest queue and the UI lock, then
        // share the validated config with prompt reads.
        let content = super::load_collection_config_mode(&path, false).map(Arc::new);
        let authority = content
            .as_ref()
            .ok()
            .map(|config| native_session_context::authority_from_config(config));
        if let Ok(mut status) = self.status.lock() {
            status.config = Some(path);
            status.authority = authority;
            status.content = Some(content);
            self.config_ready.notify_all();
        }
    }

    fn set_notice(&self, notice: String) {
        if let Ok(mut status) = self.status.lock() {
            status.notice = notice;
        }
    }
}

impl super::content_preview::ContentSourceConfig for LiveStartup {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn resolve_content_source(
        &self,
        id: &agenturm_kernel::ExtensionId,
    ) -> Result<agenturm_content::ResolvedSource, String> {
        // An early P may arrive before discovery. Wait only when a reader
        // needs native authority, never substitute the archive configuration.
        let status = self
            .status
            .lock()
            .map_err(|_| "Collection startup stopped")?;
        let status = self
            .config_ready
            .wait_while(status, |status| {
                status.config.is_none() && status.startup_error.is_none()
            })
            .map_err(|_| "Collection startup stopped")?;
        let path = status.config.clone().ok_or_else(|| {
            status
                .startup_error
                .clone()
                .unwrap_or_else(|| "Collection unavailable".into())
        })?;
        let content = status.content.clone();
        drop(status);
        match content {
            Some(Ok(config)) => config.content_source(id),
            Some(Err(error)) => Err(error),
            None => path.resolve_content_source(id),
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn content_provider_registry(&self) -> agenturm_content::ContentProviderRegistry {
        let Ok(status) = self.status.lock() else {
            return agenturm_content::ContentProviderRegistry::bundled();
        };
        let Ok(status) = self.config_ready.wait_while(status, |status| {
            status.config.is_none() && status.startup_error.is_none()
        }) else {
            return agenturm_content::ContentProviderRegistry::bundled();
        };
        match &status.content {
            Some(Ok(config)) => config.content_provider_registry(),
            _ => agenturm_content::ContentProviderRegistry::bundled(),
        }
    }
}

fn ensure_prompt_store(slot: &mut Option<Store>, db: &Path) {
    if slot.is_none() {
        *slot = Store::open_read_only(db).ok();
    }
}

impl CockpitStartup {
    pub(super) fn source_authority(&self) -> Option<discovery::SourceAuthority> {
        if let Ok(mut store) = self.prompt_store.lock() {
            ensure_prompt_store(&mut store, &self.db);
        }
        if let Some(live) = &self.live {
            // A pending live startup is not an archive. Don't fall through to
            // loading archive config synchronously on a first roster read.
            let status = live.status.lock().ok()?;
            return Some(
                status
                    .authority
                    .clone()
                    .unwrap_or(discovery::SourceAuthority {
                        follow: None,
                        sources: Vec::new(),
                        codex_home: None,
                        provider_display_names: Default::default(),
                        roster_formats: Default::default(),
                    }),
            );
        }
        // Warm the same validated config that prompt reads reuse; invalid or
        // missing archive config still returns None so the existing fallback
        // and diagnostics keep their behavior.
        self.prompt_content
            .load(&self.db)
            .ok()
            .map(|content| content.authority.clone())
    }

    pub(super) fn prompt(&self, command: WorkCommand) -> Result<WorkResult, String> {
        let private_requests = self
            .live
            .as_ref()
            .and_then(|live| live.status.lock().ok()?.private_requests.clone());
        if !matches!(
            command,
            WorkCommand::Prompts(_)
                | WorkCommand::PromptPage { .. }
                | WorkCommand::RevealPrompt(..)
        ) && let Some(requests) = private_requests
        {
            // Only operations that still require a writer fence are routed
            // to the embedded owner. Plain prompts always use a WAL reader.
            let (reply, result) = mpsc::sync_channel(1);
            requests
                .try_send(PrivateRequest { command, reply })
                .map_err(|_| "Embedded collector is busy or stopped")?;
            return result.recv().map_err(|_| "Embedded collector stopped")?;
        }
        // Conversation metadata is read through the content writer fence when
        // no embedded owner holds it, and Reply reveals always require that
        // fence for the separate assistant grant. Neither is a plain prompt.
        let plain_prompt = matches!(
            command,
            WorkCommand::Prompts(_)
                | WorkCommand::PromptPage { .. }
                | WorkCommand::RevealPrompt(..)
        );
        let prompt_content = if self.live.is_none() {
            self.prompt_content.load(&self.db).ok()
        } else {
            None
        };
        let active: Option<&dyn super::content_preview::ContentSourceConfig> =
            if let Some(content) = &prompt_content {
                Some(content.as_ref())
            } else {
                self.live
                    .as_deref()
                    .map(|live| live as &dyn super::content_preview::ContentSourceConfig)
            };
        let mut prompt_store = if plain_prompt {
            let mut guard = self
                .prompt_store
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            ensure_prompt_store(&mut guard, &self.db);
            Some(guard)
        } else {
            None
        };
        let writer = prompt_store.as_deref_mut().and_then(|store| store.as_ref());
        super::cockpit_workflows::execute_prompt_with_config(&self.db, writer, command, active)
    }

    pub(super) fn notice(&self) -> Option<String> {
        match &self.live {
            None => Some("Explicit database · saved history; discovery disabled".into()),
            Some(live) => {
                let status = live.status.lock().ok()?;
                Some(match &status.receiver_error {
                    Some(_) => format!("OTLP unavailable · history is open\n{}", status.notice),
                    None => status.notice.clone(),
                })
            }
        }
    }
}

impl Drop for CockpitStartup {
    fn drop(&mut self) {
        if let Some(live) = &self.live {
            // Stops only an embedded fallback, never the managed service.
            live.stop.store(true, Ordering::Relaxed);
        }
    }
}

pub(super) fn prepare_cockpit_store(db: Option<&Path>) -> Result<CockpitStartup, String> {
    if let Some(db) = db {
        return Ok(CockpitStartup {
            db: db.to_owned(),
            live: None,
            prompt_content: PromptContentCache::default(),
            prompt_store: Mutex::new(None),
        });
    }
    let state_home = env::var_os("XDG_STATE_HOME");
    let home = env::var_os("HOME");
    let directory = state_directory(state_home.as_deref(), home.as_deref())?;
    prepare_live_store(directory, start_collection)
}

fn prepare_live_store(
    directory: PathBuf,
    start: impl FnOnce(&Path, &Path, &Arc<LiveStartup>) -> Result<(), String> + Send + 'static,
) -> Result<CockpitStartup, String> {
    let db = directory.join("history.sqlite");
    let saved_history = db.is_file() && Store::open_read_only(&db).is_ok();
    let live = Arc::new(LiveStartup {
        stop: Arc::new(AtomicBool::new(false)),
        config_ready: Condvar::new(),
        status: Mutex::new(StartupStatus {
            notice: "Starting collection · saved history available".into(),
            receiver_error: None,
            config: None,
            authority: None,
            content: None,
            startup_error: None,
            private_requests: None,
        }),
    });
    let startup = CockpitStartup {
        db: db.clone(),
        live: Some(Arc::clone(&live)),
        prompt_content: PromptContentCache::default(),
        prompt_store: Mutex::new(None),
    };
    let worker_live = Arc::clone(&live);
    thread::Builder::new()
        .name("agenturm-cockpit-startup".into())
        .spawn(move || {
            if let Err(error) = start(&directory, &db, &worker_live)
                && let Ok(mut status) = worker_live.status.lock()
            {
                status.notice = "Showing saved history · collection unavailable".into();
                status.startup_error = Some(error);
                worker_live.config_ready.notify_all();
            }
        })
        .map_err(|error| format!("start cockpit collection worker failed: {error}"))?;
    if !saved_history {
        // First launch (or an old schema): SQLite can create the file before
        // the writer commits its schema. Don't open an empty file as history.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if Store::open_read_only(&startup.db).is_ok() {
                break;
            }
            if let Some(error) = live
                .status
                .lock()
                .ok()
                .and_then(|status| status.startup_error.clone())
            {
                return Err(error);
            }
            if Instant::now() >= deadline {
                return Err(
                    "Live history is not ready; check `agenturm service status` and retry".into(),
                );
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
    Ok(startup)
}

fn start_collection(directory: &Path, db: &Path, live: &Arc<LiveStartup>) -> Result<(), String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let installed_config = super::managed_service_directory()
        .ok()
        .and_then(|units| super::installed_service_config(db, &units));
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let installed_config: Option<PathBuf> = None;
    if let Some(path) = &installed_config {
        live.set_config(path.clone());
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let service_error = {
        match super::start_cockpit_user_service(db) {
            Ok(config) => {
                if installed_config.as_ref() != Some(&config) {
                    live.set_config(config);
                }
                live.set_notice("Background user service · shared saved history".into());
                return Ok(());
            }
            Err(error) => error,
        }
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let service_error = "No supported user service manager";

    if live.stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    let explicitly_managed = installed_config.is_some();
    let config_path = match installed_config {
        Some(path) => path,
        None => {
            let path = default_collection_config(directory, || {
                discovery::discover(discovery::DEFAULT_SESSIONS_PER_HARNESS, true)
            })?;
            live.set_config(path.clone());
            path
        }
    };
    let config = load_collection_config(&config_path)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        super::validate_service_database_isolation(db, &config.sources)?;
        if let Some(follow) = &config.follow {
            super::validate_source_root_isolation(db, follow.selection.roots())?;
        }
    }
    if live.stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    // A second cockpit must not stay read-only forever because the first one
    // has not exited yet. Keep retrying the lease so collection resumes as soon
    // as the other owner closes, without requiring another app restart.
    let store = loop {
        if live.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        match Store::open_collector(db) {
            Ok(store) => break store,
            Err(StoreError::WriterLease(error)) if error.kind() == ErrorKind::WouldBlock => {
                live.set_notice(
                    "Saved history · another Agenturm window is collecting; retrying…".into(),
                );
                thread::sleep(Duration::from_secs(2));
            }
            Err(error) => return Err(format!("open cockpit database failed: {error}")),
        }
    };
    let collector = ConfiguredCollector::with_local_store_deferred(
        config,
        db.to_owned(),
        store,
        Some(&live.stop),
    )?;
    collector.check_telemetry_source_available()?;
    let embedded = if explicitly_managed {
        format!(
            "Embedded collection · {}",
            closed_service_state(&service_error)
        )
    } else {
        "Embedded collection · runs while the cockpit is open".into()
    };
    live.set_notice(embedded.clone());
    let receiver_live = Arc::clone(live);
    let (private_requests, private_inbox) = mpsc::sync_channel::<PrivateRequest>(1);
    if let Ok(mut status) = live.status.lock() {
        status.private_requests = Some(private_requests);
    }
    local_collector::run(
        collector,
        Duration::from_secs(1),
        true,
        &live.stop,
        move |error| {
            if let Ok(mut status) = receiver_live.status.lock() {
                status.receiver_error = Some(error);
            }
        },
        |collector| {
            if let Ok(request) = private_inbox.try_recv() {
                let result = super::cockpit_workflows::execute_prompt_with_config(
                    db,
                    Some(&collector.store),
                    request.command,
                    Some(&config_path),
                );
                let _ = request.reply.send(result);
            }
        },
        |report| {
            live.set_notice(match collection_notice(&report) {
                Some(detail) => format!("{detail}\n{embedded}"),
                None => embedded.clone(),
            });
            Ok(())
        },
    )?;
    Ok(())
}

fn default_collection_config(
    directory: &Path,
    discover: impl FnOnce() -> Result<String, String>,
) -> Result<PathBuf, String> {
    // sources.json belongs to explicit archive reads and may be a stale
    // one-shot discovery snapshot. Live collection follows the bundled roots.
    let operator_config = directory.join("live-sources.json");
    if operator_config.is_file() {
        return Ok(operator_config);
    }
    // Keep generated paths separate from user configuration. Discovery uses
    // this executable's bundle, so a release update must refresh the paths
    // rather than continuing to trust a previous release's adapter catalog.
    let path = directory.join(".cockpit-sources.json");
    let config = discover()?;
    let write = || -> std::io::Result<()> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            builder.mode(0o700);
            options.mode(0o600);
        }
        builder.create(directory)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temporary = directory.join(format!(".sources.{}.{stamp}.tmp", std::process::id()));
        let mut file = options.open(&temporary)?;
        let result = file
            .write_all(config.as_bytes())
            .and_then(|()| file.sync_all())
            .and_then(|()| fs::rename(&temporary, &path));
        let _ = fs::remove_file(temporary);
        result
    };
    write().map_err(|error| format!("write bundled collection config failed: {error}"))?;
    Ok(path)
}

fn closed_service_state(error: &str) -> &'static str {
    let lower = error.to_ascii_lowercase();
    if lower.contains("permission denied") || lower.contains("denied") {
        "permission denied"
    } else if lower.contains("disabled") {
        "disabled"
    } else if lower.contains("not found") || lower.contains("no such file") {
        "not installed"
    } else {
        "user service unavailable"
    }
}

fn collection_notice(report: &CollectionReport) -> Option<String> {
    if report.has_failures() {
        let mut failures = Vec::new();
        if report.failed_sources > 0 {
            failures.push(if report.failed_sources == 1 {
                "1 source unavailable".to_owned()
            } else {
                format!("{} sources unavailable", report.failed_sources)
            });
        }
        if !report.global_failures.is_empty() {
            failures.push(if report.global_failures.len() == 1 {
                "1 collection check unavailable".to_owned()
            } else {
                format!(
                    "{} collection checks unavailable",
                    report.global_failures.len()
                )
            });
        }
        return Some(format!(
            "{} · showing saved history · open diagnostics for collection status",
            failures.join(" · ")
        ));
    }
    report.discovery.map(|discovery| {
        let summary = if discovery.scan_partial || discovery.handles_partial {
            "Discovery incomplete · showing saved history".into()
        } else {
            let queued = discovery.eligible.saturating_sub(discovery.selected);
            if queued > 0 {
                format!("Discovering sessions · {queued} queued · showing saved history")
            } else {
                "Collection complete · showing saved history".into()
            }
        };
        format!("{summary}\n{}", discovery.notice())
    })
}

pub(super) fn state_directory(
    state_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<PathBuf, String> {
    let state_home = state_home.map(Path::new).filter(|path| path.is_absolute());
    let home = home.map(Path::new).filter(|path| path.is_absolute());
    if let Some(state_home) = state_home {
        return Ok(state_home.join("agenturm-rust"));
    }
    let home = home
        .ok_or_else(|| "set an absolute XDG_STATE_HOME or HOME to launch the cockpit".to_owned())?;
    #[cfg(target_os = "macos")]
    return Ok(home.join("Library/Application Support/Agenturm/Rust"));
    #[cfg(not(target_os = "macos"))]
    Ok(home.join(".local/state/agenturm-rust"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn cockpit_uses_xdg_state_home_or_the_standard_home_directory() {
        let cwd = env::current_dir().unwrap();
        let state_home = cwd.join("state");
        let home = cwd.join("home");
        assert_eq!(
            state_directory(Some(state_home.as_os_str()), Some(home.as_os_str())).unwrap(),
            state_home.join("agenturm-rust")
        );
        #[cfg(target_os = "macos")]
        let default = home.join("Library/Application Support/Agenturm/Rust");
        #[cfg(not(target_os = "macos"))]
        let default = home.join(".local/state/agenturm-rust");
        assert_eq!(
            state_directory(Some(OsStr::new("relative-state")), Some(home.as_os_str())).unwrap(),
            default
        );
        assert!(state_directory(None, Some(OsStr::new("relative-home"))).is_err());
    }

    #[test]
    fn saved_history_is_readable_while_service_start_is_blocked() {
        let directory = env::temp_dir().join(format!(
            "agenturm-saved-startup-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&directory).unwrap();
        let db = directory.join("history.sqlite");
        drop(Store::open_collector(&db).unwrap());
        let (entered, starting) = mpsc::sync_channel(1);
        let (release, blocked) = mpsc::sync_channel(1);
        let startup = prepare_live_store(directory.clone(), move |_, _, _| {
            entered.send(()).unwrap();
            blocked.recv_timeout(Duration::from_secs(2)).unwrap();
            Ok(())
        })
        .unwrap();
        starting.recv_timeout(Duration::from_secs(2)).unwrap();
        Store::open_read_only(&startup.db).unwrap();
        assert!(startup.source_authority().is_some());
        release.send(()).unwrap();
        drop(startup);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn stale_archive_source_list_does_not_override_live_discovery() {
        let directory = env::temp_dir().join(format!(
            "agenturm-live-config-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&directory).unwrap();
        let archive = directory.join("sources.json");
        fs::write(&archive, "old selection").unwrap();
        let generated =
            default_collection_config(&directory, || Ok("new follow config".into())).unwrap();
        assert_eq!(fs::read_to_string(generated).unwrap(), "new follow config");
        assert_eq!(fs::read_to_string(archive).unwrap(), "old selection");

        let pinned = directory.join("live-sources.json");
        fs::write(&pinned, "operator selection").unwrap();
        assert_eq!(
            default_collection_config(&directory, || panic!("unexpected discovery")).unwrap(),
            pinned
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn an_explicit_archive_never_starts_collection_or_creates_history() {
        let path = Path::new("unopened-archive.sqlite");
        let startup = prepare_cockpit_store(Some(path)).unwrap();
        assert_eq!(startup.db, path);
        assert!(startup.live.is_none());
    }

    #[test]
    fn archive_roster_and_prompt_share_one_validated_content_config_and_store() {
        use sha2::{Digest, Sha256};
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = env::temp_dir().join(format!(
            "agenturm-prompt-cache-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&directory).unwrap();
        let adapter = directory.join("adapter");
        fs::write(&adapter, b"pinned-adapter").unwrap();
        let sha = format!("{:x}", Sha256::digest(fs::read(&adapter).unwrap()));
        let catalog = directory.join("catalog.json");
        fs::write(
            &catalog,
            serde_json::json!({
                "version": 1,
                "plugins": [{
                    "plugin_id": "example.rust-pi-harness",
                    "adapter": adapter,
                    "sha256": sha,
                    "protocol": 1,
                    "features": ["source-adapter/1", "configured-root/1"],
                    "observation_format": "agenturm-observations/1",
                }],
            })
            .to_string(),
        )
        .unwrap();
        let source = directory.join("source.jsonl");
        fs::write(&source, b"").unwrap();
        let config = directory.join("sources.json");
        fs::write(
            &config,
            serde_json::json!({
                "version": 2,
                "plugin_host": directory.join("plugin-host"),
                "plugin_catalog": catalog,
                "sources": [{
                    "plugin_id": "example.rust-pi-harness",
                    "source_root": source,
                    "source_id": "harness.pi",
                }],
            })
            .to_string(),
        )
        .unwrap();
        let db = directory.join("history.sqlite");
        drop(Store::open_collector(&db).unwrap());
        let startup = prepare_cockpit_store(Some(&db)).unwrap();
        let authority = startup.source_authority().expect("cached authority");
        assert_eq!(authority.sources.len(), 1);
        assert_eq!(authority.sources[0].source_id, "harness.pi");
        let first = startup.prompt_content.load(&db).unwrap();
        let second = startup.prompt_content.load(&db).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first.authority.sources[0].source_id, "harness.pi");
        let anchor = agenturm_ui::WorkAnchor {
            source: "harness.pi".into(),
            session: "session".into(),
            worker: None,
            turn: None,
        };
        for _ in 0..2 {
            let result = startup
                .prompt(WorkCommand::Prompts(anchor.clone()))
                .unwrap();
            let WorkResult::PromptHistory(page) = result else {
                panic!("prompt history");
            };
            assert_eq!(
                page.availability,
                agenturm_ui::PromptAvailability::Available
            );
            assert!(page.entries.is_empty());
        }
        assert!(startup.prompt_store.lock().unwrap().is_some());
        fs::write(&adapter, b"replaced-adapter-bytes").unwrap();
        assert!(startup.prompt_content.load(&db).is_err());
        drop(startup);
        fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn collection_notice_names_source_failure_coverage_and_saved_history() {
        let good = agenturm_kernel::ExtensionId::parse("harness.pi.qa").unwrap();
        let broken = agenturm_kernel::ExtensionId::parse("harness.pi.broken").unwrap();
        let mut snapshot = agenturm_kernel::Snapshot::default();
        snapshot.failures.push(agenturm_kernel::ExtensionFailure {
            extension_id: broken.clone(),
            stage: agenturm_kernel::ExtensionStage::AdmissionPoll,
            message: "Pi source must start with a session header".into(),
        });
        snapshot.admissions.insert(
            good.clone(),
            agenturm_kernel::AdmissionStatus {
                inserted: 2,
                replay: false,
                skipped_unprojected_facts: 0,
                source_ack_sent: true,
            },
        );
        let report = super::super::build_collection_report(
            &[good, broken],
            &BTreeMap::new(),
            &snapshot,
            false,
        );
        let notice = collection_notice(&report).expect("failure notice");
        assert_eq!(
            notice,
            "1 source unavailable · showing saved history · open diagnostics for collection status"
        );
        // Raw backend diagnostics stay out of the persistent roster notice.
        for forbidden in [
            "harness.pi.broken",
            "Pi source must start with a session header",
            "committed 2 observation(s)",
        ] {
            assert!(!notice.contains(forbidden), "{notice}");
        }
    }
}
