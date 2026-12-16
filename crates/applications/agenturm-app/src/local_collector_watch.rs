//! Event-driven filesystem hints for configured collection roots.
//!
//! The watcher never reads source content and never hands an event path to a
//! source adapter. It maps native events back to the bounded set of authorized
//! configured roots, coalesces bursts into a compact dirty-root bitmask, and
//! schedules rescans through the normal collector admission path. On Darwin the
//! native backend uses CoreServices FSEvents (recursive directory watches with
//! `RootChanged`/`MustScanSubDirs`/drop reporting); on other platforms, or when
//! `AGENTURM_COLLECTOR_WATCH=fallback` is set, only the bounded rescan fallback
//! is used.
//!
//! A bounded fallback rescan remains active even when the native stream is
//! healthy. It is the recovery path for dropped notifications, unsupported
//! volumes, watch exhaustion, permission loss, directory replacement and
//! shutdown/wake races. The fallback never scans `$HOME` recursively: only the
//! configured roots are re-scanned by the existing discovery code, and watch
//! targets that are `$HOME` or an ancestor of `$HOME` are rejected.
//!
//! D-022 can use the small wake/rescan API:
//! `CollectorWatch::{request_rescan, reauthorize, invalidate, resume, take_due,
//! next_deadline, due, wait_for_wake}` and the forwarding methods on
//! `ConfiguredCollector`. Deterministic tests use `CollectorWatch::fake`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
mod darwin;

pub(crate) const MAX_WATCH_ROOTS: usize = 64;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const MAX_EVENTS_PER_CALLBACK: usize = 4_096;
pub(crate) const DEFAULT_COALESCE_INTERVAL: Duration = Duration::from_millis(50);
pub(crate) const DEFAULT_FALLBACK_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub(crate) struct WatchConfig {
    pub(crate) coalesce: Duration,
    pub(crate) fallback_interval: Duration,
    pub(crate) force_fallback: bool,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            coalesce: DEFAULT_COALESCE_INTERVAL,
            fallback_interval: DEFAULT_FALLBACK_INTERVAL,
            force_fallback: false,
        }
    }
}

