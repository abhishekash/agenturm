//! Default cockpit launch and session-owned collection for a bundled install.

use super::{
    CollectionConfigFile, CollectionReport, ConfiguredCollector, ProcessConfig, ProcessSource,
    Store, discovery, validate_collection_config,
};
use agenturm_kernel::{ExtensionId, Observation};
use agenturm_store::StoreError;
use agenturm_ui::{WorkCommand, WorkResult};
use std::env;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub(super) struct CockpitStartup {
    pub(super) db: PathBuf,
    notice: Option<String>,
    collection: Option<ActiveCollector>,
}

impl CockpitStartup {
    pub(super) fn has_collector(&self) -> bool {
        self.collection.is_some()
    }

    pub(super) fn source_authority(&self) -> Option<discovery::SourceAuthority> {
        self.collection
            .as_ref()?
            .authority
            .lock()
            .ok()
            .map(|authority| authority.clone())
    }

    pub(super) fn prompt(&self, command: WorkCommand) -> Result<WorkResult, String> {
        let Some(collector) = &self.collection else {
            return super::cockpit_workflows::execute_prompt(&self.db, None, command);
        };
        let (reply, result) = mpsc::sync_channel(1);
        collector
            .requests
            .as_ref()
            .ok_or("Cockpit collector stopped")?
            .send(CollectorRequest::Prompt {
                command: Box::new(command),
                reply,
            })
            .map_err(|_| "Cockpit collector stopped")?;
        result.recv().map_err(|_| "Cockpit collector stopped")?
    }

    pub(super) fn notice(&self) -> Option<String> {
        self.collection
            .as_ref()
            .and_then(|collection| {
                let notice = collection.notice.lock().ok()?.clone();
                let receiver = collection.receiver_notice.lock().ok()?.clone();
                merge_collection_notices(notice, receiver)
            })
            .or_else(|| self.notice.clone())
    }
}

enum CollectorRequest {
    Prompt {
        command: Box<WorkCommand>,
        reply: mpsc::SyncSender<Result<WorkResult, String>>,
    },
    Trace {
        source: ExtensionId,
        observations: Vec<Observation>,
        reply: mpsc::SyncSender<Result<(), String>>,
    },
}

struct SourceStartResult {
    source: ExtensionId,
    config: ProcessConfig,
    result: Result<ProcessSource, String>,
}

struct ActiveCollector {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    receiver: Option<JoinHandle<()>>,
    requests: Option<mpsc::SyncSender<CollectorRequest>>,
    timings: StartupTimings,
    first_refresh_ms: Arc<AtomicU64>,
    notice: Arc<Mutex<Option<String>>>,
    receiver_notice: Arc<Mutex<Option<String>>>,
    authority: Arc<Mutex<discovery::SourceAuthority>>,
}

#[derive(Clone, Copy, Default)]
struct StartupTimings {
    discovery: Duration,
    store: Duration,
    source_queue: Duration,
}

