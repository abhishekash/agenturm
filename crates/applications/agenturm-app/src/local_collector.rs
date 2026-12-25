//! The local lease owner multiplexes source polls and OTLP commits on one store.

use super::{
    CollectionReport, ConfiguredCollector, WatchReport, trace_receiver::CollectorExport,
    trace_receiver::CollectorReceiver,
};
use agenturm_kernel::ExtensionId;
use agenturm_runtime::{ProcessConfig, ProcessSource};
pub(super) use agenturm_store::BoundedRetentionOutcome as BoundedMaintenanceOutcome;
use agenturm_store::{
    Store, advance_bounded_retention_maintenance as advance_store_bounded_retention_maintenance,
};
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

const LOOP_WAIT_CAP: Duration = Duration::from_millis(25);
const WALL_RESUME_THRESHOLD: Duration = Duration::from_secs(1);
const RECOVERY_RETRY_INITIAL: Duration = Duration::from_secs(1);
const RECOVERY_RETRY_MAX: Duration = Duration::from_secs(30);

pub(super) const BOUNDED_MAINTENANCE_OPT_IN_ENV: &str = "AGENTURM_BOUNDED_RETENTION_MAINTENANCE";

pub(super) fn advance_collector_bounded_maintenance(
    store: &mut Store,
    database: &Path,
) -> Result<(), String> {
    if std::env::var_os(BOUNDED_MAINTENANCE_OPT_IN_ENV).as_deref()
        != Some(std::ffi::OsStr::new("1"))
    {
        return Ok(());
    }
    advance_bounded_retention_maintenance(store, database).map(|_| ())
}

/// Advances at most one bounded maintenance batch after verifying that saved
/// tasks, pending requests, and pinned evidence are clear. Protected evidence
/// is preserved; unresolved protection fails closed.
pub(super) fn advance_bounded_retention_maintenance(
    store: &mut Store,
    database: &Path,
) -> Result<BoundedMaintenanceOutcome, String> {
    advance_store_bounded_retention_maintenance(store, database).map_err(|error| error.to_string())
}

/// Time source for collector lifecycle decisions. Monotonic time schedules
/// work and never moves backward; wall time is tracked separately only to spot
/// suspend/wake or clock discontinuities.
pub(super) trait LifecycleClock: Send + Sync {
    fn monotonic(&self) -> Instant;
    fn wall(&self) -> SystemTime;
}

struct SystemLifecycleClock;

impl LifecycleClock for SystemLifecycleClock {
    fn monotonic(&self) -> Instant {
        Instant::now()
    }