impl WatchConfig {
    pub(crate) fn from_env() -> Self {
        Self {
            force_fallback: std::env::var_os("AGENTURM_COLLECTOR_WATCH")
                .is_some_and(|value| value == "fallback")
                || std::env::var_os("AGENTURM_COLLECTOR_WATCH_FALLBACK")
                    .is_some_and(|value| value == "1"),
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct WatchAction {
    /// Bitmask of authorized root indices dirtied by this coalesced window.
    pub(crate) dirty_roots: u64,
    /// Dropped events, root replacement/permission changes or a manual rescan
    /// require the next normal discovery scan to reconcile every root.
    pub(crate) rescan_required: bool,
    pub(crate) dropped_events: bool,
    /// The bounded fallback timer elapsed even without a filesystem event.
    pub(crate) fallback_due: bool,
}

impl WatchAction {
    #[allow(dead_code)]
    pub(crate) fn dirty_roots(self) -> impl Iterator<Item = usize> {
        (0..MAX_WATCH_ROOTS).filter(move |index| self.dirty_roots & (1u64 << index) != 0)
    }
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WatchStatus {
    pub(crate) roots: usize,
    pub(crate) watched_targets: usize,
    pub(crate) native_active: bool,
    pub(crate) fallback_only: bool,
    pub(crate) pending_dirty_roots: u32,
    pub(crate) rescan_required: bool,
    pub(crate) rebuild_requested: bool,
    pub(crate) dropped_events: u64,
    pub(crate) degraded: bool,
    pub(crate) unwatchable: bool,
    pub(crate) overflow: bool,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) enum FakeWatchEvent {
    Changed(PathBuf),
    RootChanged(PathBuf),
    Dropped,
    PermissionLost,
    Unsupported,
    WatchExhausted,
}

#[allow(dead_code)]
#[derive(Clone)]
pub(crate) struct FakeWatchHandle {
    shared: Arc<WatchShared>,
}

#[allow(dead_code)]
impl FakeWatchHandle {
    pub(crate) fn send(&self, event: FakeWatchEvent) {
        self.send_at(event, Instant::now());
    }

    pub(crate) fn send_at(&self, event: FakeWatchEvent, now: Instant) {
        let table = self.shared.table();
        self.shared.apply_fake_event(event, &table, now);
    }

    pub(crate) fn changed(&self, path: impl Into<PathBuf>) {
        self.send(FakeWatchEvent::Changed(path.into()));
    }
}

pub(crate) struct CollectorWatch {
    roots: Vec<PathBuf>,
    config: WatchConfig,
    shared: Arc<WatchShared>,
    fake: bool,
    backend: Mutex<WatchBackend>,
}

#[allow(dead_code)]
enum WatchBackend {
    Fallback,
    #[cfg(target_os = "macos")]
    Native(darwin::NativeHandle),
}

impl CollectorWatch {
    pub(crate) fn start(roots: &[PathBuf], config: WatchConfig) -> Self {
        let watch = Self::new(roots, config, false);
        watch.ensure_native(false);
        watch
    }

    /// Deterministic fake event source for unit/lifecycle tests and D-022.
    #[allow(dead_code)]
    pub(crate) fn fake(roots: &[PathBuf], config: WatchConfig) -> (Self, FakeWatchHandle) {
        let watch = Self::new(roots, config, true);
        let events = FakeWatchHandle {
            shared: Arc::clone(&watch.shared),
        };
        (watch, events)
    }

    fn new(roots: &[PathBuf], config: WatchConfig, fake: bool) -> Self {
        let roots = roots.to_vec();
        let table = Arc::new(RootTable::from_roots(&roots));
        let shared = Arc::new(WatchShared::new(Arc::clone(&table), config.clone()));
        if table.unwatchable() {
            shared.note_degraded();
        }
        Self {
            roots,
            config,
            shared,
            fake,
            backend: Mutex::new(WatchBackend::Fallback),
        }
    }

    pub(crate) fn take_due(&self, now: Instant) -> Option<WatchAction> {
        self.shared.take_due(now)
    }

    pub(crate) fn due(&self, now: Instant) -> bool {
        self.shared.due(now)
    }

    pub(crate) fn next_deadline(&self, now: Instant) -> Instant {
        self.shared.next_deadline(now)
    }

    #[allow(dead_code)]
    pub(crate) fn request_rescan(&self) {
        self.shared.request_rescan();
    }

    /// Rebuild the authorized root table and force a fresh native watch, for
    /// example after sleep/wake reauthorization (D-022).
    pub(crate) fn reauthorize(&self) {
        self.refresh_table();
        self.shared.take_rebuild_requested();
        self.ensure_native(true);
    }

    #[allow(dead_code)]
    pub(crate) fn invalidate(&self) {
        self.reauthorize();
    }

    /// Reauthorize watches and request one bounded reconciliation rescan.
    #[allow(dead_code)]
    pub(crate) fn resume(&self) {
        self.reauthorize();
        self.request_rescan();
    }

    /// Collector rescan follow-up: restart only when the root table changed or
    /// a native event explicitly invalidated the stream.
    pub(crate) fn reauthorize_if_changed(&self) {
        let changed = self.refresh_table();
        let rebuild_requested = self.shared.take_rebuild_requested();
        if changed || rebuild_requested {
            self.ensure_native(true);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn wait_for_wake(&self, timeout: Duration) -> bool {
        self.shared.wait_for_wake(timeout)
    }

    #[allow(dead_code)]
    pub(crate) fn status(&self) -> WatchStatus {
        let mut status = self.shared.status();
        status.fallback_only = self.config.force_fallback || self.fake || !status.native_active;
        status
    }

    fn refresh_table(&self) -> bool {
        let new_table = Arc::new(RootTable::from_roots(&self.roots));
        let unwatchable = new_table.unwatchable();
        let mut state = self.shared.lock_state();
        let changed = *state.table != *new_table;
        if changed {
            state.table = Arc::clone(&new_table);
        }
        if unwatchable {
            state.hints.degraded = true;
        }
        drop(state);
        changed
    }

    fn ensure_native(&self, force: bool) {
        if self.fake || self.config.force_fallback {
            self.stop_native();
            return;
        }
        #[cfg(target_os = "macos")]
        {
            let table = self.shared.table();
            if table.targets().is_empty() || table.overflow {
                self.stop_native();
                if table.unwatchable() {
                    self.shared.note_degraded();
                }
                return;
            }
            let mut backend = self.backend.lock().unwrap_or_else(PoisonError::into_inner);
            if !force && matches!(*backend, WatchBackend::Native(_)) {
                return;
            }
            if !force && self.shared.backend_failed() {
                return;
            }
            // Stop and join the previous stream before building a replacement.
            *backend = WatchBackend::Fallback;
            self.shared.set_native_active(false);
            match darwin::NativeHandle::start(
                Arc::clone(&self.shared),
                Arc::clone(&table),
                self.config.coalesce,
            ) {
                Ok(handle) => {
                    *backend = WatchBackend::Native(handle);
                    self.shared.set_native_active(true);
                    self.shared.clear_backend_failed();
                }
                Err(()) => {
                    self.shared.set_backend_failed();
                    self.shared.note_degraded();
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = force;
            self.stop_native();
        }
    }

    fn stop_native(&self) {
        let mut backend = self.backend.lock().unwrap_or_else(PoisonError::into_inner);
        *backend = WatchBackend::Fallback;
        self.shared.set_native_active(false);
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RootSpec {
    index: usize,
    normalized: PathBuf,
    kind: RootKind,
    target: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RootKind {
    Directory,
    File,
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RootTable {
    roots: Vec<RootSpec>,
    targets: Vec<PathBuf>,
    unwatchable: bool,
    overflow: bool,
}

impl RootTable {
    fn from_roots(roots: &[PathBuf]) -> Self {
        Self::from_roots_with_home(roots, home_directory().as_deref())
    }

    fn from_roots_with_home(roots: &[PathBuf], home: Option<&Path>) -> Self {
        let overflow = roots.len() > MAX_WATCH_ROOTS;
        let mut specs = Vec::new();
        let mut target_set = BTreeSet::new();
        let mut unwatchable = overflow;
        for (index, root) in roots.iter().take(MAX_WATCH_ROOTS).enumerate() {
            let spec = inspect_root(index, root, home);
            if spec.target.is_none() {
                unwatchable = true;
            } else if let Some(target) = &spec.target {
                target_set.insert(target.clone());
            }
            specs.push(spec);
        }
        let targets = if overflow {
            for spec in &mut specs {
                spec.target = None;
            }
            Vec::new()
        } else {
            target_set.into_iter().collect()
        };
        Self {
            roots: specs,
            targets,
            unwatchable,
            overflow,
        }
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn targets(&self) -> &[PathBuf] {
        &self.targets
    }

    fn unwatchable(&self) -> bool {
        self.unwatchable || self.overflow
    }

    fn match_event_path(&self, path: &Path) -> u64 {
        let mut mask = 0u64;
        for spec in &self.roots {
            if spec.index >= MAX_WATCH_ROOTS {
                continue;
            }
            let Some(target) = &spec.target else {
                continue;
            };
            if !path.starts_with(target) {
                continue;
            }
            let matched = match spec.kind {
                RootKind::Directory => path.starts_with(&spec.normalized),
                RootKind::File => file_root_event_matches(path, &spec.normalized),
                RootKind::Unknown => path == spec.normalized || path.starts_with(&spec.normalized),
            };
            if matched {
                mask |= 1u64 << spec.index;
            }
        }
        mask
    }

    fn is_root_path(&self, path: &Path) -> bool {
        self.roots
            .iter()
            .any(|spec| spec.target.is_some() && spec.normalized == path)
    }
}

fn file_root_event_matches(path: &Path, normalized: &Path) -> bool {
    if path == normalized {
        return true;
    }
    if path.parent() != normalized.parent() {
        return false;
    }
    let (Some(name), Some(root_name)) = (path.file_name(), normalized.file_name()) else {
        return false;
    };
    let name = name.as_encoded_bytes();
    let root_name = root_name.as_encoded_bytes();
    name.starts_with(root_name)
        || name
            .strip_prefix(b".")
            .is_some_and(|name| name.starts_with(root_name))
}

fn inspect_root(index: usize, root: &Path, home: Option<&Path>) -> RootSpec {
    let absolute = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf())
    };
    match fs::canonicalize(&absolute) {
        Ok(canonical) => match fs::metadata(&canonical) {
            Ok(metadata) if metadata.is_dir() => {
                if broad_home_path(&canonical, home) || !readable_dir(&canonical) {
                    RootSpec {
                        index,
                        normalized: canonical,
                        kind: RootKind::Directory,
                        target: None,
                    }
                } else {
                    RootSpec {
                        index,
                        normalized: canonical.clone(),
                        kind: RootKind::Directory,
                        target: Some(canonical),
                    }
                }
            }
            Ok(metadata) if metadata.is_file() => inspect_existing_file(index, canonical, home),
            Ok(_) => RootSpec {
                index,
                normalized: canonical,
                kind: RootKind::Unknown,
                target: None,
            },
            Err(_) => RootSpec {
                index,
                normalized: absolute,
                kind: RootKind::Unknown,
                target: None,
            },
        },
        Err(_) => {
            // A missing root may still be watched through its immediate parent
            // so deletion/recreation is observed. Never climb to `$HOME` or an
            // ancestor: that would create a recursive home watch.
            let Some(parent) = absolute.parent() else {
                return RootSpec {
                    index,
                    normalized: absolute,
                    kind: RootKind::Unknown,
                    target: None,
                };
            };
            let Some(name) = absolute.file_name() else {
                return RootSpec {
                    index,
                    normalized: absolute,
                    kind: RootKind::Unknown,
                    target: None,
                };
            };
            let Ok(parent_canonical) = fs::canonicalize(parent) else {
                return RootSpec {
                    index,
                    normalized: absolute,
                    kind: RootKind::Unknown,
                    target: None,
                };
            };
            let normalized = parent_canonical.join(name);
            if !parent_canonical.is_dir()
                || broad_home_path(&parent_canonical, home)
                || !readable_dir(&parent_canonical)
            {
                return RootSpec {
                    index,
                    normalized,
                    kind: RootKind::Unknown,
                    target: None,
                };
            }
            RootSpec {
                index,
                normalized,
                kind: RootKind::Unknown,
                target: Some(parent_canonical),
            }
        }
    }
}

fn inspect_existing_file(index: usize, canonical: PathBuf, home: Option<&Path>) -> RootSpec {
    let Some(parent) = canonical.parent() else {
        return RootSpec {
            index,
            normalized: canonical,
            kind: RootKind::File,
            target: None,
        };
    };
    let Ok(parent_canonical) = fs::canonicalize(parent) else {
        return RootSpec {
            index,
            normalized: canonical,
            kind: RootKind::File,
            target: None,
        };
    };
    if broad_home_path(&parent_canonical, home) || !readable_dir(&parent_canonical) {
        return RootSpec {
            index,
            normalized: canonical,
            kind: RootKind::File,
            target: None,
        };
    }
    RootSpec {
        index,
        normalized: canonical,
        kind: RootKind::File,
        target: Some(parent_canonical),
    }
}

fn home_directory() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    if home.is_empty() {
        return None;
    }
    let path = PathBuf::from(home);
    if !path.is_absolute() {
        return None;
    }
    Some(fs::canonicalize(&path).unwrap_or(path))
}

fn broad_home_path(path: &Path, home: Option<&Path>) -> bool {
    if path == Path::new("/") || path.as_os_str().is_empty() {
        return true;
    }
    let Some(home) = home else {
        return false;
    };
    path == home || home.starts_with(path)
}

fn readable_dir(path: &Path) -> bool {
    fs::read_dir(path).is_ok()
}

#[derive(Default)]
struct EventAccumulator {
    dirty_mask: u64,
    rescan_required: bool,
    dropped: bool,
    root_changed: bool,
    degraded: bool,
}

impl EventAccumulator {
    #[allow(dead_code)]
    fn observe_changed_path(&mut self, table: &RootTable, path: &Path) {
        self.dirty_mask |= table.match_event_path(path);
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn observe_fsevent_flags(&mut self, table: &RootTable, flags: u32, path: &Path) {
        const MUST_SCAN_SUBDIRS: u32 = 0x0000_0001;
        const USER_DROPPED: u32 = 0x0000_0002;
        const KERNEL_DROPPED: u32 = 0x0000_0004;
        const EVENT_IDS_WRAPPED: u32 = 0x0000_0008;
        const ROOT_CHANGED: u32 = 0x0000_0020;
        const MOUNT: u32 = 0x0000_0040;
        const UNMOUNT: u32 = 0x0000_0080;
        const ITEM_CREATED: u32 = 0x0000_0100;
        const ITEM_REMOVED: u32 = 0x0000_0200;
        const ITEM_INODE_META_MOD: u32 = 0x0000_0400;
        const ITEM_RENAMED: u32 = 0x0000_0800;
        const ITEM_MODIFIED: u32 = 0x0000_1000;
        const ITEM_FINDER_INFO_MOD: u32 = 0x0000_2000;
        const ITEM_CHANGE_OWNER: u32 = 0x0000_4000;
        const ITEM_XATTR_MOD: u32 = 0x0000_8000;

        if flags & (MUST_SCAN_SUBDIRS | USER_DROPPED | KERNEL_DROPPED | EVENT_IDS_WRAPPED) != 0 {
            self.dirty_mask |= table.match_event_path(path);
            self.rescan_required = true;
            self.dropped = true;
            self.degraded = true;
            return;
        }
        if flags & (ROOT_CHANGED | MOUNT | UNMOUNT) != 0 {
            self.dirty_mask |= table.match_event_path(path);
            self.rescan_required = true;
            self.root_changed = true;
            self.degraded = true;
            return;
        }
        if flags
            & (ITEM_CREATED
                | ITEM_REMOVED
                | ITEM_INODE_META_MOD
                | ITEM_RENAMED
                | ITEM_MODIFIED
                | ITEM_FINDER_INFO_MOD
                | ITEM_CHANGE_OWNER
                | ITEM_XATTR_MOD)
            != 0
        {
            self.dirty_mask |= table.match_event_path(path);
            if (flags & (ITEM_REMOVED | ITEM_RENAMED | ITEM_CHANGE_OWNER) != 0)
                && table.is_root_path(path)
            {
                self.rescan_required = true;
                self.root_changed = true;
                self.degraded = true;
            }
        }
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn mark_overflow(&mut self) {
        self.rescan_required = true;
        self.dropped = true;
        self.degraded = true;
    }
}

struct HintState {
    dirty_mask: u64,
    dirty_since: Option<Instant>,
    rescan_required: bool,
    rescan_since: Option<Instant>,
    immediate_rescan: bool,
    rebuild_requested: bool,
    dropped_events: u64,
    dropped_pending: bool,
    degraded: bool,
    next_fallback: Instant,
    coalesce: Duration,
    fallback_interval: Duration,
}

impl HintState {
    fn new(config: &WatchConfig, now: Instant) -> Self {
        Self {
            dirty_mask: 0,
            dirty_since: None,
            rescan_required: false,
            rescan_since: None,
            immediate_rescan: false,
            rebuild_requested: false,
            dropped_events: 0,
            dropped_pending: false,
            degraded: false,
            next_fallback: now + config.fallback_interval,
            coalesce: config.coalesce,
            fallback_interval: config.fallback_interval,
        }
    }

    fn record_dirty(&mut self, mask: u64, now: Instant) -> bool {
        let mask = mask & root_mask();
        if mask == 0 {
            return false;
        }
        let notify = self.dirty_since.is_none() && !self.has_due(now);
        if self.dirty_since.is_none() {
            self.dirty_since = Some(now);
        }
        self.dirty_mask |= mask;
        notify
    }

    fn record_rescan(&mut self, dropped: bool, root_changed: bool, degraded: bool, now: Instant) {
        if !self.rescan_required {
            self.rescan_required = true;
            self.rescan_since = Some(now);
        }
        if dropped {
            self.dropped_events = self.dropped_events.saturating_add(1);
            self.dropped_pending = true;
        }
        if root_changed {
            self.rebuild_requested = true;
        }
        if degraded {
            self.degraded = true;
        }
    }

    #[allow(dead_code)]
    fn request_immediate(&mut self) {
        self.immediate_rescan = true;
    }

    fn has_due(&self, now: Instant) -> bool {
        self.immediate_rescan
            || self
                .dirty_since
                .is_some_and(|since| now.saturating_duration_since(since) >= self.coalesce)
            || (self.rescan_required
                && self
                    .rescan_since
                    .is_some_and(|since| now.saturating_duration_since(since) >= self.coalesce))
            || now >= self.next_fallback
    }

    fn next_deadline(&self, now: Instant) -> Instant {
        if self.immediate_rescan {
            return now;
        }
        let mut next = self.next_fallback;
        if let Some(since) = self.dirty_since {
            next = next.min(since + self.coalesce);
        }
        if self.rescan_required
            && let Some(since) = self.rescan_since
        {
            next = next.min(since + self.coalesce);
        }
        next
    }

    fn take_due(&mut self, now: Instant) -> Option<WatchAction> {
        let immediate = self.immediate_rescan;
        let dirty_due = self
            .dirty_since
            .is_some_and(|since| now.saturating_duration_since(since) >= self.coalesce);
        let rescan_due = self.rescan_required
            && self
                .rescan_since
                .is_some_and(|since| now.saturating_duration_since(since) >= self.coalesce);
        let fallback_due = now >= self.next_fallback;
        if !(immediate || dirty_due || rescan_due || fallback_due) {
            return None;
        }

        let clear_all = immediate || fallback_due;
        let dirty_roots = if clear_all || dirty_due {
            std::mem::take(&mut self.dirty_mask)
        } else {
            0
        };
        if clear_all || dirty_due {
            self.dirty_since = None;
        }
        let rescan_required = immediate || rescan_due;
        let dropped_events = rescan_required && std::mem::take(&mut self.dropped_pending);
        if clear_all || rescan_due {
            self.rescan_required = false;
            self.rescan_since = None;
            self.dropped_pending = false;
        }
        if immediate {
            self.immediate_rescan = false;
        }
        self.next_fallback = now + self.fallback_interval;
        Some(WatchAction {
            dirty_roots,
            rescan_required,
            dropped_events,
            fallback_due,
        })
    }
}

fn root_mask() -> u64 {
    if MAX_WATCH_ROOTS >= 64 {
        u64::MAX
    } else {
        (1u64 << MAX_WATCH_ROOTS) - 1
    }
}

struct SharedState {
    hints: HintState,
    table: Arc<RootTable>,
    native_active: bool,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    backend_failed: bool,
}

struct WatchShared {
    state: Mutex<SharedState>,
    wake: Condvar,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    stop: AtomicBool,
}

impl WatchShared {
    fn new(table: Arc<RootTable>, config: WatchConfig) -> Self {
        Self {
            state: Mutex::new(SharedState {
                hints: HintState::new(&config, Instant::now()),
                table,
                native_active: false,
                backend_failed: false,
            }),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, SharedState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn table(&self) -> Arc<RootTable> {
        Arc::clone(&self.lock_state().table)
    }

    fn apply_accumulator(&self, accumulator: EventAccumulator, now: Instant) {
        let mut state = self.lock_state();
        let mut changed = false;
        if accumulator.dirty_mask != 0 {
            changed |= state.hints.record_dirty(accumulator.dirty_mask, now);
        }
        if accumulator.rescan_required
            || accumulator.dropped
            || accumulator.root_changed
            || accumulator.degraded
        {
            state.hints.record_rescan(
                accumulator.dropped,
                accumulator.root_changed,
                accumulator.degraded,
                now,
            );
            changed = true;
        }
        if accumulator.degraded {
            state.hints.degraded = true;
        }
        if accumulator.root_changed {
            state.hints.rebuild_requested = true;
        }
        drop(state);
        if changed {
            self.wake.notify_all();
        }
    }

    #[allow(dead_code)]
    fn apply_fake_event(&self, event: FakeWatchEvent, table: &RootTable, now: Instant) {
        let mut accumulator = EventAccumulator::default();
        match event {
            FakeWatchEvent::Changed(path) => accumulator.observe_changed_path(table, &path),
            FakeWatchEvent::RootChanged(path) => {
                accumulator.observe_changed_path(table, &path);
                accumulator.rescan_required = true;
                accumulator.root_changed = true;
                accumulator.degraded = true;
            }
            FakeWatchEvent::Dropped => {
                accumulator.rescan_required = true;
                accumulator.dropped = true;
                accumulator.degraded = true;
            }
            FakeWatchEvent::PermissionLost
            | FakeWatchEvent::Unsupported
            | FakeWatchEvent::WatchExhausted => {
                accumulator.rescan_required = true;
                accumulator.degraded = true;
            }
        }
        self.apply_accumulator(accumulator, now);
    }

    fn take_due(&self, now: Instant) -> Option<WatchAction> {
        self.lock_state().hints.take_due(now)
    }

    fn due(&self, now: Instant) -> bool {
        self.lock_state().hints.has_due(now)
    }

    fn next_deadline(&self, now: Instant) -> Instant {
        self.lock_state().hints.next_deadline(now)
    }

    #[allow(dead_code)]
    fn request_rescan(&self) {
        self.lock_state().hints.request_immediate();
        self.wake.notify_all();
    }

    fn take_rebuild_requested(&self) -> bool {
        let mut state = self.lock_state();
        std::mem::take(&mut state.hints.rebuild_requested)
    }

    #[allow(dead_code)]
    fn wait_for_wake(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.lock_state();
        loop {
            let now = Instant::now();
            if state.hints.has_due(now) {
                return true;
            }
            if now >= deadline {
                return false;
            }
            let next = state.hints.next_deadline(now);
            let wait = next
                .saturating_duration_since(now)
                .min(deadline.saturating_duration_since(now));
            let (next_state, _) = self
                .wake
                .wait_timeout(state, wait)
                .unwrap_or_else(PoisonError::into_inner);
            state = next_state;
        }
    }

    fn note_degraded(&self) {
        self.lock_state().hints.degraded = true;
    }

    fn set_native_active(&self, active: bool) {
        self.lock_state().native_active = active;
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn backend_failed(&self) -> bool {
        self.lock_state().backend_failed
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn set_backend_failed(&self) {
        self.lock_state().backend_failed = true;
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn clear_backend_failed(&self) {
        self.lock_state().backend_failed = false;
    }

    #[allow(dead_code)]
    fn status(&self) -> WatchStatus {
        let state = self.lock_state();
        let hints = &state.hints;
        WatchStatus {
            roots: state.table.roots.len(),
            watched_targets: state.table.targets.len(),
            native_active: state.native_active,
            fallback_only: !state.native_active,
            pending_dirty_roots: hints.dirty_mask.count_ones(),
            rescan_required: hints.rescan_required || hints.immediate_rescan,
            rebuild_requested: hints.rebuild_requested,
            dropped_events: hints.dropped_events,
            degraded: hints.degraded,
            unwatchable: state.table.unwatchable(),
            overflow: state.table.overflow,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfiguredCollector, load_collection_config};
    use agenturm_store::Store;
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::thread;

    static NEXT_SCRATCH: AtomicUsize = AtomicUsize::new(0);

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "agenturm-watch-{label}-{}-{}",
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

    #[test]
    fn only_authorized_roots_and_file_sidecars_map_to_bounded_hints() {
        let scratch = Scratch::new("roots");
        let home = scratch.path().join("home");
        let sessions = home.join(".codex/sessions");
        let opencode_dir = home.join("Library/Application Support/opencode");
        fs::create_dir_all(&sessions).unwrap();
        fs::create_dir_all(&opencode_dir).unwrap();
        let db = opencode_dir.join("opencode.db");
        fs::write(&db, b"fixture").unwrap();
        let home = fs::canonicalize(&home).unwrap();
        let sessions = fs::canonicalize(&sessions).unwrap();
        let db = fs::canonicalize(&db).unwrap();
        let opencode_dir = fs::canonicalize(&opencode_dir).unwrap();

        let table = RootTable::from_roots_with_home(&[sessions.clone(), db.clone()], Some(&home));
        assert!(!table.unwatchable());
        assert_eq!(table.targets().len(), 2);
        assert_eq!(table.match_event_path(&sessions.join("a.jsonl")), 1);
        assert_eq!(table.match_event_path(&sessions), 1);
        assert_eq!(
            table.match_event_path(&home.join(".codex/sessions-other/a.jsonl")),
            0
        );
        assert_eq!(table.match_event_path(&db), 1 << 1);
        assert_eq!(
            table.match_event_path(&opencode_dir.join("opencode.db-wal")),
            1 << 1
        );
        assert_eq!(
            table.match_event_path(&opencode_dir.join("opencode.db-shm")),
            1 << 1
        );
        assert_eq!(
            table.match_event_path(&opencode_dir.join(".opencode.db.tmp")),
            1 << 1
        );
        assert_eq!(
            table.match_event_path(&opencode_dir.join("unrelated.db")),
            0
        );
        assert_eq!(table.match_event_path(&home.join("other.jsonl")), 0);
        assert!(table.is_root_path(&sessions));
        assert!(table.is_root_path(&db));
    }

    #[test]
    fn home_ancestors_and_missing_parents_use_fallback_instead_of_watching_home() {
        let scratch = Scratch::new("home");
        let home = scratch.path().join("home");
        let nested = home.join("project/sessions");
        fs::create_dir_all(&nested).unwrap();
        let home = fs::canonicalize(&home).unwrap();
        let nested = fs::canonicalize(&nested).unwrap();

        let table = RootTable::from_roots_with_home(std::slice::from_ref(&nested), Some(&home));
        assert_eq!(table.targets(), &[nested]);
        assert!(!table.unwatchable());

        let home_root = RootTable::from_roots_with_home(std::slice::from_ref(&home), Some(&home));
        assert!(home_root.targets().is_empty());
        assert!(home_root.unwatchable());

        let ancestor = scratch.path().join("ancestor");
        let ancestor_home = ancestor.join("user/home");
        fs::create_dir_all(&ancestor_home).unwrap();
        let ancestor = fs::canonicalize(&ancestor).unwrap();
        let ancestor_home = fs::canonicalize(&ancestor_home).unwrap();
        let ancestor_table =
            RootTable::from_roots_with_home(std::slice::from_ref(&ancestor), Some(&ancestor_home));
        assert!(ancestor_table.targets().is_empty());
        assert!(ancestor_table.unwatchable());

        let file_in_home = home.join("spans.jsonl");
        fs::write(&file_in_home, b"1").unwrap();
        let file_table =
            RootTable::from_roots_with_home(std::slice::from_ref(&file_in_home), Some(&home));
        assert!(
            file_table.targets().is_empty(),
            "a file directly in HOME would require a recursive HOME watch"
        );
        assert!(file_table.unwatchable());

        let missing_without_parent = home.join("missing/child/sessions");
        let missing_table = RootTable::from_roots_with_home(
            std::slice::from_ref(&missing_without_parent),
            Some(&home),
        );
        assert!(missing_table.targets().is_empty());
        assert!(missing_table.unwatchable());

        let missing_with_parent = home.join("project/new-sessions");
        let missing_parent_table = RootTable::from_roots_with_home(
            std::slice::from_ref(&missing_with_parent),
            Some(&home),
        );
        assert_eq!(missing_parent_table.targets(), &[home.join("project")]);
        assert_eq!(
            missing_parent_table.match_event_path(&missing_with_parent),
            1
        );
        assert_eq!(
            missing_parent_table.match_event_path(&home.join("project/sibling")),
            0
        );
    }

    #[test]
    fn rapid_bursts_coalesce_into_bounded_dirty_hints() {
        let scratch = Scratch::new("burst");
        let first = scratch.path().join("first");
        let second = scratch.path().join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        let config = WatchConfig {
            coalesce: Duration::from_millis(50),
            fallback_interval: Duration::from_secs(3_600),
            force_fallback: true,
        };
        let (watch, events) = CollectorWatch::fake(&[first.clone(), second.clone()], config);
        let base = Instant::now();
        for index in 0..5_000u64 {
            let root = if index % 2 == 0 { &first } else { &second };
            events.send_at(
                FakeWatchEvent::Changed(root.join(format!("file-{index}.jsonl"))),
                base + Duration::from_millis(index % 10),
            );
        }
        events.send_at(
            FakeWatchEvent::Changed(scratch.path().join("outside.jsonl")),
            base,
        );

        let status = watch.status();
        assert_eq!(status.pending_dirty_roots, 2);
        assert_eq!(status.roots, 2);
        assert!(!watch.due(base));
        assert!(!watch.due(base + Duration::from_millis(49)));
        assert!(watch.due(base + Duration::from_millis(50)));
        let action = watch
            .take_due(base + Duration::from_millis(50))
            .expect("coalesced burst should be due");
        assert_eq!(action.dirty_roots, 0b11);
        assert_eq!(action.dirty_roots().collect::<Vec<_>>(), vec![0, 1]);
        assert!(!action.rescan_required);
        assert!(!action.fallback_due);
        assert!(watch.take_due(base + Duration::from_millis(50)).is_none());
        assert_eq!(watch.status().pending_dirty_roots, 0);
    }

    #[test]
    fn native_fsevent_flags_map_only_authorized_paths_and_force_bounded_recovery() {
        let scratch = Scratch::new("flags");
        let home = scratch.path().join("home");
        let root = scratch.path().join("root");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&root).unwrap();
        let table = RootTable::from_roots_with_home(std::slice::from_ref(&root), Some(&home));
        let file = root.join("session.jsonl");
        let outside = scratch.path().join("outside.jsonl");

        let mut accumulator = EventAccumulator::default();
        accumulator.observe_fsevent_flags(&table, 0x0000_1000, &file);
        assert_eq!(accumulator.dirty_mask, 1);
        assert!(!accumulator.rescan_required);

        let mut accumulator = EventAccumulator::default();
        accumulator.observe_fsevent_flags(&table, 0x0000_1000, &outside);
        assert_eq!(accumulator.dirty_mask, 0);
        assert!(!accumulator.rescan_required);

        let mut accumulator = EventAccumulator::default();
        accumulator.observe_fsevent_flags(&table, 0x0000_0001, &file);
        assert!(accumulator.rescan_required);
        assert!(accumulator.dropped);
        assert!(accumulator.degraded);

        let mut accumulator = EventAccumulator::default();
        let canonical_root = fs::canonicalize(&root).unwrap();
        accumulator.observe_fsevent_flags(&table, 0x0000_0020, &canonical_root);
        assert!(accumulator.rescan_required);
        assert!(accumulator.root_changed);
        assert_eq!(accumulator.dirty_mask, 1);

        let mut accumulator = EventAccumulator::default();
        accumulator.observe_fsevent_flags(&table, 0x0000_4000, &canonical_root);
        assert!(accumulator.rescan_required);
        assert!(accumulator.root_changed);

        let mut accumulator = EventAccumulator::default();
        accumulator.mark_overflow();
        assert!(accumulator.rescan_required && accumulator.dropped && accumulator.degraded);
    }

    #[test]
    fn dropped_events_root_changes_and_permission_loss_request_bounded_rescan() {
        let scratch = Scratch::new("rescan");
        let root = scratch.path().join("root");
        fs::create_dir_all(&root).unwrap();
        let config = WatchConfig {
            coalesce: Duration::ZERO,
            fallback_interval: Duration::from_secs(3_600),
            force_fallback: true,
        };
        let (watch, events) = CollectorWatch::fake(std::slice::from_ref(&root), config);

        events.send(FakeWatchEvent::Dropped);
        let status = watch.status();
        assert!(status.rescan_required);
        assert_eq!(status.dropped_events, 1);
        assert!(status.degraded);
        let action = watch.take_due(Instant::now()).unwrap();
        assert!(action.rescan_required);
        assert!(action.dropped_events);
        assert!(!action.fallback_due);
        assert!(watch.take_due(Instant::now()).is_none());

        events.send(FakeWatchEvent::RootChanged(root.join("nested")));
        let status = watch.status();
        assert!(status.rebuild_requested);
        assert_eq!(status.pending_dirty_roots, 1);
        let action = watch.take_due(Instant::now()).unwrap();
        assert!(action.rescan_required);
        assert_eq!(action.dirty_roots, 1);
        assert!(watch.status().rebuild_requested);
        watch.reauthorize_if_changed();
        assert!(!watch.status().rebuild_requested);

        events.send(FakeWatchEvent::PermissionLost);
        let action = watch.take_due(Instant::now()).unwrap();
        assert!(action.rescan_required);
        events.send(FakeWatchEvent::Unsupported);
        let action = watch.take_due(Instant::now()).unwrap();
        assert!(action.rescan_required);
        events.send(FakeWatchEvent::WatchExhausted);
        let action = watch.take_due(Instant::now()).unwrap();
        assert!(action.rescan_required);
        assert!(watch.status().degraded);

        watch.request_rescan();
        assert!(watch.due(Instant::now()));
        let action = watch.take_due(Instant::now()).unwrap();
        assert!(action.rescan_required);
        watch.resume();
        assert!(watch.due(Instant::now()));
        let action = watch.take_due(Instant::now()).unwrap();
        assert!(action.rescan_required);
        watch.invalidate();
        assert!(!watch.wait_for_wake(Duration::from_millis(5)));
        assert!(!watch.due(Instant::now()));
    }

    #[test]
    fn forced_fallback_schedules_bounded_rescan_without_native_stream() {
        let scratch = Scratch::new("forced-fallback");
        let root = scratch.path().join("root");
        fs::create_dir_all(&root).unwrap();
        let config = WatchConfig {
            coalesce: Duration::from_millis(10),
            fallback_interval: Duration::from_millis(100),
            force_fallback: true,
        };
        let (watch, _events) = CollectorWatch::fake(&[root], config);
        let base = Instant::now();
        let status = watch.status();
        assert!(status.fallback_only);
        assert!(!status.native_active);
        assert!(watch.next_deadline(base) <= base + Duration::from_millis(100));
        assert!(watch.take_due(base).is_none());

        let action = watch
            .take_due(base + Duration::from_millis(110))
            .expect("fallback interval should be due");
        assert!(action.fallback_due);
        assert_eq!(action.dirty_roots, 0);
        let after = base + Duration::from_millis(110);
        assert!(watch.take_due(after).is_none());
        assert!(watch.next_deadline(after) > after);

        watch.request_rescan();
        assert!(watch.due(after));
        let action = watch.take_due(after).unwrap();
        assert!(action.rescan_required);
        assert!(!action.fallback_due);
    }

    #[test]
    fn permission_loss_on_watch_target_uses_fallback_until_readable() {
        let scratch = Scratch::new("permission");
        let home = scratch.path().join("home");
        let root = scratch.path().join("root");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o000)).unwrap();
        let denied = fs::read_dir(&root).is_err();
        let unwatchable = RootTable::from_roots_with_home(std::slice::from_ref(&root), Some(&home));
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        if !denied {
            eprintln!("skipping permission-loss assertion for a privileged user");
            return;
        }
        assert!(unwatchable.unwatchable());
        assert!(unwatchable.targets().is_empty());
        let restored = RootTable::from_roots_with_home(&[root], Some(&home));
        assert!(!restored.unwatchable());
        assert_eq!(restored.targets().len(), 1);
    }

    #[test]
    fn directory_replacement_reauthorizes_and_keeps_matching_authorized_root() {
        let scratch = Scratch::new("replace");
        let home = scratch.path().join("home");
        let root = scratch.path().join("root");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&root).unwrap();
        let config = WatchConfig {
            coalesce: Duration::ZERO,
            fallback_interval: Duration::from_secs(3_600),
            force_fallback: true,
        };
        let (watch, events) = CollectorWatch::fake(std::slice::from_ref(&root), config);
        fs::remove_dir_all(&root).unwrap();
        events.send(FakeWatchEvent::RootChanged(root.clone()));
        let action = watch.take_due(Instant::now()).unwrap();
        assert!(action.rescan_required);
        watch.reauthorize_if_changed();
        fs::create_dir_all(&root).unwrap();
        let file = root.join("session.jsonl");
        fs::write(&file, "1").unwrap();
        events.changed(&file);
        let action = watch.take_due(Instant::now()).unwrap();
        assert_eq!(action.dirty_roots, 1);
    }

    #[test]
    fn watch_exhaustion_bounds_roots_and_uses_fallback() {
        let scratch = Scratch::new("exhaustion");
        let mut roots = Vec::new();
        for index in 0..=MAX_WATCH_ROOTS {
            let directory = scratch.path().join(format!("root-{index}"));
            fs::create_dir_all(&directory).unwrap();
            roots.push(directory);
        }
        let config = WatchConfig {
            coalesce: Duration::ZERO,
            fallback_interval: Duration::from_secs(3_600),
            force_fallback: false,
        };
        let watch = CollectorWatch::start(&roots, config);
        let status = watch.status();
        assert!(status.overflow);
        assert!(status.unwatchable);
        assert!(!status.native_active);
        assert_eq!(status.watched_targets, 0);
        assert!(status.fallback_only);
        assert!(watch.take_due(Instant::now()).is_none());
    }

    #[test]
    fn idle_watch_stops_promptly_without_spurious_hints() {
        let scratch = Scratch::new("idle");
        let root = scratch.path().join("empty");
        fs::create_dir_all(&root).unwrap();
        // Let the test's own directory creation settle before starting the
        // stream. macOS FSEvents can assign the just-created root an event ID
        // after FSEventStreamCreate(sinceNow), replaying ItemCreated|ItemIsDir
        // for this setup step as a spurious hint.
        #[cfg(target_os = "macos")]
        thread::sleep(Duration::from_millis(250));
        let config = WatchConfig {
            coalesce: Duration::from_millis(20),
            fallback_interval: Duration::from_secs(3_600),
            force_fallback: false,
        };
        let watch = CollectorWatch::start(&[root], config);
        thread::sleep(Duration::from_millis(120));
        let status = watch.status();
        assert_eq!(status.pending_dirty_roots, 0);
        assert!(!status.rescan_required);
        if cfg!(target_os = "macos") && !status.overflow && !status.unwatchable {
            assert!(
                status.native_active,
                "FSEvents should watch a local temp directory"
            );
        }
        let started = Instant::now();
        drop(watch);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "watcher shutdown stalled: {:?}",
            started.elapsed()
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_fsevents_reports_append_and_stops_promptly() {
        let scratch = Scratch::new("native");
        let root = scratch.path().join("root");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("session.jsonl");
        fs::write(&file, "1").unwrap();
        let config = WatchConfig {
            coalesce: Duration::from_millis(20),
            fallback_interval: Duration::from_secs(3_600),
            force_fallback: false,
        };
        let watch = CollectorWatch::start(&[root], config);
        assert!(watch.status().native_active);
        let deadline = Instant::now() + Duration::from_secs(5);
        fs::write(&file, "2").unwrap();
        let mut action = None;
        while Instant::now() < deadline {
            if let Some(found) = watch.take_due(Instant::now()) {
                action = Some(found);
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let action = action.expect("FSEvents did not report append");
        assert_eq!(action.dirty_roots, 1);
        let started = Instant::now();
        drop(watch);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn resume_reauthorizes_and_coalesces_stale_hints_into_one_rescan() {
        let scratch = Scratch::new("resume");
        let root = scratch.path().join("root");
        fs::create_dir_all(&root).unwrap();
        let config = WatchConfig {
            coalesce: Duration::from_millis(10),
            fallback_interval: Duration::from_secs(3_600),
            force_fallback: true,
        };
        let (watch, events) = CollectorWatch::fake(std::slice::from_ref(&root), config);
        let base = Instant::now();
        for index in 0..1_000u64 {
            events.send_at(
                FakeWatchEvent::Changed(root.join(format!("file-{index}.jsonl"))),
                base,
            );
        }
        events.send_at(FakeWatchEvent::PermissionLost, base);
        assert_eq!(watch.status().pending_dirty_roots, 1);

        // Repeated resume calls coalesce stale hints and missed fallback ticks
        // into one bounded reconciliation with a fresh fallback deadline.
        watch.resume();
        watch.resume();
        assert!(watch.due(base));
        let action = watch
            .take_due(base)
            .expect("resume should request one reconciliation");
        assert!(action.rescan_required);
        assert_eq!(action.dirty_roots, 1);
        assert!(!action.fallback_due);
        assert!(
            watch.take_due(base).is_none(),
            "missed ticks must coalesce into one rescan"
        );
        assert!(!watch.due(base));
        assert_eq!(watch.status().pending_dirty_roots, 0);
        assert!(!watch.status().rescan_required);
        assert!(watch.next_deadline(base) > base);

        let file = root.join("next.jsonl");
        fs::write(&file, "1").unwrap();
        events.send_at(
            FakeWatchEvent::Changed(file),
            base + Duration::from_millis(1),
        );
        let action = watch
            .take_due(base + Duration::from_millis(20))
            .expect("post-resume change should coalesce");
        assert_eq!(action.dirty_roots, 1);
        assert!(!action.rescan_required);

        let missing = scratch.path().join("gone/root");
        fs::create_dir_all(missing.parent().unwrap()).unwrap();
        fs::remove_dir_all(missing.parent().unwrap()).unwrap();
        let (unwatchable, _events) = CollectorWatch::fake(
            std::slice::from_ref(&missing),
            WatchConfig {
                coalesce: Duration::ZERO,
                fallback_interval: Duration::from_secs(3_600),
                force_fallback: false,
            },
        );
        unwatchable.resume();
        let status = unwatchable.status();
        assert!(status.unwatchable);
        assert!(status.fallback_only);
        let action = unwatchable
            .take_due(Instant::now())
            .expect("unwatchable resume stays on bounded fallback");
        assert!(action.rescan_required);
    }

    const SYNTHETIC_SOURCE: &str = r#"#!/usr/bin/env python3
import json
import os
import sqlite3
import struct
import sys
from pathlib import Path

path = Path(os.environ["AGENTURM_PLUGIN_SOURCE_ROOT"])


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
    if path.suffix == ".db":
        if not path.exists():
            return None
        connection = sqlite3.connect(str(path), timeout=1.0)
        try:
            row = connection.execute("SELECT COALESCE(MAX(id), 0) FROM events").fetchone()
            return int(row[0]) if row else 0
        finally:
            connection.close()
    try:
        return int(path.read_text().strip() or "0")
    except FileNotFoundError:
        return None
    except ValueError:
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
            "plugin_id": request["plugin_id"],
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
            "event_id": f"watch-event-{number}",
            "revision": 0,
            "time_ns": str(1_700_000_000_000_000_000 + number),
            "identity": {"session_id": "watch-session"},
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
        let host = root.join("fixture_source.py");
        fs::write(&host, SYNTHETIC_SOURCE).unwrap();
        fs::set_permissions(&host, fs::Permissions::from_mode(0o700)).unwrap();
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

    fn pump_until(
        collector: &mut ConfiguredCollector,
        timeout: Duration,
        mut check: impl FnMut(&ConfiguredCollector) -> bool,
    ) {
        let deadline = Instant::now() + timeout;
        loop {
            let _ = collector.refresh();
            if check(collector) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "collector did not reach the expected state: rows={} sources={:?} status={:?}",
                observation_count(collector),
                collector
                    .source_ids
                    .iter()
                    .map(|id| id.as_str())
                    .collect::<Vec<_>>(),
                collector.watch.as_ref().map(|watch| watch.status())
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum RunMode {
        EventDriven,
        ForcedFallback,
    }

    fn run_generated_sequence(mode: RunMode) -> (usize, String) {
        let scratch = Scratch::new(match mode {
            RunMode::EventDriven => "event-driven",
            RunMode::ForcedFallback => "forced-fallback",
        });
        let workspace = scratch.path().join("workspace");
        let sessions = workspace.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let session = sessions.join("session.jsonl");
        fs::write(&session, "2").unwrap();
        let host = write_synthetic_plugin(scratch.path());
        let config_path = follow_config(scratch.path(), &sessions, "jsonl_tree", &host);
        let state = scratch.path().join("state");
        fs::create_dir_all(&state).unwrap();
        let database = state.join("history.sqlite");
        let stop = Arc::new(AtomicBool::new(false));
        let watch_config = WatchConfig {
            coalesce: Duration::ZERO,
            fallback_interval: match mode {
                RunMode::EventDriven => Duration::from_secs(3_600),
                RunMode::ForcedFallback => Duration::from_millis(20),
            },
            force_fallback: mode == RunMode::ForcedFallback,
        };
        let (mut collector, events) =
            open_synthetic_collector(&config_path, &database, &stop, watch_config);
        let timeout = Duration::from_secs(5);
        let _ = collector.refresh();
        assert_eq!(observation_count(&collector), 2);
        let source_id = collector.source_ids.first().unwrap().as_str().to_owned();
        assert_eq!(cursor(&collector, &source_id), "2");
        let notify = |events: &FakeWatchHandle, path: &Path| {
            if mode == RunMode::EventDriven {
                events.changed(path);
            }
        };

        // Append.
        fs::write(&session, "5").unwrap();
        notify(&events, &session);
        pump_until(&mut collector, timeout, |collector| {
            observation_count(collector) == 5
        });
        assert_eq!(cursor(&collector, &source_id), "5");

        // Rapid burst.
        fs::write(&session, "65").unwrap();
        if mode == RunMode::EventDriven {
            for _ in 0..2_000 {
                events.changed(&session);
            }
        }
        pump_until(&mut collector, timeout, |collector| {
            observation_count(collector) == 65
        });
        assert_eq!(cursor(&collector, &source_id), "65");

        // Atomic rename.
        let temporary = sessions.join(".session.jsonl.tmp");
        fs::write(&temporary, "70").unwrap();
        fs::rename(&temporary, &session).unwrap();
        notify(&events, &temporary);
        pump_until(&mut collector, timeout, |collector| {
            observation_count(collector) == 70
        });
        assert_eq!(cursor(&collector, &source_id), "70");

        // Log rotation.
        let rotated = sessions.join("session.jsonl.old");
        fs::rename(&session, &rotated).unwrap();
        fs::write(&session, "74").unwrap();
        notify(&events, &session);
        pump_until(&mut collector, timeout, |collector| {
            observation_count(collector) == 74
        });
        assert_eq!(cursor(&collector, &source_id), "74");

        // Deletion and recreation with the durable cursor preserved.
        fs::remove_file(&session).unwrap();
        notify(&events, &session);
        pump_until(&mut collector, timeout, |collector| {
            collector.source_ids.is_empty()
        });
        assert_eq!(observation_count(&collector), 74);
        fs::write(&session, "77").unwrap();
        notify(&events, &session);
        pump_until(&mut collector, timeout, |collector| {
            observation_count(collector) == 77 && !collector.source_ids.is_empty()
        });
        assert_eq!(cursor(&collector, &source_id), "77");

        // A notification is missed: event-driven uses the bounded manual
        // rescan hook; forced fallback waits for the bounded fallback timer.
        fs::write(&session, "79").unwrap();
        if mode == RunMode::EventDriven {
            collector.request_watch_rescan();
        }
        pump_until(&mut collector, timeout, |collector| {
            observation_count(collector) == 79
        });
        assert_eq!(cursor(&collector, &source_id), "79");

        // Explicit wake/rescan API and a final unchanged refresh (exactly once).
        fs::write(&session, "82").unwrap();
        if mode == RunMode::EventDriven {
            collector.request_watch_rescan();
        }
        pump_until(&mut collector, timeout, |collector| {
            observation_count(collector) == 82
        });
        let _ = collector.refresh();
        assert_eq!(observation_count(&collector), 82);
        assert_eq!(cursor(&collector, &source_id), "82");
        (
            observation_count(&collector),
            cursor(&collector, &source_id),
        )
    }

    #[test]
    fn append_burst_atomic_rename_rotation_delete_recreate_are_exactly_once() {
        if !python_available() {
            eprintln!("skipping synthetic watcher fixture: Python 3.10+ is unavailable");
            return;
        }
        let (events, cursor) = run_generated_sequence(RunMode::EventDriven);
        assert_eq!(events, 82);
        assert_eq!(cursor, "82");
    }

    #[test]
    fn event_driven_and_forced_fallback_match_counts_and_cursors() {
        if !python_available() {
            eprintln!("skipping synthetic watcher fixture: Python 3.10+ is unavailable");
            return;
        }
        let event_driven = run_generated_sequence(RunMode::EventDriven);
        let fallback = run_generated_sequence(RunMode::ForcedFallback);
        eprintln!(
            "D-021 comparison: event_driven events={} cursor={}; forced_fallback events={} cursor={}",
            event_driven.0, event_driven.1, fallback.0, fallback.1
        );
        assert_eq!(event_driven, (82, "82".to_owned()));
        assert_eq!(fallback, event_driven);
    }

    #[test]
    fn missed_notification_is_recovered_by_bounded_fallback_rescan() {
        if !python_available() {
            eprintln!("skipping synthetic watcher fixture: Python 3.10+ is unavailable");
            return;
        }
        let scratch = Scratch::new("missed");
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
        let watch_config = WatchConfig {
            coalesce: Duration::ZERO,
            fallback_interval: Duration::from_millis(20),
            force_fallback: true,
        };
        let (mut collector, events) =
            open_synthetic_collector(&config_path, &database, &stop, watch_config);
        let _ = collector.refresh();
        assert_eq!(observation_count(&collector), 1);
        let source_id = collector.source_ids.first().unwrap().as_str().to_owned();
        drop(events);
        fs::write(&session, "2").unwrap();
        pump_until(&mut collector, Duration::from_secs(5), |collector| {
            observation_count(collector) == 2
        });
        assert_eq!(cursor(&collector, &source_id), "2");
        let _ = collector.refresh();
        assert_eq!(observation_count(&collector), 2);
    }

    #[test]
    fn collector_loop_wakes_for_dirty_watch_hint_before_interval() {
        if !python_available() {
            eprintln!("skipping synthetic watcher fixture: Python 3.10+ is unavailable");
            return;
        }
        let scratch = Scratch::new("loop");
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
        let watch_config = WatchConfig {
            coalesce: Duration::ZERO,
            fallback_interval: Duration::from_secs(3_600),
            force_fallback: false,
        };
        let (collector, events) =
            open_synthetic_collector(&config_path, &database, &stop, watch_config);
        let (reports, report_rx) = mpsc::channel();
        let worker_stop = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            crate::local_collector::run(
                collector,
                Duration::from_secs(60),
                false,
                &worker_stop,
                |_| {},
                |_| {},
                move |report| {
                    let _ = reports.send(report);
                    Ok(())
                },
            )
        });
        let first = report_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("initial collection report");
        assert!(
            first.summary.contains("committed 1 observation"),
            "{}",
            first.summary
        );
        fs::write(&session, "4").unwrap();
        events.changed(&session);
        let started = Instant::now();
        let second = report_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("dirty watch hint should wake the collector before the 60s interval");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            second.summary.contains("committed 3 observation"),
            "{}",
            second.summary
        );
        stop.store(true, Ordering::Relaxed);
        let report = worker.join().unwrap().unwrap();
        assert!(report.cycles >= 2);
        let reader = Store::open_read_only(&database).unwrap();
        assert_eq!(reader.observations().unwrap().len(), 4);
    }

    #[test]
    fn wal_change_is_observed_on_sqlite_follow_root() {
        if !python_available() {
            eprintln!("skipping synthetic watcher fixture: Python 3.10+ is unavailable");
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
        let wal_path = workspace.join("opencode.db-wal");
        let host = write_synthetic_plugin(scratch.path());
        let config_path = follow_config(scratch.path(), &database_path, "sqlite_file", &host);
        let state = scratch.path().join("state");
        fs::create_dir_all(&state).unwrap();
        let database = state.join("history.sqlite");
        let stop = Arc::new(AtomicBool::new(false));
        let watch_config = WatchConfig {
            coalesce: Duration::ZERO,
            fallback_interval: Duration::from_secs(3_600),
            force_fallback: false,
        };
        let (mut collector, events) =
            open_synthetic_collector(&config_path, &database, &stop, watch_config);
        let _ = collector.refresh();
        assert_eq!(observation_count(&collector), 1);
        let source_id = collector.source_ids.first().unwrap().as_str().to_owned();
        writer
            .execute_batch("INSERT INTO events VALUES (2)")
            .unwrap();
        assert!(
            wal_path.exists(),
            "WAL mode fixture should keep its sidecar"
        );
        events.changed(&wal_path);
        pump_until(&mut collector, Duration::from_secs(5), |collector| {
            observation_count(collector) == 2
        });
        assert_eq!(cursor(&collector, &source_id), "2");
        let _ = collector.refresh();
        assert_eq!(observation_count(&collector), 2);
        drop(writer);
    }
}