impl ActiveCollector {
    fn start(
        mut collector: ConfiguredCollector,
        stop: Arc<AtomicBool>,
        initial_report: CollectionReport,
        timings: StartupTimings,
        roster_changed: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let worker_stop = Arc::clone(&stop);
        let first_refresh_ms = Arc::new(AtomicU64::new(u64::MAX));
        let worker_first_refresh_ms = Arc::clone(&first_refresh_ms);
        let worker_roster_changed = Arc::clone(&roster_changed);
        let notice = Arc::new(Mutex::new(collection_notice(&initial_report)));
        let worker_notice = Arc::clone(&notice);
        let mut native_members = super::native_session_context::StartupMembers::default();
        let authority = Arc::new(Mutex::new(
            native_members
                .update(Some(collector.source_authority()))
                .expect("configured source authority exists"),
        ));
        let worker_authority = Arc::clone(&authority);
        let (requests, work) = mpsc::sync_channel::<CollectorRequest>(2);
        let (source_starts, source_start_results) = mpsc::sync_channel::<SourceStartResult>(16);
        let receiver_notice = Arc::new(Mutex::new(None));
        let bound_receiver = super::trace_receiver::TraceReceiver::bind_cockpit();
        let worker = thread::Builder::new()
            .name("agenturm-cockpit-collector".into())
            .spawn(move || {
                let interval = Duration::from_secs(1);
                let mut first_refresh = true;
                // Let the first workspace read use the already-persisted
                // history before competing with a fresh collection pass.
                let mut refresh = Instant::now() + interval;
                loop {
                    let mut source_start_completed = false;
                    while let Ok(result) = source_start_results.try_recv() {
                        collector.complete_pending_source_start(
                            result.source,
                            result.config,
                            result.result,
                        );
                        source_start_completed = true;
                    }
                    if source_start_completed {
                        refresh = Instant::now();
                    }
                    let mut disconnected = false;
                    let request = if worker_stop.load(Ordering::Relaxed) {
                        match work.recv() {
                            Ok(request) => Some(request),
                            Err(_) => {
                                disconnected = true;
                                None
                            }
                        }
                    } else {
                        let mut wait = refresh.saturating_duration_since(Instant::now());
                        if collector.source_start_in_flight() {
                            wait = wait.min(Duration::from_millis(50));
                        }
                        match work.recv_timeout(wait) {
                            Ok(request) => Some(request),
                            Err(mpsc::RecvTimeoutError::Timeout) => None,
                            Err(mpsc::RecvTimeoutError::Disconnected) => {
                                disconnected = true;
                                None
                            }
                        }
                    };
                    if disconnected {
                        break;
                    }
                    if let Some(request) = request {
                        match request {
                            CollectorRequest::Prompt { reply, .. }
                                if worker_stop.load(Ordering::Relaxed) =>
                            {
                                let _ = reply.send(Err("Cockpit is shutting down".into()));
                            }
                            CollectorRequest::Prompt { command, reply } => {
                                let result = super::cockpit_workflows::execute_prompt_with_config(
                                    &collector.database,
                                    Some(&collector.store),
                                    *command,
                                    Some(&collector),
                                );
                                let _ = reply.send(result);
                            }
                            CollectorRequest::Trace {
                                source,
                                observations,
                                reply,
                            } => {
                                // A request already handed to this worker is
                                // committed before its receiver can return a
                                // success response, including during shutdown.
                                let result = commit_trace_and_wake(
                                    || {
                                        super::trace_import::commit_with_store(
                                            &mut collector.store,
                                            &source,
                                            &observations,
                                        )
                                    },
                                    &worker_roster_changed,
                                );
                                let result = result.map(|_| ());
                                let _ = reply.send(result);
                            }
                        }
                    }
                    if worker_stop.load(Ordering::Relaxed) {
                        // Drain accepted trace commits until the receiver
                        // drops its sender.
                        continue;
                    }
                    launch_pending_sources(&mut collector, &source_starts);
                    if Instant::now() < refresh {
                        continue;
                    }
                    refresh = Instant::now() + interval;
                    let refresh_started = Instant::now();
                    let report = collector.refresh();
                    if collector.take_history_changed() {
                        // The snapshot ID advances only after durable history
                        // has been admitted and read from the store.
                        worker_roster_changed.store(true, Ordering::Release);
                        eprintln!(
                            "agenturm timing: collector_refresh_to_roster_wake_ms={}",
                            refresh_started.elapsed().as_millis()
                        );
                    }
                    if first_refresh {
                        worker_first_refresh_ms.store(
                            refresh_started.elapsed().as_millis().min(u64::MAX as u128) as u64,
                            Ordering::Relaxed,
                        );
                        first_refresh = false;
                    }
                    if let Ok(mut authority) = worker_authority.lock() {
                        *authority = native_members
                            .update(Some(collector.source_authority()))
                            .expect("configured source authority exists");
                    }
                    if let Ok(mut notice) = worker_notice.lock() {
                        *notice = collection_notice(&report);
                    }
                }
            })
            .map_err(|error| format!("start cockpit collector failed: {error}"))?;
        let mut receiver = None;
        let startup_error = if let Ok(bound) = bound_receiver {
            let trace_stop = Arc::clone(&stop);
            let trace_requests = requests.clone();
            let failure = Arc::clone(&receiver_notice);
            match thread::Builder::new()
                .name("agenturm-cockpit-otlp".into())
                .spawn(move || {
                    if bound
                        .serve_with(&trace_stop, |source, observations| {
                            let (reply, result) = mpsc::sync_channel(1);
                            trace_requests
                                .try_send(CollectorRequest::Trace {
                                    source: source.clone(),
                                    observations,
                                    reply,
                                })
                                .map_err(|_| "Cockpit collector is busy")?;
                            result
                                .recv_timeout(Duration::from_secs(3))
                                .map_err(|_| "Cockpit collector is busy")?
                        })
                        .is_err()
                        && let Ok(mut notice) = failure.lock()
                    {
                        *notice = Some("The local OTLP receiver stopped.".into());
                    }
                }) {
                Ok(worker) => {
                    receiver = Some(worker);
                    None
                }
                Err(_) => Some("The local OTLP receiver could not start."),
            }
        } else {
            Some("The local OTLP port is unavailable. History is open.")
        };
        if let Some(startup_error) = startup_error
            && let Ok(mut notice) = receiver_notice.lock()
        {
            *notice = Some(startup_error.to_owned());
        }
        Ok(Self {
            stop,
            worker: Some(worker),
            receiver,
            requests: Some(requests),
            timings,
            first_refresh_ms,
            notice,
            receiver_notice,
            authority,
        })
    }
}