    fn wall(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Wait outcomes the collector loop can process without a native timer.
pub(super) enum WaitEvent {
    Timeout,
    Export(CollectorExport),
    #[allow(dead_code)]
    Resume,
    Stopped,
}

pub(super) trait CollectorWait {
    fn wait(&mut self, timeout: Duration, stop: &AtomicBool) -> WaitEvent;
}

struct ReceiverWait<'a> {
    inbox: Option<&'a mpsc::Receiver<CollectorExport>>,
}

impl CollectorWait for ReceiverWait<'_> {
    fn wait(&mut self, timeout: Duration, stop: &AtomicBool) -> WaitEvent {
        if stop.load(Ordering::Relaxed) {
            return WaitEvent::Stopped;
        }
        if let Some(inbox) = self.inbox {
            match inbox.recv_timeout(timeout) {
                Ok(export) => WaitEvent::Export(export),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if stop.load(Ordering::Relaxed) {
                        WaitEvent::Stopped
                    } else {
                        WaitEvent::Timeout
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if !timeout.is_zero() {
                        thread::sleep(timeout);
                    }
                    if stop.load(Ordering::Relaxed) {
                        WaitEvent::Stopped
                    } else {
                        WaitEvent::Timeout
                    }
                }
            }
        } else {
            if !timeout.is_zero() {
                thread::sleep(timeout);
            }
            if stop.load(Ordering::Relaxed) {
                WaitEvent::Stopped
            } else {
                WaitEvent::Timeout
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RecoveryObservation {
    Normal,
    WallClockBackward,
    Resume,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RecoveryPhase {
    Healthy,
    Reconciling,
    Retrying { due: Instant },
}

/// Bounded recovery state machine shared by the production loop and
/// deterministic lifecycle tests. Monotonic deadlines are anchored to the last
/// completed work; wall time never advances monotonic deadlines and a backward
/// wall jump is ignored instead of producing a negative elapsed duration.
struct RecoveryState {
    last_mono: Instant,
    last_wall: SystemTime,
    initial_refresh: Instant,
    last_completed_mono: Option<Instant>,
    requested_refresh: Option<Instant>,
    phase: RecoveryPhase,
    attempt: u32,
    interval: Duration,
    wall_resume_threshold: Duration,
    retry_initial: Duration,
    retry_max: Duration,
}

impl RecoveryState {
    fn new(
        now_mono: Instant,
        now_wall: SystemTime,
        interval: Duration,
        delay_first_poll: bool,
    ) -> Self {
        Self {
            last_mono: now_mono,
            last_wall: now_wall,
            initial_refresh: add_deadline(
                now_mono,
                if delay_first_poll {
                    interval
                } else {
                    Duration::ZERO
                },
            ),
            last_completed_mono: None,
            requested_refresh: None,
            phase: RecoveryPhase::Healthy,
            attempt: 0,
            interval,
            wall_resume_threshold: WALL_RESUME_THRESHOLD,
            retry_initial: RECOVERY_RETRY_INITIAL,
            retry_max: RECOVERY_RETRY_MAX,
        }
    }

    fn observe(&mut self, mono: Instant, wall: SystemTime) -> RecoveryObservation {
        let mono_elapsed = mono.saturating_duration_since(self.last_mono);
        let wall_change = wall.duration_since(self.last_wall);
        self.last_mono = mono;
        self.last_wall = wall;
        let Ok(wall_elapsed) = wall_change else {
            return RecoveryObservation::WallClockBackward;
        };
        let drift = wall_elapsed.abs_diff(mono_elapsed);
        if drift > self.wall_resume_threshold {
            RecoveryObservation::Resume
        } else {
            RecoveryObservation::Normal
        }
    }

    fn refresh_deadline(&self) -> Instant {
        let completed = self
            .last_completed_mono
            .map_or(self.initial_refresh, |done| {
                add_deadline(done, self.interval)
            });
        self.requested_refresh
            .map_or(completed, |requested| requested.min(completed))
    }

    fn refresh_due(&self, now: Instant) -> bool {
        now >= self.refresh_deadline()
    }

    fn request_refresh(&mut self, now: Instant) {
        self.requested_refresh = Some(
            self.requested_refresh
                .map_or(now, |requested| requested.min(now)),
        );
    }

    fn begin_resume(&mut self, now: Instant) {
        self.phase = RecoveryPhase::Reconciling;
        self.request_refresh(now);
    }

    fn retry_deadline(&self) -> Option<Instant> {
        match self.phase {
            RecoveryPhase::Retrying { due } => Some(due),
            RecoveryPhase::Healthy | RecoveryPhase::Reconciling => None,
        }
    }

    fn retry_due(&self, now: Instant) -> bool {
        self.retry_deadline().is_some_and(|due| now >= due)
    }

    fn begin_retry(&mut self, now: Instant) {
        if matches!(self.phase, RecoveryPhase::Retrying { .. }) {
            self.phase = RecoveryPhase::Reconciling;
            self.request_refresh(now);
        }
    }

    fn retry_delay(&self, attempt: u32) -> Duration {
        let factor = 1u32
            .checked_shl(attempt.saturating_sub(1).min(31))
            .unwrap_or(u32::MAX);
        self.retry_initial
            .saturating_mul(factor)
            .min(self.retry_max)
    }

    fn complete_refresh(&mut self, now: Instant, healthy: bool) {
        if matches!(self.phase, RecoveryPhase::Reconciling) {
            if healthy {
                self.phase = RecoveryPhase::Healthy;
                self.attempt = 0;
            } else {
                self.attempt = self.attempt.saturating_add(1);
                let delay = self.retry_delay(self.attempt);
                self.phase = RecoveryPhase::Retrying {
                    due: add_deadline(now, delay),
                };
            }
        }
        self.last_completed_mono = Some(now);
        self.requested_refresh = None;
    }
}

fn add_deadline(base: Instant, duration: Duration) -> Instant {
    base.checked_add(duration).unwrap_or(base)
}

/// Invalidate obsolete watches and live source handles before the next
/// cursor-based poll. The durable store cursor is owned by the kernel/store
/// and is never rewritten here.
fn prepare_resume(collector: &mut ConfiguredCollector) {
    // Process samples are transient evidence; never reuse them across a
    // suspend/wake or collector resume boundary.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    crate::cockpit_host::invalidate_process_cache();
    if let Some(watch) = &collector.watch {
        watch.resume();
    }
    let inflight = collector.starting_sources.clone();
    let live = collector
        .source_ids
        .iter()
        .filter(|id| !inflight.contains(*id))
        .cloned()
        .collect::<Vec<_>>();
    for id in &live {
        collector.kernel.unregister_source_adapter(id);
        collector.pending_sources.remove(id);
        collector.startup_failures.remove(id);
    }
    collector.source_ids.retain(|id| inflight.contains(id));
    // Force the reconciliation scan even for collectors without a watcher.
    collector.next_scan = Instant::now();
}

fn recovery_healthy(report: &CollectionReport, collector: &ConfiguredCollector) -> bool {
    if report.has_failures() {
        return false;
    }
    collector.watch.as_ref().is_none_or(|watch| {
        let status = watch.status();
        !status.unwatchable && !status.overflow
    })
}

struct SourceStartResult {
    source: ExtensionId,
    config: ProcessConfig,
    result: Result<ProcessSource, String>,
}

pub(super) fn run(
    mut collector: ConfiguredCollector,
    interval: Duration,
    delay_first_poll: bool,
    stop: &Arc<AtomicBool>,
    receiver_issue: impl Fn(String) + Clone + Send + 'static,
    private_work: impl FnMut(&ConfiguredCollector),
    report: impl FnMut(CollectionReport) -> Result<(), String>,
) -> Result<WatchReport, String> {
    let runtime_issue = receiver_issue.clone();
    let (receiver, inbox) = match CollectorReceiver::start(Arc::clone(stop), runtime_issue) {
        Ok((receiver, inbox)) => (Some(receiver), Some(inbox)),
        Err(error) => {
            // Another local application/store may use the port. Keep native
            // collection and saved history available, as in the old cockpit.
            receiver_issue(error);
            (None, None)
        }
    };
    let mut wait = ReceiverWait {
        inbox: inbox.as_ref(),
    };
    let outcome = run_loop(
        &mut collector,
        interval,
        delay_first_poll,
        stop,
        &SystemLifecycleClock,
        &mut wait,
        private_work,
        report,
    );

    stop.store(true, Ordering::Relaxed);
    if let Some(inbox) = inbox {
        // Finish already accepted requests before shutting down the socket
        // and releasing the lease, even if a report write failed.
        for export in inbox {
            export.commit(&mut collector.store);
        }
    }
    drop(receiver);
    outcome
}

#[allow(clippy::too_many_arguments)]
fn run_loop<C: LifecycleClock, W: CollectorWait>(
    collector: &mut ConfiguredCollector,
    interval: Duration,
    delay_first_poll: bool,
    stop: &Arc<AtomicBool>,
    clock: &C,
    wait: &mut W,
    mut private_work: impl FnMut(&ConfiguredCollector),
    mut report: impl FnMut(CollectionReport) -> Result<(), String>,
) -> Result<WatchReport, String> {
    let (source_starts, source_start_results) = mpsc::sync_channel::<SourceStartResult>(16);
    let mut cycles = 0;
    let mut had_failures = false;
    let mut recovery =
        RecoveryState::new(clock.monotonic(), clock.wall(), interval, delay_first_poll);
    let mut explicit_resume = false;
    (|| {
        while !stop.load(Ordering::Relaxed) {
            private_work(collector);
            let mut source_started = false;
            while let Ok(result) = source_start_results.try_recv() {
                collector.complete_pending_source_start(
                    result.source,
                    result.config,
                    result.result,
                );
                source_started = true;
            }
            launch_pending_sources(collector, &source_starts);
            let now_mono = clock.monotonic();
            let now_wall = clock.wall();
            let observation = recovery.observe(now_mono, now_wall);
            if source_started {
                recovery.request_refresh(now_mono);
            }
            let resume = explicit_resume || matches!(observation, RecoveryObservation::Resume);
            explicit_resume = false;
            if resume {
                recovery.begin_resume(now_mono);
                prepare_resume(collector);
            }
            if recovery.retry_due(now_mono) {
                recovery.begin_retry(now_mono);
                prepare_resume(collector);
            }
            if recovery.refresh_due(now_mono) || collector.watch_due(now_mono) {
                let current = collector.refresh();
                had_failures |= current.has_failures();
                let completed_mono = clock.monotonic();
                recovery.complete_refresh(completed_mono, recovery_healthy(&current, collector));
                report(current)?;
                cycles += 1;
                launch_pending_sources(collector, &source_starts);
            }
            let now_mono = clock.monotonic();
            let until_refresh = recovery
                .refresh_deadline()
                .saturating_duration_since(now_mono);
            let until_retry = recovery
                .retry_deadline()
                .map_or(Duration::MAX, |due| due.saturating_duration_since(now_mono));
            let until_watch = collector
                .watch_next_deadline()
                .map_or(Duration::MAX, |at| at.saturating_duration_since(now_mono));
            // Bounded sleep also makes signal shutdown and deferred adapter
            // startup observable when there are no exports to wake the loop.
            // Watcher deadlines are bounded by the same loop cap so dirty
            // hints wake the normal admitted refresh early without a scan.
            let wait_for = until_refresh
                .min(until_retry)
                .min(until_watch)
                .min(LOOP_WAIT_CAP);
            match wait.wait(wait_for, stop) {
                WaitEvent::Export(export) => export.commit(&mut collector.store),
                WaitEvent::Resume => explicit_resume = true,
                WaitEvent::Stopped => break,
                WaitEvent::Timeout => {}
            }
        }
        Ok(WatchReport {
            cycles,
            had_failures,
        })
    })()
}

fn launch_pending_sources(
    collector: &mut ConfiguredCollector,
    results: &mpsc::SyncSender<SourceStartResult>,
) {
    for (source, config) in collector.take_pending_source_starts() {
        let worker_config = config.clone();
        let event_config = config.clone();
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
                config,
                Err(format!("start source adapter worker failed: {error}")),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_collector_watch::{CollectorWatch, FakeWatchHandle, WatchConfig};
    use crate::{ConfiguredCollector, ValidatedCollectionConfig, load_collection_config};
    use agenturm_kernel::{Observation, ObservationIdentity, ObservationKind, ObservationStore};
    use agenturm_store::{
        AutomaticRetentionPolicy, RetentionMaintenanceState, Store, WorkspaceAnchor,
        WorkspaceLedger,
    };
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    static NEXT_SCRATCH: AtomicUsize = AtomicUsize::new(0);

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "agenturm-recovery-{label}-{}-{}",
                std::process::id(),
                NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&root).unwrap();
            Self(fs::canonicalize(&root).unwrap_or(root))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct ManualClock {
        state: std::sync::Mutex<ManualClockState>,
    }

    struct ManualClockState {
        mono: Instant,
        wall: SystemTime,
    }

    impl ManualClock {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: std::sync::Mutex::new(ManualClockState {
                    mono: Instant::now(),
                    wall: std::time::UNIX_EPOCH + Duration::from_secs(2_000_000_000),
                }),
            })
        }

        fn advance(&self, mono: Duration, wall: Duration) {
            let mut state = self.state.lock().unwrap();
            state.mono = add_deadline(state.mono, mono);
            state.wall = state.wall.checked_add(wall).unwrap_or(state.wall);
        }

        fn shift_wall_back(&self, delta: Duration) {
            let mut state = self.state.lock().unwrap();
            state.wall = state.wall.checked_sub(delta).unwrap_or(state.wall);
        }
    }

    impl LifecycleClock for ManualClock {
        fn monotonic(&self) -> Instant {
            self.state.lock().unwrap().mono
        }

        fn wall(&self) -> SystemTime {
            self.state.lock().unwrap().wall
        }
    }

    enum ManualEvent {
        Tick,
        Resume,
        Barrier(mpsc::Sender<()>),
        Stop,
    }

    struct ManualWait {
        events: mpsc::Receiver<ManualEvent>,
    }

    impl CollectorWait for ManualWait {
        fn wait(&mut self, _timeout: Duration, stop: &AtomicBool) -> WaitEvent {
            if stop.load(Ordering::Relaxed) {
                return WaitEvent::Stopped;
            }
            match self.events.recv() {
                Ok(ManualEvent::Tick) => {
                    if stop.load(Ordering::Relaxed) {
                        WaitEvent::Stopped
                    } else {
                        WaitEvent::Timeout
                    }
                }
                Ok(ManualEvent::Resume) => WaitEvent::Resume,
                Ok(ManualEvent::Barrier(ack)) => {
                    let _ = ack.send(());
                    WaitEvent::Timeout
                }
                Ok(ManualEvent::Stop) | Err(_) => WaitEvent::Stopped,
            }
        }
    }

    const SYNTHETIC_SOURCE: &str = r#"#!/usr/bin/env python3
import json
import os
import sqlite3
import struct
import sys
from pathlib import Path

path = Path(os.environ["AGENTURM_PLUGIN_SOURCE_ROOT"])
cached_file = None
cached_db = None


def read_exact(size):
    data = sys.stdin.buffer.read(size)
    return data if len(data) == size else None


def read_request():
    prefix = read_exact(4)
    if prefix is None:
        return None
    length = struct.unpack(">I", prefix)[0]
    body = read_exact(length)
    if body is None:
        return None
    return json.loads(body)


def send(value):
    payload = json.dumps(value).encode()
    sys.stdout.buffer.write(struct.pack(">I", len(payload)) + payload)
    sys.stdout.buffer.flush()


def read_end():
    global cached_file, cached_db
    if path.suffix == ".db":
        if cached_db is None:
            if not path.is_file():
                return None
            cached_db = sqlite3.connect(str(path), timeout=1.0)
        try:
            row = cached_db.execute("SELECT COALESCE(MAX(id), 0) FROM events").fetchone()
            return int(row[0]) if row else 0
        except Exception:
            return None
    if cached_file is None:
        try:
            cached_file = open(path, "rb")
        except OSError:
            return None
    try:
        cached_file.seek(0)
        return int(cached_file.read().decode().strip() or "0")
    except Exception:
        return None


while True:
    request = read_request()
    if request is None:
        break
    kind = request.get("type")
    if kind == "hello":
        send({
            "type": "hello_ack",
            "protocol": 1,
            "plugin_id": "fixture.source",
            "features": ["source-adapter/1", "configured-root/1"],
        })
    elif kind == "poll":
        cursor = int(request["cursor"] or 0)
        end = read_end()
        if end is None or end < cursor:
            end = cursor
        max_records = min(int(request.get("max_records", 256)), 256)
        if end - cursor > max_records:
            end = cursor + max_records
        records = [{
            "event_id": f"recovery-{number}",
            "revision": 0,
            "time_ns": str(1_700_000_000_000_000_000 + number),
            "identity": {"session_id": "recovery-session"},
            "kind": "usage",
            "payload": {"input_tokens": number},
        } for number in range(cursor + 1, end + 1)]
        send({
            "type": "batch",
            "protocol": 1,
            "source_id": request["source_id"],
            "cursor": str(end),
            "records": records,
        })
    elif kind == "ack":
        pass
    elif kind == "stop":
        break
    else:
        break
"#;

    fn python_available() -> bool {
        Command::new("python3")
            .args(["-c", "import sys; sys.exit(sys.version_info < (3, 10))"])
            .output()
            .is_ok_and(|output| output.status.success())
    }

    fn write_synthetic_plugin(root: &Path) -> PathBuf {
        let host = root.join("recovery_fixture.py");
        fs::write(&host, SYNTHETIC_SOURCE).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&host, fs::Permissions::from_mode(0o700)).unwrap();
        }
        host
    }