fn commit_trace_and_wake(
    commit: impl FnOnce() -> Result<usize, String>,
    roster_changed: &AtomicBool,
) -> Result<usize, String> {
    let commit_started = Instant::now();
    let inserted = commit()?;
    if inserted > 0 {
        // The commit closure returns only after its transaction is durable.
        // Raise the roster wake before acknowledging the receiver.
        roster_changed.store(true, Ordering::Release);
        eprintln!(
            "agenturm timing: otlp_commit_and_roster_wake_ms={}",
            commit_started.elapsed().as_millis()
        );
    }
    Ok(inserted)
}

fn launch_pending_sources(
    collector: &mut ConfiguredCollector,
    results: &mpsc::SyncSender<SourceStartResult>,
) {
    for (source, config) in collector.take_pending_source_starts() {
        let worker_config = config.clone();
        let event_config = config.clone();
        let retry_config = config;
        let source_for_event = source.clone();
        let results = results.clone();
        let started = thread::Builder::new()
            .name("agenturm-source-start".into())
            .spawn(move || {
                let result = ProcessSource::spawn(worker_config).map_err(|error| error.to_string());
                let _ = results.send(SourceStartResult {
                    source: source_for_event,
                    config: event_config,
                    result,
                });
            });
        if let Err(error) = started {
            collector.complete_pending_source_start(
                source,
                retry_config,
                Err(format!("start source adapter worker failed: {error}")),
            );
        }
    }
}

impl Drop for ActiveCollector {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.requests.take();
        let timings_enabled = env::var_os("AGENTURM_TIMINGS").is_some();
        let receiver_started = Instant::now();
        if let Some(receiver) = self.receiver.take() {
            let _ = receiver.join();
        }
        let receiver_join = receiver_started.elapsed();
        let worker_started = Instant::now();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if timings_enabled {
            let first_refresh_ms = self.first_refresh_ms.load(Ordering::Relaxed);
            let first_refresh_duration = if first_refresh_ms == u64::MAX {
                "not_completed".to_owned()
            } else {
                first_refresh_ms.to_string()
            };
            eprintln!(
                "agenturm timing: startup_discovery_ms={} startup_store_ms={} startup_source_queue_ms={} background_first_refresh_duration_ms={} shutdown_receiver_join_ms={} shutdown_collector_join_ms={}",
                self.timings.discovery.as_millis(),
                self.timings.store.as_millis(),
                self.timings.source_queue.as_millis(),
                first_refresh_duration,
                receiver_join.as_millis(),
                worker_started.elapsed().as_millis(),
            );
        }
    }
}

pub(super) fn prepare_cockpit_store(db: Option<&Path>) -> Result<CockpitStartup, String> {
    prepare_cockpit_store_with_roster_signal(db, Arc::new(AtomicBool::new(false)))
}

pub(super) fn prepare_cockpit_store_with_roster_signal(
    db: Option<&Path>,
    roster_changed: Arc<AtomicBool>,
) -> Result<CockpitStartup, String> {
    if let Some(db) = db {
        return Ok(CockpitStartup {
            db: db.to_owned(),
            notice: Some("Explicit database · saved history; discovery disabled".into()),
            collection: None,
        });
    }

    let mut timings = StartupTimings::default();
    let discovery_started = Instant::now();
    let state_home = env::var_os("XDG_STATE_HOME");
    let home = env::var_os("HOME");
    let directory = state_directory(state_home.as_deref(), home.as_deref())?;
    let db = directory.join("history.sqlite");
    let config = discovery::discover(discovery::DEFAULT_SESSIONS_PER_HARNESS, true)
        .and_then(|json| {
            serde_json::from_str::<CollectionConfigFile>(&json)
                .map_err(|error| format!("read bundled discovery configuration failed: {error}"))
        })
        .and_then(|config| validate_collection_config(config, directory.clone()));
    let config = match config {
        Ok(config) => config,
        Err(error) if db.is_file() => {
            Store::open_read_only(&db).map_err(|store_error| store_error.to_string())?;
            return Ok(CockpitStartup {
                db,
                notice: Some(format!("Showing saved history. Discovery failed: {error}")),
                collection: None,
            });
        }
        Err(error) => return Err(error),
    };
    timings.discovery = discovery_started.elapsed();

    #[cfg(target_os = "linux")]
    if let Some(follow) = &config.follow {
        super::validate_source_root_isolation(&db, follow.selection.roots())?;
    }

    let store_started = Instant::now();
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(directory)
        .map_err(|error| format!("create cockpit state directory failed: {error}"))?;

    let mut store = match Store::open_collector(&db) {
        Ok(store) => store,
        Err(StoreError::WriterLease(error)) if error.kind() == ErrorKind::WouldBlock => {
            Store::open_read_only(&db).map_err(|error| error.to_string())?;
            return Ok(CockpitStartup {
                db,
                notice: Some(
                    "Opened shared history while another process owned the writer lease.".into(),
                ),
                collection: None,
            });
        }
        Err(error) => return Err(format!("open cockpit database failed: {error}")),
    };
    store
        .initialize_managed_retention()
        .map_err(|_| "Could not initialize the managed retention policy")?;
    timings.store = store_started.elapsed();
    let stop = Arc::new(AtomicBool::new(false));
    let source_start_started = Instant::now();
    let collector =
        ConfiguredCollector::with_local_store_deferred(config, db.clone(), store, Some(&stop))?;
    // Opening the cockpit should not wait for a full discovery/collection
    // refresh. Existing saved history is useful immediately; the collector
    // starts refreshing in its worker as soon as the workspace is available.
    let report = CollectionReport {
        summary: "Collection starting".into(),
        failed_sources: 0,
        global_failures: Vec::new(),
        discovery: None,
    };
    timings.source_queue = source_start_started.elapsed();
    let collection = ActiveCollector::start(collector, stop, report, timings, roster_changed)?;
    Ok(CockpitStartup {
        db,
        notice: None,
        collection: Some(collection),
    })
}