    fn follow_config(root: &Path, target_root: &Path, shape: &str, host: &Path) -> PathBuf {
        let digest = format!("{:x}", Sha256::digest(fs::read(host).unwrap()));
        let catalog = root.join("plugins.json");
        fs::write(
            &catalog,
            serde_json::to_vec(&json!({
                "version": 1,
                "plugins": [{
                    "plugin_id": "fixture.source",
                    "adapter": host,
                    "sha256": digest,
                    "protocol": 1,
                    "features": ["source-adapter/1", "configured-root/1"],
                    "observation_format": "agenturm-observations/1",
                    "discovery": {
                        "namespace": "fixture",
                        "root_env": null,
                        "default_root": "fixture",
                        "macos_default_root": null,
                        "env_suffix": "",
                        "fallback_base_env": null,
                        "fallback_suffix": "",
                        "shape": shape,
                    },
                }],
            }))
            .unwrap(),
        )
        .unwrap();
        let config = root.join("sources.json");
        fs::write(
            &config,
            serde_json::to_vec(&json!({
                "version": 2,
                "plugin_host": host,
                "plugin_catalog": catalog,
                "follow": {
                    "targets": [{
                        "namespace": "fixture",
                        "plugin_id": "fixture.source",
                        "root": target_root,
                        "shape": shape,
                    }],
                    "sessions_per_harness": 4,
                },
            }))
            .unwrap(),
        )
        .unwrap();
        config
    }

    fn open_synthetic_collector(
        config_path: &Path,
        database: &Path,
        stop: &Arc<AtomicBool>,
        watch_config: WatchConfig,
    ) -> (ConfiguredCollector, FakeWatchHandle) {
        let config = load_collection_config(config_path).unwrap();
        let roots: Vec<PathBuf> = config
            .follow
            .as_ref()
            .map(|follow| {
                follow
                    .selection
                    .roots()
                    .map(|root| root.to_path_buf())
                    .collect()
            })
            .unwrap_or_default();
        let store = Store::open_collector(database).unwrap();
        let mut collector =
            ConfiguredCollector::with_store(config, database.to_path_buf(), store, Some(stop))
                .unwrap();
        let (watch, events) = CollectorWatch::fake(&roots, watch_config);
        collector.watch = Some(watch);
        (collector, events)
    }

    fn observation_count(collector: &ConfiguredCollector) -> usize {
        collector.store.observations().unwrap().len()
    }

    fn cursor(collector: &ConfiguredCollector, source_id: &str) -> String {
        collector
            .store
            .source_cursor(source_id)
            .unwrap()
            .unwrap_or_default()
    }

    fn long_watch() -> WatchConfig {
        WatchConfig {
            coalesce: Duration::ZERO,
            fallback_interval: Duration::from_secs(3_600),
            force_fallback: true,
        }
    }

    #[test]
    fn recovery_state_uses_completed_work_and_ignores_backward_wall_shifts() {
        let mono = Instant::now();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000);
        let interval = Duration::from_secs(5);
        let mut state = RecoveryState::new(mono, wall, interval, true);
        assert_eq!(
            state.observe(
                mono + Duration::from_millis(25),
                wall + Duration::from_millis(25)
            ),
            RecoveryObservation::Normal
        );
        assert!(!state.refresh_due(mono + Duration::from_millis(25)));
        assert_eq!(state.refresh_deadline(), add_deadline(mono, interval));

        let backward = wall.checked_sub(Duration::from_secs(3_600)).unwrap();
        assert_eq!(
            state.observe(mono + Duration::from_millis(50), backward),
            RecoveryObservation::WallClockBackward
        );
        assert_eq!(state.refresh_deadline(), add_deadline(mono, interval));
        assert!(!state.retry_due(mono + Duration::from_millis(50)));

        state.complete_refresh(mono + Duration::from_millis(50), true);
        assert_eq!(
            state.refresh_deadline(),
            add_deadline(mono + Duration::from_millis(50), interval)
        );

        let long_sleep = wall.checked_add(Duration::from_secs(3_600)).unwrap();
        assert_eq!(
            state.observe(mono + Duration::from_millis(60), long_sleep),
            RecoveryObservation::Resume
        );
        state.begin_resume(mono + Duration::from_millis(100));
        state.begin_resume(mono + Duration::from_millis(101));
        assert!(state.refresh_due(mono + Duration::from_millis(100)));
        assert_eq!(state.refresh_deadline(), mono + Duration::from_millis(100));

        state.complete_refresh(mono + Duration::from_millis(100), false);
        assert_eq!(
            state.phase,
            RecoveryPhase::Retrying {
                due: mono + Duration::from_millis(1_100)
            }
        );
        assert!(!state.retry_due(mono + Duration::from_millis(1_099)));
        assert!(state.retry_due(mono + Duration::from_millis(1_100)));
        state.begin_retry(mono + Duration::from_millis(1_100));
        state.complete_refresh(mono + Duration::from_millis(1_100), false);
        assert_eq!(
            state.phase,
            RecoveryPhase::Retrying {
                due: mono + Duration::from_millis(3_100)
            }
        );
        assert_eq!(state.retry_delay(1), Duration::from_secs(1));
        assert_eq!(state.retry_delay(2), Duration::from_secs(2));
        assert_eq!(state.retry_delay(20), Duration::from_secs(30));
    }

    #[test]
    fn long_sleep_writes_arrive_once_after_resume_and_backward_shift_does_not_wake() {
        if !python_available() {
            eprintln!("skipping synthetic recovery fixture: Python 3.10+ is unavailable");
            return;
        }
        let scratch = Scratch::new("sleep");
        let workspace = scratch.path().join("workspace");
        let sessions = workspace.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let session = sessions.join("session.jsonl");
        fs::write(&session, "1").unwrap();
        let host = write_synthetic_plugin(scratch.path());
        let config_path = follow_config(scratch.path(), &sessions, "jsonl_tree", &host);
        let state = scratch.path().join("state");
        fs::create_dir_all(&state).unwrap();
        let database = state.join("history.sqlite");
        let stop = Arc::new(AtomicBool::new(false));
        let (mut collector, _events) =
            open_synthetic_collector(&config_path, &database, &stop, long_watch());
        let clock = ManualClock::new();
        let thread_clock = Arc::clone(&clock);
        let (events, event_rx) = mpsc::channel();
        let (reports, report_rx) = mpsc::channel();
        let worker_stop = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            let mut wait = ManualWait { events: event_rx };
            run_loop(
                &mut collector,
                Duration::from_secs(1),
                false,
                &worker_stop,
                thread_clock.as_ref(),
                &mut wait,
                |_| {},
                move |report| {
                    reports
                        .send(report.summary)
                        .map_err(|error| error.to_string())
                },
            )
        });

        let first = report_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("initial collection report");
        assert!(first.contains("committed 1 observation"), "{first}");

        // Suspend: monotonic time pauses while the wall clock advances and new
        // records are written by another process.
        fs::write(&session, "4").unwrap();
        clock.advance(Duration::ZERO, Duration::from_secs(3_600));
        events.send(ManualEvent::Tick).unwrap();
        let second = report_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("resume reconciliation report");
        assert!(second.contains("committed 3 observation"), "{second}");

        // Repeated resume coalesces into one bounded reconciliation with no
        // replayed timer ticks or duplicate records.
        events.send(ManualEvent::Resume).unwrap();
        let third = report_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("repeated resume report");
        assert!(!third.contains("committed 4"), "{third}");

        // A backward wall clock shift is not a sleep and must not force a
        // reconciliation before the monotonic deadline.
        clock.shift_wall_back(Duration::from_secs(3_600));
        events.send(ManualEvent::Tick).unwrap();
        let (barrier_tx, barrier_rx) = mpsc::channel();
        events.send(ManualEvent::Barrier(barrier_tx)).unwrap();
        barrier_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("collector processed backward clock tick");
        assert!(
            report_rx.try_recv().is_err(),
            "backward wall shift triggered an early refresh"
        );

        fs::write(&session, "5").unwrap();
        clock.advance(Duration::from_secs(1), Duration::from_secs(1));
        events.send(ManualEvent::Tick).unwrap();
        let fourth = report_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("monotonic refresh report");
        assert!(fourth.contains("committed 1 observation"), "{fourth}");

        stop.store(true, Ordering::Relaxed);
        events.send(ManualEvent::Stop).unwrap();
        let watch_report = worker.join().unwrap().unwrap();
        assert_eq!(watch_report.cycles, 4);
        assert!(!watch_report.had_failures);

        let reader = Store::open_read_only(&database).unwrap();
        let rows = reader.observations().unwrap();
        assert_eq!(rows.len(), 5);
        let source_id = rows[0].0.clone();
        assert_eq!(
            reader.source_cursor(&source_id).unwrap().as_deref(),
            Some("5")
        );
    }

    #[test]
    fn denied_root_stays_denied_and_recovers_once_after_permissions_return() {
        if !python_available() {
            eprintln!("skipping synthetic recovery fixture: Python 3.10+ is unavailable");
            return;
        }
        let scratch = Scratch::new("denied");
        let workspace = scratch.path().join("workspace");
        let sessions = workspace.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let session = sessions.join("session.jsonl");
        fs::write(&session, "1").unwrap();
        let host = write_synthetic_plugin(scratch.path());
        let config_path = follow_config(scratch.path(), &sessions, "jsonl_tree", &host);
        let state = scratch.path().join("state");
        fs::create_dir_all(&state).unwrap();
        let database = state.join("history.sqlite");
        let stop = Arc::new(AtomicBool::new(false));
        let (mut collector, _events) =
            open_synthetic_collector(&config_path, &database, &stop, long_watch());
        let first = collector.refresh();
        assert!(first.summary.contains("committed 1 observation"));
        assert_eq!(observation_count(&collector), 1);
        let source_id = collector.source_ids.first().unwrap().as_str().to_owned();
        assert_eq!(cursor(&collector, &source_id), "1");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&sessions, fs::Permissions::from_mode(0o000)).unwrap();
            if fs::read_dir(&sessions).is_ok() {
                fs::set_permissions(&sessions, fs::Permissions::from_mode(0o700)).unwrap();
                eprintln!("skipping permission-denial assertion for a privileged user");
                return;
            }
            let mono = Instant::now();
            let wall = SystemTime::now();
            let mut recovery = RecoveryState::new(mono, wall, Duration::from_secs(60), false);
            recovery.complete_refresh(mono, true);
            recovery.begin_resume(mono);
            prepare_resume(&mut collector);
            let denied = collector.refresh();
            recovery.complete_refresh(mono, recovery_healthy(&denied, &collector));
            assert!(matches!(
                recovery.phase,
                RecoveryPhase::Retrying { due } if due == mono + Duration::from_secs(1)
            ));
            assert_eq!(observation_count(&collector), 1);
            assert_eq!(cursor(&collector, &source_id), "1");
            let reader = Store::open_read_only(&database).unwrap();
            assert_eq!(reader.observations().unwrap().len(), 1);

            let retry_due = match recovery.phase {
                RecoveryPhase::Retrying { due } => due,
                _ => unreachable!(),
            };
            recovery.begin_retry(retry_due);
            prepare_resume(&mut collector);
            let still_denied = collector.refresh();
            recovery.complete_refresh(retry_due, recovery_healthy(&still_denied, &collector));
            assert!(matches!(
                recovery.phase,
                RecoveryPhase::Retrying { due } if due == retry_due + Duration::from_secs(2)
            ));
            assert_eq!(observation_count(&collector), 1);
            assert_eq!(cursor(&collector, &source_id), "1");

            fs::set_permissions(&sessions, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(&session, "2").unwrap();
            let recovered_due = match recovery.phase {
                RecoveryPhase::Retrying { due } => due,
                _ => unreachable!(),
            };
            recovery.begin_retry(recovered_due);
            prepare_resume(&mut collector);
            let recovered = collector.refresh();
            assert!(
                recovered.summary.contains("committed 1 observation"),
                "{}",
                recovered.summary
            );
            recovery.complete_refresh(recovered_due, recovery_healthy(&recovered, &collector));
            assert_eq!(recovery.phase, RecoveryPhase::Healthy);
            assert_eq!(observation_count(&collector), 2);
            assert_eq!(cursor(&collector, &source_id), "2");

            collector.request_watch_rescan();
            let _ = collector.refresh();
            assert_eq!(observation_count(&collector), 2);
            assert_eq!(cursor(&collector, &source_id), "2");
        }
    }

    #[test]
    fn resume_resets_stale_source_handle_after_jsonl_rotation() {
        if !python_available() {
            eprintln!("skipping synthetic recovery fixture: Python 3.10+ is unavailable");
            return;
        }
        let scratch = Scratch::new("rotation");
        let sessions = scratch.path().join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let session = sessions.join("session.jsonl");
        fs::write(&session, "1").unwrap();
        let host = write_synthetic_plugin(scratch.path());
        let config_path = follow_config(scratch.path(), &sessions, "jsonl_tree", &host);
        let state = scratch.path().join("state");
        fs::create_dir_all(&state).unwrap();
        let database = state.join("history.sqlite");
        let stop = Arc::new(AtomicBool::new(false));
        let (mut collector, _events) =
            open_synthetic_collector(&config_path, &database, &stop, long_watch());
        let _ = collector.refresh();
        assert_eq!(observation_count(&collector), 1);
        let source_id = collector.source_ids.first().unwrap().as_str().to_owned();
        assert_eq!(cursor(&collector, &source_id), "1");

        // Rotate while the adapter still holds its old file descriptor.
        fs::rename(&session, sessions.join("session.jsonl.old")).unwrap();
        fs::write(&session, "3").unwrap();
        prepare_resume(&mut collector);
        let report = collector.refresh();
        assert!(
            report.summary.contains("committed 2 observation"),
            "{}",
            report.summary
        );
        assert_eq!(observation_count(&collector), 3);
        assert_eq!(cursor(&collector, &source_id), "3");

        collector.request_watch_rescan();
        let _ = collector.refresh();
        assert_eq!(observation_count(&collector), 3);
        assert_eq!(cursor(&collector, &source_id), "3");
    }

    #[test]
    fn resume_recovers_sqlite_wal_checkpoint_without_duplicates() {
        if !python_available() {
            eprintln!("skipping synthetic recovery fixture: Python 3.10+ is unavailable");
            return;
        }
        let scratch = Scratch::new("wal");
        let workspace = scratch.path().join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let database_path = workspace.join("opencode.db");
        let writer = rusqlite::Connection::open(&database_path).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; \
                 CREATE TABLE events(id INTEGER PRIMARY KEY); INSERT INTO events VALUES (1);",
            )
            .unwrap();
        let host = write_synthetic_plugin(scratch.path());
        let config_path = follow_config(scratch.path(), &database_path, "sqlite_file", &host);
        let state = scratch.path().join("state");
        fs::create_dir_all(&state).unwrap();
        let database = state.join("history.sqlite");
        let stop = Arc::new(AtomicBool::new(false));
        let (mut collector, _events) =
            open_synthetic_collector(&config_path, &database, &stop, long_watch());
        let _ = collector.refresh();
        assert_eq!(observation_count(&collector), 1);
        let source_id = collector.source_ids.first().unwrap().as_str().to_owned();
        assert_eq!(cursor(&collector, &source_id), "1");

        writer
            .execute_batch("INSERT INTO events VALUES (2); INSERT INTO events VALUES (3);")
            .unwrap();
        writer
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        prepare_resume(&mut collector);
        let report = collector.refresh();
        assert!(
            report.summary.contains("committed 2 observation"),
            "{}",
            report.summary
        );
        assert_eq!(observation_count(&collector), 3);
        assert_eq!(cursor(&collector, &source_id), "3");

        collector.request_watch_rescan();
        let _ = collector.refresh();
        assert_eq!(observation_count(&collector), 3);
        assert_eq!(cursor(&collector, &source_id), "3");
        drop(writer);
    }

    #[test]
    fn offline_volume_retry_waits_for_deadline_and_cancels_while_pending() {
        if !python_available() {
            eprintln!("skipping synthetic recovery fixture: Python 3.10+ is unavailable");
            return;
        }
        let scratch = Scratch::new("offline");
        let workspace = scratch.path().join("workspace");
        let sessions = workspace.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let session = sessions.join("session.jsonl");
        fs::write(&session, "1").unwrap();
        let host = write_synthetic_plugin(scratch.path());
        let config_path = follow_config(scratch.path(), &sessions, "jsonl_tree", &host);
        let state = scratch.path().join("state");
        fs::create_dir_all(&state).unwrap();
        let database = state.join("history.sqlite");
        let stop = Arc::new(AtomicBool::new(false));
        let (mut collector, _events) =
            open_synthetic_collector(&config_path, &database, &stop, long_watch());
        let clock = ManualClock::new();
        let thread_clock = Arc::clone(&clock);
        let (events, event_rx) = mpsc::channel();
        let (reports, report_rx) = mpsc::channel();
        let worker_stop = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            let mut wait = ManualWait { events: event_rx };
            run_loop(
                &mut collector,
                Duration::from_secs(60),
                false,
                &worker_stop,
                thread_clock.as_ref(),
                &mut wait,
                |_| {},
                move |report| {
                    reports
                        .send(report.summary)
                        .map_err(|error| error.to_string())
                },
            )
        });

        let first = report_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("initial collection report");
        assert!(first.contains("committed 1 observation"), "{first}");
        let source_id = {
            let reader = Store::open_read_only(&database).unwrap();
            reader.observations().unwrap()[0].0.clone()
        };

        // Remove the whole volume path so the watcher cannot reauthorize it.
        fs::remove_dir_all(&workspace).unwrap();
        clock.advance(Duration::ZERO, Duration::from_secs(3_600));
        events.send(ManualEvent::Tick).unwrap();
        let offline = report_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("offline reconciliation report");
        assert!(!offline.contains("committed"), "{offline}");

        // History remains readable while recovery is waiting for its backoff
        // deadline.
        let reader = Store::open_read_only(&database).unwrap();
        assert_eq!(reader.observations().unwrap().len(), 1);
        assert_eq!(
            reader.source_cursor(&source_id).unwrap().as_deref(),
            Some("1")
        );

        stop.store(true, Ordering::Relaxed);
        events.send(ManualEvent::Stop).unwrap();
        let watch_report = worker.join().unwrap().unwrap();
        assert_eq!(watch_report.cycles, 2);
    }

    const B05_DAY_NS: u64 = 86_400 * 1_000_000_000;
    static B05_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct B05EnvGuard {
        previous: Option<std::ffi::OsString>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl B05EnvGuard {
        fn set(enabled: bool) -> Self {
            let lock = B05_ENV_LOCK
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let previous = std::env::var_os(BOUNDED_MAINTENANCE_OPT_IN_ENV);
            if enabled {
                unsafe { std::env::set_var(BOUNDED_MAINTENANCE_OPT_IN_ENV, "1") };
            } else {
                unsafe { std::env::remove_var(BOUNDED_MAINTENANCE_OPT_IN_ENV) };
            }
            Self {
                previous,
                _lock: lock,
            }
        }
    }

    impl Drop for B05EnvGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => unsafe {
                    std::env::set_var(BOUNDED_MAINTENANCE_OPT_IN_ENV, value);
                },
                None => unsafe { std::env::remove_var(BOUNDED_MAINTENANCE_OPT_IN_ENV) },
            }
        }
    }

    fn b05_now_ns() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
    }

    fn b05_empty_config(root: &Path) -> ValidatedCollectionConfig {
        ValidatedCollectionConfig {
            provider_display_names: std::collections::BTreeMap::new(),
            roster_formats: std::collections::BTreeMap::new(),
            plugin_host: root.join("plugin-host"),
            sources: Vec::new(),
            follow: None,
            native_scope: None,
            host_capture: None,
        }
    }

    fn b05_open_collector(db: &Path, root: &Path, stop: &Arc<AtomicBool>) -> ConfiguredCollector {
        let store = Store::open_collector(db).unwrap();
        ConfiguredCollector::with_local_store(
            b05_empty_config(root),
            db.to_path_buf(),
            store,
            Some(stop),
        )
        .unwrap()
    }

    fn b05_seed_observations(store: &mut Store, count: usize, session: &str, observed_at: u64) {
        let mut start = 0;
        let mut chunk = 0;
        while start < count {
            let end = (start + 400).min(count);
            let rows: Vec<Observation> = (start..end)
                .map(|index| Observation {
                    harness_id: ExtensionId::parse("harness.fixture").unwrap(),
                    event_id: format!("{session}-event-{index}"),
                    revision: 0,
                    identity: ObservationIdentity::session(session),
                    observed_at_unix_ns: observed_at + index as u64,
                    kind: ObservationKind::SessionStarted,
                })
                .collect();
            let expected = store.source_cursor("harness.fixture").unwrap();
            let next = format!("{session}-cursor-{chunk}");
            store
                .commit("harness.fixture", expected.as_deref(), &next, &rows)
                .unwrap();
            start = end;
            chunk += 1;
        }
    }

    fn b05_prepare_policy_store(db: &Path, old_count: usize, session: &str, now: u64) -> String {
        let mut store = Store::open_collector(db).unwrap();
        let history_identity = store.history_identity().unwrap();
        b05_seed_observations(&mut store, old_count, session, now - 60 * B05_DAY_NS);
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(30 * B05_DAY_NS),
            })
            .unwrap();
        history_identity
    }

    fn b05_install_empty_protection_schema(db: &Path, history_identity: &str) {
        let workspace = WorkspaceLedger::open(db).unwrap();
        let task = workspace
            .create_task(None, "Synthetic fixture initialization", "fixture only")
            .unwrap();
        assert!(workspace.delete_task(task.id).unwrap());
        drop(workspace);

        let sidecar = PathBuf::from(format!("{}.workspace.sqlite", db.display()));
        let connection = rusqlite::Connection::open(sidecar).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE agenturm_e07_protection_meta (
                    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                    history_identity TEXT NOT NULL CHECK (typeof(history_identity) = 'text' AND length(history_identity) = 32),
                    schema_version INTEGER NOT NULL CHECK (schema_version = 1)
                 );
                 CREATE TABLE agenturm_e07_evidence_pins (
                    pin_id INTEGER PRIMARY KEY AUTOINCREMENT,
                    history_identity TEXT NOT NULL CHECK (typeof(history_identity) = 'text' AND length(history_identity) = 32),
                    source_id TEXT NOT NULL,
                    session_id TEXT NOT NULL,
                    worker_key TEXT NOT NULL,
                    turn_key TEXT NOT NULL,
                    event_id TEXT NOT NULL,
                    revision INTEGER NOT NULL CHECK (revision >= 0 AND revision <= 4294967295),
                    history_sequence INTEGER NOT NULL CHECK (history_sequence > 0),
                    event_digest BLOB NOT NULL CHECK (typeof(event_digest) = 'blob' AND length(event_digest) = 32),
                    created_at_unix_ns INTEGER NOT NULL CHECK (created_at_unix_ns > 0),
                    UNIQUE(history_identity, source_id, session_id, worker_key, turn_key, event_id, revision)
                 );
                 CREATE INDEX agenturm_e07_evidence_pins_by_scope
                    ON agenturm_e07_evidence_pins(history_identity, source_id, session_id, worker_key, turn_key);",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO agenturm_e07_protection_meta VALUES (1, ?1, 1)",
                [history_identity],
            )
            .unwrap();
    }

    #[test]
    fn v2_b05_collector_tick_is_disabled_without_opt_in() {
        let _env = B05EnvGuard::set(false);
        let scratch = Scratch::new("b05-disabled");
        let db = scratch.path().join("history.sqlite");
        let now = b05_now_ns();
        b05_prepare_policy_store(&db, 1201, "disabled-session", now);
        let mut sidecar = db.as_os_str().to_os_string();
        sidecar.push(".workspace.sqlite");
        let sidecar = PathBuf::from(sidecar);
        fs::write(&sidecar, b"not a sqlite workspace sidecar").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let mut collector = b05_open_collector(&db, scratch.path(), &stop);
        let report = collector.refresh();
        assert!(!report.has_failures(), "{}", report.summary);
        assert_eq!(observation_count(&collector), 1201);
        assert!(
            collector
                .store
                .retention_maintenance_status()
                .unwrap()
                .is_none()
        );
        assert_eq!(
            collector
                .store
                .automatic_retention_status()
                .unwrap()
                .cutoff_unix_ns,
            0
        );
    }

    #[test]
    fn v2_b05_collector_tick_advances_one_bounded_batch_per_opportunity() {
        let _env = B05EnvGuard::set(true);
        let scratch = Scratch::new("b05-batch");
        let db = scratch.path().join("history.sqlite");
        let now = b05_now_ns();
        let history_identity = b05_prepare_policy_store(&db, 1201, "batch-session", now);
        b05_install_empty_protection_schema(&db, &history_identity);
        {
            let mut store = Store::open_collector(&db).unwrap();
            b05_seed_observations(&mut store, 1, "recent-session", now - 3_600_000_000_000);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let mut collector = b05_open_collector(&db, scratch.path(), &stop);

        let first = collector.refresh();
        assert!(!first.has_failures(), "{}", first.summary);
        assert_eq!(observation_count(&collector), 702);
        let status = collector
            .store
            .retention_maintenance_status()
            .unwrap()
            .unwrap();
        assert_eq!(status.state, RetentionMaintenanceState::Active);
        assert_eq!(status.batches_committed, 1);
        assert_eq!(status.removed_observations, 500);
        assert!(status.cursor.is_some());

        let second = collector.refresh();
        assert!(!second.has_failures(), "{}", second.summary);
        assert_eq!(observation_count(&collector), 202);
        let status = collector
            .store
            .retention_maintenance_status()
            .unwrap()
            .unwrap();
        assert_eq!(status.state, RetentionMaintenanceState::Active);
        assert_eq!(status.batches_committed, 2);
        assert_eq!(status.removed_observations, 1000);

        let third = collector.refresh();
        assert!(!third.has_failures(), "{}", third.summary);
        assert_eq!(observation_count(&collector), 1);
        let status = collector
            .store
            .retention_maintenance_status()
            .unwrap()
            .unwrap();
        assert_eq!(status.state, RetentionMaintenanceState::Completed);
        assert_eq!(status.batches_committed, 3);
        assert_eq!(status.removed_observations, 1201);
        assert!(
            collector
                .store
                .automatic_retention_status()
                .unwrap()
                .cutoff_unix_ns
                > 0
        );
        let remaining = collector.store.observations().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].1.event_id, "recent-session-event-0");
    }

    #[test]
    fn v2_b05_collector_tick_skips_under_failure_pressure() {
        let _env = B05EnvGuard::set(true);
        let scratch = Scratch::new("b05-pressure");
        let db = scratch.path().join("history.sqlite");
        let now = b05_now_ns();
        let history_identity = b05_prepare_policy_store(&db, 1201, "pressure-session", now);
        b05_install_empty_protection_schema(&db, &history_identity);
        let stop = Arc::new(AtomicBool::new(false));
        let mut collector = b05_open_collector(&db, scratch.path(), &stop);
        let pressure_source = ExtensionId::parse("harness.pressure").unwrap();
        collector.source_ids.push(pressure_source.clone());
        collector.startup_failures.insert(
            pressure_source.clone(),
            "simulated collector pressure".into(),
        );

        let pressured = collector.refresh();
        assert!(pressured.has_failures());
        assert_eq!(observation_count(&collector), 1201);
        assert!(
            collector
                .store
                .retention_maintenance_status()
                .unwrap()
                .is_none()
        );

        collector.source_ids.pop();
        collector.startup_failures.clear();
        let resumed = collector.refresh();
        assert!(!resumed.has_failures(), "{}", resumed.summary);
        assert_eq!(observation_count(&collector), 701);
        let status = collector
            .store
            .retention_maintenance_status()
            .unwrap()
            .unwrap();
        assert_eq!(status.state, RetentionMaintenanceState::Active);
        assert_eq!(status.removed_observations, 500);
    }

    #[test]
    fn v2_b05_collector_tick_skips_under_pending_index_backfill_pressure() {
        let _env = B05EnvGuard::set(true);
        let scratch = Scratch::new("b05-index-pressure");
        let db = scratch.path().join("history.sqlite");
        let now = b05_now_ns();
        let history_identity = b05_prepare_policy_store(&db, 1201, "index-pressure-session", now);
        b05_install_empty_protection_schema(&db, &history_identity);
        let stop = Arc::new(AtomicBool::new(false));
        let mut collector = b05_open_collector(&db, scratch.path(), &stop);
        collector.catalog_maintenance = Some(|_| Ok(false));

        let pressured = collector.refresh();
        assert!(!pressured.has_failures(), "{}", pressured.summary);
        assert_eq!(observation_count(&collector), 1201);
        assert!(
            collector
                .store
                .retention_maintenance_status()
                .unwrap()
                .is_none()
        );
        assert_eq!(
            collector
                .store
                .automatic_retention_status()
                .unwrap()
                .cutoff_unix_ns,
            0
        );

        collector.catalog_maintenance = Some(|_| Ok(true));
        let resumed = collector.refresh();
        assert!(!resumed.has_failures(), "{}", resumed.summary);
        assert_eq!(observation_count(&collector), 701);
        let status = collector
            .store
            .retention_maintenance_status()
            .unwrap()
            .unwrap();
        assert_eq!(status.state, RetentionMaintenanceState::Active);
        assert_eq!(status.removed_observations, 500);
    }

    #[test]
    fn v2_b05_collector_tick_waits_for_real_index_backfill_before_bounded_retention() {
        let _env = B05EnvGuard::set(true);
        let scratch = Scratch::new("b05-real-index-pressure");
        let db = scratch.path().join("history.sqlite");
        let now = b05_now_ns();
        let history_identity =
            b05_prepare_policy_store(&db, 4097, "real-index-pressure-session", now);
        b05_install_empty_protection_schema(&db, &history_identity);
        let connection = rusqlite::Connection::open(&db).unwrap();
        let session_end: String = connection
            .query_row(
                "SELECT json_array(session_id, observed_at_unix_ns, event_id, revision, rowid)
                 FROM agenturm_observations
                 WHERE session_id IS NOT NULL
                 ORDER BY session_id DESC, observed_at_unix_ns DESC, event_id DESC,
                          revision DESC, rowid DESC
                 LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let request_end: String = connection
            .query_row(
                "SELECT json_array(source_id, event_id, revision)
                 FROM agenturm_observations
                 ORDER BY source_id DESC, event_id DESC, revision DESC
                 LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        connection
            .execute(
                "UPDATE agenturm_session_catalog_state
                 SET ready = 0, legacy_watermark = 0, position = NULL, end_position = ?1
                 WHERE singleton = 1",
                [&session_end],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE agenturm_request_index_state
                 SET ready = 0, ready_from = 0, legacy_watermark = 0,
                     position = NULL, end_position = ?1
                 WHERE singleton = 1",
                [&request_end],
            )
            .unwrap();
        drop(connection);
        let stop = Arc::new(AtomicBool::new(false));
        let mut collector = b05_open_collector(&db, scratch.path(), &stop);
        assert!(collector.catalog_maintenance.is_some());

        for tick in 1..=32 {
            let report = collector.refresh();
            assert!(!report.has_failures(), "tick {tick}: {}", report.summary);
            assert_eq!(observation_count(&collector), 4097, "tick {tick}");
            assert!(
                collector
                    .store
                    .retention_maintenance_status()
                    .unwrap()
                    .is_none(),
                "tick {tick}"
            );
            assert_eq!(
                collector
                    .store
                    .automatic_retention_status()
                    .unwrap()
                    .cutoff_unix_ns,
                0,
                "tick {tick}"
            );
        }

        // The catalog step has a 50 ms wall budget. CI contention can make the
        // 4,097-row indexes need more than one retry tick even though each
        // individual batch succeeds. Keep the behavioral assertion exact but
        // avoid assuming the scheduler receives a fixed amount of CPU time.
        for tick in 33..=96 {
            let resumed = collector.refresh();
            assert!(!resumed.has_failures(), "tick {tick}: {}", resumed.summary);
            if collector.catalog_maintenance.is_none() {
                break;
            }
            assert_eq!(observation_count(&collector), 4097, "tick {tick}");
            assert!(
                collector
                    .store
                    .retention_maintenance_status()
                    .unwrap()
                    .is_none(),
                "tick {tick}"
            );
        }
        assert!(collector.catalog_maintenance.is_none());
        assert_eq!(observation_count(&collector), 3597);
        let status = collector
            .store
            .retention_maintenance_status()
            .unwrap()
            .unwrap();
        assert_eq!(status.state, RetentionMaintenanceState::Active);
        assert_eq!(status.removed_observations, 500);
    }

    #[test]
    fn v2_b05_collector_tick_preserves_saved_task_protection() {
        let _env = B05EnvGuard::set(true);
        let scratch = Scratch::new("b05-saved");
        let db = scratch.path().join("history.sqlite");
        let now = b05_now_ns();
        b05_prepare_policy_store(&db, 24, "protected-session", now);
        let ledger = WorkspaceLedger::open(&db).unwrap();
        ledger
            .create_task(
                Some(&WorkspaceAnchor {
                    harness_id: ExtensionId::parse("harness.fixture").unwrap(),
                    session_id: "protected-session".into(),
                    worker_id: None,
                    turn_id: None,
                }),
                "Protected saved task",
                "Keep this evidence",
            )
            .unwrap();
        drop(ledger);
        let stop = Arc::new(AtomicBool::new(false));
        let mut collector = b05_open_collector(&db, scratch.path(), &stop);
        let report = collector.refresh();
        assert!(!report.has_failures(), "{}", report.summary);
        assert_eq!(observation_count(&collector), 24);
        assert!(
            collector
                .store
                .retention_maintenance_status()
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn v2_b05_collector_tick_preserves_pending_request_protection() {
        let _env = B05EnvGuard::set(true);
        let scratch = Scratch::new("b05-pending");
        let db = scratch.path().join("history.sqlite");
        let now = b05_now_ns();
        b05_prepare_policy_store(&db, 16, "pending-session", now);
        let connection = rusqlite::Connection::open(&db).unwrap();
        connection
            .execute(
                "INSERT INTO agenturm_request_index
                 (source_id, session_id, event_id, revision, observed_at_unix_ns,
                  turn_id, worker_id, kind, reason, request_id, valid_from, valid_until)
                 VALUES (?1, ?2, ?3, 0, 1, NULL, NULL, 'approval',
                         'native_approval_request', NULL, 0, NULL)",
                rusqlite::params!["harness.fixture", "pending-session", "pending-event"],
            )
            .unwrap();
        drop(connection);
        let stop = Arc::new(AtomicBool::new(false));
        let mut collector = b05_open_collector(&db, scratch.path(), &stop);
        let report = collector.refresh();
        assert!(!report.has_failures(), "{}", report.summary);
        assert_eq!(observation_count(&collector), 16);
        assert!(
            collector
                .store
                .retention_maintenance_status()
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn v2_b05_collector_tick_preserves_pinned_evidence_protection() {
        let _env = B05EnvGuard::set(true);
        let scratch = Scratch::new("b05-pin");
        let db = scratch.path().join("history.sqlite");
        let now = b05_now_ns();
        let history_identity = b05_prepare_policy_store(&db, 8, "pin-session", now);
        let ledger = WorkspaceLedger::open(&db).unwrap();
        ledger
            .create_task(None, "Bootstrap sidecar", "Remove after schema creation")
            .unwrap();
        drop(ledger);
        let mut sidecar_path = db.as_os_str().to_os_string();
        sidecar_path.push(".workspace.sqlite");
        let sidecar = PathBuf::from(sidecar_path);
        {
            let connection = rusqlite::Connection::open(&sidecar).unwrap();
            connection
                .execute_batch(
                    "DELETE FROM agenturm_task_links;
                     DELETE FROM agenturm_saved_tasks;
                     CREATE TABLE agenturm_e07_protection_meta (
                        singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                        history_identity TEXT NOT NULL CHECK (typeof(history_identity) = 'text' AND length(history_identity) = 32),
                        schema_version INTEGER NOT NULL CHECK (schema_version = 1)
                    );
                    CREATE TABLE agenturm_e07_evidence_pins (
                        pin_id INTEGER PRIMARY KEY AUTOINCREMENT,
                        history_identity TEXT NOT NULL CHECK (typeof(history_identity) = 'text' AND length(history_identity) = 32),
                        source_id TEXT NOT NULL,
                        session_id TEXT NOT NULL,
                        worker_key TEXT NOT NULL,
                        turn_key TEXT NOT NULL,
                        event_id TEXT NOT NULL,
                        revision INTEGER NOT NULL CHECK (revision >= 0 AND revision <= 4294967295),
                        history_sequence INTEGER NOT NULL CHECK (history_sequence > 0),
                        event_digest BLOB NOT NULL CHECK (typeof(event_digest) = 'blob' AND length(event_digest) = 32),
                        created_at_unix_ns INTEGER NOT NULL CHECK (created_at_unix_ns > 0),
                        UNIQUE(history_identity, source_id, session_id, worker_key, turn_key, event_id, revision)
                    );
                    CREATE INDEX agenturm_e07_evidence_pins_by_scope
                        ON agenturm_e07_evidence_pins(history_identity, source_id, session_id, worker_key, turn_key);",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO agenturm_e07_protection_meta (singleton, history_identity, schema_version)
                     VALUES (1, ?1, 1)",
                    [&history_identity],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO agenturm_e07_evidence_pins
                     (pin_id, history_identity, source_id, session_id, worker_key, turn_key,
                      event_id, revision, history_sequence, event_digest, created_at_unix_ns)
                     VALUES (1, ?1, 'harness.fixture', 'pin-session', '', '',
                             'pin-session-event-0', 0, 1, ?2, 1)",
                    rusqlite::params![history_identity, vec![0u8; 32]],
                )
                .unwrap();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let mut collector = b05_open_collector(&db, scratch.path(), &stop);
        let report = collector.refresh();
        assert!(!report.has_failures(), "{}", report.summary);
        assert_eq!(observation_count(&collector), 8);
        assert!(
            collector
                .store
                .retention_maintenance_status()
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn v2_b05_collector_tick_fails_closed_on_unresolved_protection() {
        let _env = B05EnvGuard::set(true);
        let scratch = Scratch::new("b05-unresolved");
        let db = scratch.path().join("history.sqlite");
        let now = b05_now_ns();
        b05_prepare_policy_store(&db, 12, "unresolved-session", now);
        let mut sidecar_path = db.as_os_str().to_os_string();
        sidecar_path.push(".workspace.sqlite");
        let sidecar = PathBuf::from(sidecar_path);
        fs::write(&sidecar, b"not a sqlite workspace sidecar").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let mut collector = b05_open_collector(&db, scratch.path(), &stop);
        let report = collector.refresh();
        assert!(report.has_failures());
        assert!(
            report
                .global_failures
                .iter()
                .any(|failure| failure.contains("protection state is unresolved")),
            "{}",
            report.summary
        );
        assert_eq!(observation_count(&collector), 12);
        assert!(
            collector
                .store
                .retention_maintenance_status()
                .unwrap()
                .is_none()
        );
        assert_eq!(
            collector
                .store
                .automatic_retention_status()
                .unwrap()
                .cutoff_unix_ns,
            0
        );
    }

    #[test]
    fn v2_b05_collector_tick_fails_closed_on_malformed_e07_schema() {
        let _env = B05EnvGuard::set(true);
        let scratch = Scratch::new("b05-malformed-e07");
        let db = scratch.path().join("history.sqlite");
        let now = b05_now_ns();
        let history_identity = b05_prepare_policy_store(&db, 12, "malformed-e07-session", now);
        WorkspaceLedger::open(&db)
            .unwrap()
            .create_task(None, "Initialize workspace", "Schema fixture")
            .unwrap();
        let mut sidecar_path = db.as_os_str().to_os_string();
        sidecar_path.push(".workspace.sqlite");
        let sidecar = PathBuf::from(sidecar_path);
        {
            let connection = rusqlite::Connection::open(&sidecar).unwrap();
            connection
                .execute_batch(
                    "DELETE FROM agenturm_task_links;
                     DELETE FROM agenturm_saved_tasks;
                     CREATE TABLE agenturm_e07_protection_meta (
                         singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                         history_identity TEXT,
                         schema_version INTEGER
                     );
                     CREATE TABLE agenturm_e07_evidence_pins (
                         pin_id INTEGER PRIMARY KEY,
                         history_identity TEXT,
                         source_id TEXT,
                         session_id TEXT,
                         worker_key TEXT,
                         turn_key TEXT,
                         event_id TEXT,
                         revision INTEGER,
                         history_sequence INTEGER,
                         event_digest BLOB,
                         created_at_unix_ns INTEGER
                     );
                     CREATE INDEX agenturm_e07_evidence_pins_by_scope
                         ON agenturm_e07_evidence_pins(history_identity, source_id, session_id, worker_key, turn_key);",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO agenturm_e07_protection_meta (singleton, history_identity, schema_version)
                     VALUES (1, ?1, 1)",
                    [&history_identity],
                )
                .unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let mut collector = b05_open_collector(&db, scratch.path(), &stop);
        let report = collector.refresh();
        assert!(report.has_failures());
        assert!(
            report
                .global_failures
                .iter()
                .any(|failure| failure.contains("protection state is unresolved")),
            "{}",
            report.summary
        );
        assert!(
            report
                .global_failures
                .iter()
                .any(|failure| failure.contains("evidence protection schema is unrecognized")),
            "{}",
            report.summary
        );
        assert_eq!(observation_count(&collector), 12);
        assert!(
            collector
                .store
                .retention_maintenance_status()
                .unwrap()
                .is_none()
        );
        assert_eq!(
            collector
                .store
                .automatic_retention_status()
                .unwrap()
                .cutoff_unix_ns,
            0
        );
    }

    #[test]
    fn v2_b05_collector_tick_fails_closed_on_valid_e07_schema_with_null_history_identity() {
        let _env = B05EnvGuard::set(true);
        let scratch = Scratch::new("b05-null-e07-identity");
        let db = scratch.path().join("history.sqlite");
        let now = b05_now_ns();
        let history_identity = b05_prepare_policy_store(&db, 12, "null-e07-session", now);
        WorkspaceLedger::open(&db)
            .unwrap()
            .create_task(None, "Initialize workspace", "Schema fixture")
            .unwrap();
        let mut sidecar_path = db.as_os_str().to_os_string();
        sidecar_path.push(".workspace.sqlite");
        let sidecar = PathBuf::from(sidecar_path);
        {
            let connection = rusqlite::Connection::open(&sidecar).unwrap();
            connection
                .execute_batch(
                    "DELETE FROM agenturm_task_links;
                     DELETE FROM agenturm_saved_tasks;
                     CREATE TABLE agenturm_e07_protection_meta (
                         singleton INTEGER PRIMARY KEY,
                         history_identity TEXT,
                         schema_version INTEGER
                     );
                     CREATE TABLE agenturm_e07_evidence_pins (
                         pin_id INTEGER PRIMARY KEY,
                         history_identity TEXT,
                         source_id TEXT,
                         session_id TEXT,
                         worker_key TEXT,
                         turn_key TEXT,
                         event_id TEXT,
                         revision INTEGER,
                         history_sequence INTEGER,
                         event_digest BLOB,
                         created_at_unix_ns INTEGER
                     );
                     CREATE INDEX agenturm_e07_evidence_pins_by_scope
                         ON agenturm_e07_evidence_pins(history_identity, source_id, session_id, worker_key, turn_key);",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO agenturm_e07_protection_meta (singleton, history_identity, schema_version)
                     VALUES (1, ?1, 1)",
                    [&history_identity],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO agenturm_e07_evidence_pins
                     (pin_id, history_identity, source_id, session_id, worker_key, turn_key,
                      event_id, revision, history_sequence, event_digest, created_at_unix_ns)
                     VALUES (1, NULL, 'harness.fixture', 'null-e07-session', '', '',
                             'null-e07-session-event-0', 0, 1, ?1, 1)",
                    [vec![0u8; 32]],
                )
                .unwrap();
            connection
                .execute_batch("PRAGMA writable_schema = ON;")
                .unwrap();
            connection
                .execute(
                    "UPDATE sqlite_schema SET sql = ?1
                     WHERE type = 'table' AND name = 'agenturm_e07_protection_meta'",
                    ["CREATE TABLE agenturm_e07_protection_meta (
                        singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                        history_identity TEXT NOT NULL CHECK (typeof(history_identity) = 'text' AND length(history_identity) = 32),
                        schema_version INTEGER NOT NULL CHECK (schema_version = 1)
                    )"],
                )
                .unwrap();
            connection
                .execute(
                    "UPDATE sqlite_schema SET sql = ?1
                     WHERE type = 'table' AND name = 'agenturm_e07_evidence_pins'",
                    ["CREATE TABLE agenturm_e07_evidence_pins (
                        pin_id INTEGER PRIMARY KEY AUTOINCREMENT,
                        history_identity TEXT NOT NULL CHECK (typeof(history_identity) = 'text' AND length(history_identity) = 32),
                        source_id TEXT NOT NULL,
                        session_id TEXT NOT NULL,
                        worker_key TEXT NOT NULL,
                        turn_key TEXT NOT NULL,
                        event_id TEXT NOT NULL,
                        revision INTEGER NOT NULL CHECK (revision >= 0 AND revision <= 4294967295),
                        history_sequence INTEGER NOT NULL CHECK (history_sequence > 0),
                        event_digest BLOB NOT NULL CHECK (typeof(event_digest) = 'blob' AND length(event_digest) = 32),
                        created_at_unix_ns INTEGER NOT NULL CHECK (created_at_unix_ns > 0),
                        UNIQUE(history_identity, source_id, session_id, worker_key, turn_key, event_id, revision)
                    )"],
                )
                .unwrap();
            connection
                .execute(
                    "UPDATE sqlite_schema SET sql = ?1
                     WHERE type = 'index' AND name = 'agenturm_e07_evidence_pins_by_scope'",
                    ["CREATE INDEX agenturm_e07_evidence_pins_by_scope
                        ON agenturm_e07_evidence_pins(history_identity, source_id, session_id, worker_key, turn_key)"],
                )
                .unwrap();
            connection
                .execute_batch("PRAGMA schema_version = 2; PRAGMA writable_schema = OFF;")
                .unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let mut collector = b05_open_collector(&db, scratch.path(), &stop);
        let report = collector.refresh();
        assert!(report.has_failures());
        assert!(
            report
                .global_failures
                .iter()
                .any(|failure| failure.contains("protection state is unresolved")),
            "{}",
            report.summary
        );
        assert!(
            report
                .global_failures
                .iter()
                .any(|failure| failure.contains("evidence protection ledger contains foreign pins")),
            "{}",
            report.summary
        );
        assert_eq!(observation_count(&collector), 12);
        assert!(
            collector
                .store
                .retention_maintenance_status()
                .unwrap()
                .is_none()
        );
        assert_eq!(
            collector
                .store
                .automatic_retention_status()
                .unwrap()
                .cutoff_unix_ns,
            0
        );
    }

    #[test]
    fn v2_b05_collector_tick_resumes_bounded_batch_after_restart() {
        let _env = B05EnvGuard::set(true);
        let scratch = Scratch::new("b05-restart");
        let db = scratch.path().join("history.sqlite");
        let now = b05_now_ns();
        let history_identity = b05_prepare_policy_store(&db, 1201, "restart-session", now);
        b05_install_empty_protection_schema(&db, &history_identity);
        let stop = Arc::new(AtomicBool::new(false));
        {
            let mut first = b05_open_collector(&db, scratch.path(), &stop);
            let report = first.refresh();
            assert!(!report.has_failures(), "{}", report.summary);
            assert_eq!(observation_count(&first), 701);
            let status = first.store.retention_maintenance_status().unwrap().unwrap();
            assert_eq!(status.state, RetentionMaintenanceState::Active);
            assert_eq!(status.batches_committed, 1);
            assert!(status.cursor.is_some());
        }
        let mut restarted = b05_open_collector(&db, scratch.path(), &stop);
        let report = restarted.refresh();
        assert!(!report.has_failures(), "{}", report.summary);
        assert_eq!(observation_count(&restarted), 201);
        let status = restarted
            .store
            .retention_maintenance_status()
            .unwrap()
            .unwrap();
        assert_eq!(status.state, RetentionMaintenanceState::Active);
        assert_eq!(status.batches_committed, 2);
        let final_report = restarted.refresh();
        assert!(!final_report.has_failures(), "{}", final_report.summary);
        assert_eq!(observation_count(&restarted), 0);
        let status = restarted
            .store
            .retention_maintenance_status()
            .unwrap()
            .unwrap();
        assert_eq!(status.state, RetentionMaintenanceState::Completed);
        assert_eq!(status.batches_committed, 3);
        assert_eq!(status.removed_observations, 1201);
    }
}