fn collection_notice(report: &CollectionReport) -> Option<String> {
    if report.summary == "Collection starting" {
        return Some("Starting collection · saved history available".into());
    }
    if report.has_failures() {
        let mut failures = Vec::new();
        if report.failed_sources > 0 {
            failures.push(format!(
                "{} source {}",
                report.failed_sources,
                if report.failed_sources == 1 {
                    "failure"
                } else {
                    "failures"
                }
            ));
        }
        if !report.global_failures.is_empty() {
            failures.push(format!(
                "{} collection {}",
                report.global_failures.len(),
                if report.global_failures.len() == 1 {
                    "failure"
                } else {
                    "failures"
                }
            ));
        }
        let mut notice = format!(
            "{}\nShowing available history.\n{}",
            failures.join(" · "),
            report.summary.trim_end()
        );
        if let Some(coverage) = report.discovery {
            notice.push('\n');
            notice.push_str(&coverage.notice());
        }
        Some(notice)
    } else {
        report.discovery.map(|discovery| {
            let summary = if discovery.scan_partial || discovery.handles_partial {
                "Discovery incomplete · history available".into()
            } else {
                let queued = discovery.eligible.saturating_sub(discovery.selected);
                if queued > 0 {
                    format!("Discovering sessions · {queued} queued")
                } else {
                    "Collection complete".into()
                }
            };
            format!("{summary}\n{}", discovery.notice())
        })
    }
}

/// The footer displays the first line, so receiver failures must remain there
/// even when a successful discovery notice already has a detailed second line.
fn merge_collection_notices(
    collection: Option<String>,
    receiver: Option<String>,
) -> Option<String> {
    match (collection, receiver) {
        (Some(collection), Some(receiver)) => {
            let collection_summary = collection.lines().next().unwrap_or_default();
            let receiver_summary = receiver.lines().next().unwrap_or_default();
            // Keep both failure counts and receiver health visible. Discovery
            // counters can stay in the full scrollable collection status.
            let summary = if collection_summary.contains("failure") {
                format!("{collection_summary} · OTLP unavailable")
            } else {
                receiver_summary.to_owned()
            };
            Some(format!("{summary}\n{receiver}\n{collection}"))
        }
        (collection, receiver) => collection.or(receiver),
    }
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

    #[test]
    fn durable_trace_receipt_wakes_roster_only_after_commit() {
        let wake = AtomicBool::new(false);
        let mut durable = false;
        let inserted = commit_trace_and_wake(
            || {
                durable = true;
                Ok(1)
            },
            &wake,
        )
        .unwrap();

        assert!(durable, "wake is raised only after commit returns");
        assert_eq!(inserted, 1);
        assert!(wake.swap(false, Ordering::AcqRel));
        assert!(!wake.swap(false, Ordering::AcqRel));

        assert_eq!(commit_trace_and_wake(|| Ok(0), &wake), Ok(0));
        assert!(
            !wake.swap(false, Ordering::AcqRel),
            "duplicate does not wake"
        );
        assert!(commit_trace_and_wake(|| Err("commit failed".into()), &wake).is_err());
        assert!(
            !wake.swap(false, Ordering::AcqRel),
            "failed write does not wake"
        );
    }

    #[test]
    fn collection_notice_keeps_failure_counts_brief_and_full_diagnostics_readable() {
        let report = CollectionReport {
            summary: "18 sources checked; 2 source failures; 1 global failure\nsource-a: permission denied\nsource-b: failed to read\nstorage: write failed\n".into(),
            failed_sources: 2,
            global_failures: vec!["write failed".into()],
            discovery: Some(discovery::DiscoveryCoverage {
                selected: 16,
                eligible: 341,
                ..Default::default()
            }),
        };
        let notice = collection_notice(&report).unwrap();
        assert_eq!(
            notice.lines().next(),
            Some("2 source failures · 1 collection failure")
        );
        for detail in [
            "source-a: permission denied",
            "source-b: failed to read",
            "storage: write failed",
            "Discovery: 16/341 selected",
            "325 queued",
        ] {
            assert!(notice.contains(detail), "missing {detail}: {notice}");
        }
    }

    #[test]
    fn startup_notice_is_replaced_by_the_first_collection_result() {
        let starting = CollectionReport {
            summary: "Collection starting".into(),
            failed_sources: 0,
            global_failures: vec![],
            discovery: None,
        };
        assert_eq!(
            collection_notice(&starting).as_deref(),
            Some("Starting collection · saved history available")
        );

        let complete = CollectionReport {
            summary: "Collection complete".into(),
            failed_sources: 0,
            global_failures: vec![],
            discovery: None,
        };
        assert_eq!(collection_notice(&complete), None);
    }

    #[test]
    fn healthy_discovery_notice_does_not_hide_partial_or_queued_coverage() {
        let mut report = CollectionReport {
            summary: String::new(),
            failed_sources: 0,
            global_failures: vec![],
            discovery: None,
        };
        assert!(collection_notice(&report).is_none());
        report.discovery = Some(discovery::DiscoveryCoverage {
            selected: 3,
            eligible: 5,
            ..Default::default()
        });
        let notice = collection_notice(&report).unwrap();
        assert_eq!(
            notice.lines().next(),
            Some("Discovering sessions · 2 queued")
        );
        assert!(notice.contains("Discovery: 3/5 selected"));
        report.discovery.as_mut().unwrap().scan_partial = true;
        assert_eq!(
            collection_notice(&report).unwrap().lines().next(),
            Some("Discovery incomplete · history available")
        );
        report.discovery = Some(discovery::DiscoveryCoverage {
            selected: 5,
            eligible: 5,
            ..Default::default()
        });
        assert_eq!(
            collection_notice(&report).unwrap().lines().next(),
            Some("Collection complete")
        );
    }

    #[test]
    fn receiver_failure_remains_on_the_visible_notice_line() {
        let receiver = "The local OTLP port is unavailable. History is open.".to_owned();
        let healthy = "Collection complete\nDiscovery: 3/3 selected".to_owned();
        let notice =
            merge_collection_notices(Some(healthy.clone()), Some(receiver.clone())).unwrap();
        assert_eq!(notice.lines().next(), Some(receiver.as_str()));
        assert!(notice.contains(&healthy));
        let failed = "1 source failure\nsource-a: permission denied".to_owned();
        let notice =
            merge_collection_notices(Some(failed.clone()), Some(receiver.clone())).unwrap();
        assert_eq!(
            notice.lines().next(),
            Some("1 source failure · OTLP unavailable")
        );
        assert!(notice.contains(&failed));
        assert!(notice.contains(&receiver));
        assert_eq!(
            merge_collection_notices(None, Some(receiver.clone())),
            Some(receiver)
        );
    }

    #[test]
    fn cockpit_uses_xdg_state_home_or_the_standard_home_directory() {
        let cwd = env::current_dir().unwrap();
        let state_home = cwd.join("state");
        let home = cwd.join("home");
        assert_eq!(
            state_directory(Some(state_home.as_os_str()), Some(home.as_os_str())).unwrap(),
            {
                #[cfg(target_os = "macos")]
                {
                    state_home.join("agenturm-rust")
                }
                #[cfg(not(target_os = "macos"))]
                {
                    state_home.join("agenturm-rust")
                }
            },
        );
        assert_eq!(
            state_directory(Some(OsStr::new("relative-state")), Some(home.as_os_str())).unwrap(),
            {
                #[cfg(target_os = "macos")]
                {
                    home.join("Library/Application Support/Agenturm/Rust")
                }
                #[cfg(not(target_os = "macos"))]
                {
                    home.join(".local/state/agenturm-rust")
                }
            },
        );
        assert!(state_directory(None, Some(OsStr::new("relative-home"))).is_err());
    }
}
