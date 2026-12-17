//! Bounded, identity-aware process evidence for Host views and captures.
//!
//! Process existence is only that: a typed `HostProcess` observation never
//! establishes agent activity, completion or failure. Every row carries the
//! exact process identity (PID plus a platform start identity), and cached
//! summary evidence expires after `PROCESS_SAMPLE_AGE` or after a wake/resume
//! clock gap. Missing data stays distinguishable from a confirmed exit:
//! `Complete` snapshots may establish absence, while `Partial` and
//! `Inaccessible` samples only establish unknown evidence.

use agenturm_kernel::HostRuntime;
#[cfg(any(target_os = "macos", test))]
use agenturm_kernel::{HostProcess, MAX_HOST_PROCESSES};
use std::time::{Duration, Instant, SystemTime};

pub(super) const MAX_PROCESS_ENTRIES: usize = 1024;
pub(super) const PROCESS_SCAN_BUDGET: Duration = Duration::from_millis(40);
pub(super) const PROCESS_SAMPLE_AGE: Duration = Duration::from_secs(2);
const PROCESS_RESUME_DRIFT: Duration = Duration::from_secs(1);

pub(super) fn recognized_runtime(name: &str) -> Option<HostRuntime> {
    use HostRuntime::*;
    match name {
        "agenturm" => Some(Agenturm),
        "agenturm-plugin-host" => Some(PluginHost),
        "agenturm-storage-service" => Some(StorageService),
        "agenturm-codex-harness" => Some(CodexAdapter),
        "agenturm-pi-harness" => Some(PiAdapter),
        "agenturm-claude-harness" => Some(ClaudeAdapter),
        "agenturm-kiro-harness" => Some(KiroAdapter),
        "agenturm-opencode-harness" => Some(OpenCodeAdapter),
        "agenturm-connector" => Some(Connector),
        "codex" => Some(Codex),
        "pi" => Some(Pi),
        "claude" | "claude-code" => Some(Claude),
        "kiro-cli" | "kiro-cli-chat" => Some(Kiro),
        "opencode" => Some(OpenCode),
        _ => None,
    }
}

/// Exact process identity. A reused PID with a different start identity is a
/// different process and must not inherit earlier state.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct ProcessIdentity {
    pub(super) pid: u32,
    pub(super) start_ticks: u64,
}

#[cfg(test)]
impl ProcessIdentity {
    pub(super) fn from_process(process: &HostProcess) -> Self {
        Self {
            pid: process.pid,
            start_ticks: process.start_ticks,
        }
    }

    pub(super) fn matches(self, process: &HostProcess) -> bool {
        process.pid == self.pid && process.start_ticks == self.start_ticks
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProcessReadError {
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    Denied,
    Unavailable,
}

/// A bounded snapshot from a platform process reader. `partial` is set when
/// the entry/time bound was hit or a same-user candidate could not be read.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ProcessSnapshot {
    pub(super) processes: Vec<HostProcess>,
    pub(super) partial: bool,
}

#[cfg(any(target_os = "macos", test))]
impl ProcessSnapshot {
    #[cfg(test)]
    pub(super) fn complete(processes: Vec<HostProcess>) -> Self {
        Self {
            processes,
            partial: false,
        }
    }

    #[cfg(test)]
    pub(super) fn partial(processes: Vec<HostProcess>) -> Self {
        Self {
            processes,
            partial: true,
        }
    }

    fn into_evidence(mut self) -> ProcessEvidence {
        if self.processes.len() > MAX_HOST_PROCESSES {
            self.processes.truncate(MAX_HOST_PROCESSES);
            self.partial = true;
        }
        self.processes.sort_unstable_by_key(|process| process.pid);
        let before = self.processes.len();
        self.processes.dedup_by_key(|process| process.pid);
        if self.processes.len() != before {
            self.partial = true;
        }
        if self.partial {
            ProcessEvidence::Partial(self.processes)
        } else {
            ProcessEvidence::Complete(self.processes)
        }
    }
}

/// Complete observations, partial observations and inaccessible samples stay
/// distinct so absence is never promoted to a confirmed exit without a
/// complete successful sample.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ProcessEvidence {
    Complete(Vec<HostProcess>),
    Partial(Vec<HostProcess>),
    Inaccessible(ProcessReadError),
}

#[cfg(any(target_os = "macos", test))]
impl ProcessEvidence {
    #[cfg(target_os = "macos")]
    pub(super) fn host_sample_fields(&self) -> (Vec<HostProcess>, bool) {
        match self {
            Self::Complete(processes) => (processes.clone(), false),
            Self::Partial(processes) => (processes.clone(), true),
            Self::Inaccessible(_) => (Vec::new(), true),
        }
    }

    fn summary(&self) -> ProcessSummaryEvidence {
        match self {
            Self::Complete(processes) => ProcessSummaryEvidence::Observed(summarize(
                processes
                    .iter()
                    .map(|process| (process.runtime, process.resident_bytes)),
                false,
            )),
            Self::Partial(processes) => ProcessSummaryEvidence::Observed(summarize(
                processes
                    .iter()
                    .map(|process| (process.runtime, process.resident_bytes)),
                true,
            )),
            Self::Inaccessible(error) => ProcessSummaryEvidence::Inaccessible(*error),
        }
    }
}

#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ProcessPresence {
    Present(HostProcess),
    Exited,
    Unknown,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Debug)]
pub(super) struct ProcessTracker {
    evidence: ProcessEvidence,
}

#[cfg(any(target_os = "macos", test))]
impl ProcessTracker {
    fn new() -> Self {
        Self {
            evidence: ProcessEvidence::Inaccessible(ProcessReadError::Unavailable),
        }
    }

    fn observe(&mut self, evidence: ProcessEvidence) {
        self.evidence = evidence;
    }

    pub(super) fn evidence(&self) -> &ProcessEvidence {
        &self.evidence
    }

    #[cfg(test)]
    pub(super) fn presence(&self, identity: ProcessIdentity) -> ProcessPresence {
        match &self.evidence {
            ProcessEvidence::Complete(processes) => processes
                .iter()
                .find(|process| identity.matches(process))
                .map_or(ProcessPresence::Exited, |process| {
                    ProcessPresence::Present(process.clone())
                }),
            ProcessEvidence::Partial(processes) => processes
                .iter()
                .find(|process| identity.matches(process))
                .map_or(ProcessPresence::Unknown, |process| {
                    ProcessPresence::Present(process.clone())
                }),
            ProcessEvidence::Inaccessible(_) => ProcessPresence::Unknown,
        }
    }
}

pub(super) trait ProcessClock {
    fn monotonic(&self) -> Instant;
    fn wall(&self) -> SystemTime;
}

pub(super) struct SystemProcessClock;

impl ProcessClock for SystemProcessClock {
    fn monotonic(&self) -> Instant {
        Instant::now()
    }

    fn wall(&self) -> SystemTime {
        SystemTime::now()
    }
}

#[derive(Clone, Copy, Debug)]
struct CacheStamp {
    monotonic: Instant,
    wall: SystemTime,
}

impl CacheStamp {
    fn from_parts(monotonic: Instant, wall: SystemTime) -> Self {
        Self { monotonic, wall }
    }

    fn is_fresh(self, monotonic: Instant, wall: SystemTime) -> bool {
        let Some(mono_age) = monotonic.checked_duration_since(self.monotonic) else {
            return false;
        };
        let Ok(wall_age) = wall.duration_since(self.wall) else {
            return false;
        };
        mono_age < PROCESS_SAMPLE_AGE
            && wall_age < PROCESS_SAMPLE_AGE
            && wall_age.abs_diff(mono_age) <= PROCESS_RESUME_DRIFT
    }
}

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Debug)]
struct CachedSample {
    stamp: CacheStamp,
    evidence: ProcessEvidence,
}

/// Bounded, identity-aware sample cache. Stale, wake-gapped or explicitly
/// invalidated entries are cleared before a fresh reader call; a denied or
/// unavailable refresh never claims that previously observed processes exited.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug)]
pub(super) struct ProcessSampler {
    cached: Option<CachedSample>,
    tracker: ProcessTracker,
}

#[cfg(any(target_os = "macos", test))]
impl ProcessSampler {
    pub(super) fn new() -> Self {
        Self {
            cached: None,
            tracker: ProcessTracker::new(),
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.cached = None;
        self.tracker
            .observe(ProcessEvidence::Inaccessible(ProcessReadError::Unavailable));
    }

    pub(super) fn sample(
        &mut self,
        clock: &impl ProcessClock,
        read: impl FnOnce() -> Result<ProcessSnapshot, ProcessReadError>,
    ) -> ProcessEvidence {
        let monotonic = clock.monotonic();
        let wall = clock.wall();
        if let Some(cached) = &self.cached
            && cached.stamp.is_fresh(monotonic, wall)
        {
            return cached.evidence.clone();
        }
        if self.cached.is_some() {
            // Stale evidence, a wake gap or a clock discontinuity: clear the
            // transient entry before reading so no redraw can see it as current.
            self.invalidate();
        }
        let evidence = match read() {
            Ok(snapshot) => snapshot.into_evidence(),
            Err(error) => ProcessEvidence::Inaccessible(error),
        };
        self.tracker.observe(evidence.clone());
        self.cached = Some(CachedSample {
            stamp: CacheStamp::from_parts(monotonic, wall),
            evidence: evidence.clone(),
        });
        evidence
    }

    pub(super) fn evidence(&self) -> &ProcessEvidence {
        self.tracker.evidence()
    }

    #[cfg(test)]
    pub(super) fn presence(&self, identity: ProcessIdentity) -> ProcessPresence {
        self.tracker.presence(identity)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ProcessTotals {
    count: usize,
    rss_bytes: u64,
    missing_rss: usize,
}

impl ProcessTotals {
    fn record(&mut self, resident_bytes: Option<u64>) {
        self.count += 1;
        if let Some(rss) = resident_bytes {
            self.rss_bytes = self.rss_bytes.saturating_add(rss);
        } else {
            self.missing_rss += 1;
        }
    }

    fn display(self) -> String {
        if self.missing_rss == self.count && self.count != 0 {
            return format!("{} · RSS unavailable", self.count);
        }
        let prefix = if self.missing_rss == 0 { "" } else { "≥" };
        format!(
            "{} · {prefix}{} MiB RSS sum",
            self.count,
            self.rss_bytes / (1024 * 1024)
        )
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ProcessSample {
    pub(super) agenturm: ProcessTotals,
    pub(super) harnesses: ProcessTotals,
    pub(super) partial: bool,
}

impl ProcessSample {
    fn record(&mut self, runtime: HostRuntime, resident_bytes: Option<u64>) {
        use HostRuntime::*;
        let totals = match runtime {
            Codex | Pi | Claude | Kiro | OpenCode => &mut self.harnesses,
            _ => &mut self.agenturm,
        };
        totals.record(resident_bytes);
    }
}

#[cfg(any(target_os = "macos", test))]
fn summarize(
    processes: impl Iterator<Item = (HostRuntime, Option<u64>)>,
    partial: bool,
) -> ProcessSample {
    let mut sample = ProcessSample {
        partial,
        ..ProcessSample::default()
    };
    for (runtime, resident_bytes) in processes {
        sample.record(runtime, resident_bytes);
    }
    sample
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ProcessSummaryEvidence {
    Observed(ProcessSample),
    Inaccessible(ProcessReadError),
}

fn summary_rows(evidence: &ProcessSummaryEvidence) -> Vec<agenturm_kernel::MetricRow> {
    let row = |label: &str, value: String| agenturm_kernel::MetricRow {
        label: label.into(),
        value,
    };
    match evidence {
        ProcessSummaryEvidence::Observed(sample) => {
            let mut rows = vec![
                row("Same-user Agenturm processes", sample.agenturm.display()),
                row("Same-user harness processes", sample.harnesses.display()),
            ];
            if sample.partial {
                rows.push(row(
                    "Process sample",
                    "Partial · some entries were skipped".into(),
                ));
            }
            rows
        }
        ProcessSummaryEvidence::Inaccessible(ProcessReadError::Denied) => {
            vec![row("Process sample", "Unavailable · access denied".into())]
        }
        ProcessSummaryEvidence::Inaccessible(ProcessReadError::Unavailable) => {
            vec![row("Process sample", "Unavailable".into())]
        }
    }
}

#[cfg(target_os = "linux")]
use crate::cockpit_host::proc_field;

#[cfg(target_os = "linux")]
fn proc_uid(status: &str) -> Option<u32> {
    let mut fields = proc_field(status, "Uid")?.split_whitespace();
    let real: u32 = fields.next()?.parse().ok()?;
    let effective: u32 = fields.next()?.parse().ok()?;
    (real == effective).then_some(effective)
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{
        MAX_PROCESS_ENTRIES, PROCESS_SCAN_BUDGET, ProcessReadError, ProcessSample,
        ProcessSummaryEvidence, proc_field, proc_uid, recognized_runtime,
    };
    use crate::cockpit_host::{read_kib, read_proc};
    use std::path::Path;
    use std::time::{Duration, Instant};

    pub(super) fn current_summary() -> ProcessSummaryEvidence {
        let sample = read_proc("/proc/self/status")
            .and_then(|status| proc_uid(&status))
            .and_then(|uid| {
                scan_processes(
                    Path::new("/proc"),
                    uid,
                    MAX_PROCESS_ENTRIES,
                    PROCESS_SCAN_BUDGET,
                )
            });
        match sample {
            Some(sample) => ProcessSummaryEvidence::Observed(sample),
            None => ProcessSummaryEvidence::Inaccessible(ProcessReadError::Unavailable),
        }
    }

    pub(super) fn scan_processes(
        root: &Path,
        uid: u32,
        limit: usize,
        budget: Duration,
    ) -> Option<ProcessSample> {
        let start = Instant::now();
        let mut sample = ProcessSample::default();
        for (index, entry) in std::fs::read_dir(root).ok()?.enumerate() {
            if index == limit || start.elapsed() >= budget {
                sample.partial = true;
                break;
            }
            let Ok(entry) = entry else {
                sample.partial = true;
                continue;
            };
            if !entry.file_name().to_str().is_some_and(|name| {
                !name.is_empty()
                    && name.len() <= 10
                    && name.bytes().all(|byte| byte.is_ascii_digit())
            }) || !entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                continue;
            }
            let process = entry.path();
            let Some(status) = read_proc(process.join("status")) else {
                sample.partial = true;
                continue;
            };
            if proc_uid(&status) != Some(uid)
                || !proc_field(&status, "State").is_some_and(|state| {
                    !state.is_empty() && !matches!(state.as_bytes()[0], b'Z' | b'X' | b'x')
                })
            {
                continue;
            }
            let Some(name) = proc_field(&status, "Name") else {
                continue;
            };
            let runtime = recognized_runtime(name).or_else(|| {
                // Linux comm can truncate Rust adapter names. Read only the
                // executable link's basename, then immediately discard the path.
                name.starts_with("agenturm-")
                    .then(|| std::fs::read_link(process.join("exe")).ok())
                    .flatten()
                    .and_then(|path| path.file_name()?.to_str().and_then(recognized_runtime))
            });
            let Some(runtime) = runtime else {
                continue;
            };
            let rss_kib = read_kib(&status, "VmRSS");
            sample.record(runtime, rss_kib.and_then(|kib| kib.checked_mul(1024)));
        }
        Some(sample)
    }
}

#[cfg(target_os = "linux")]
static LINUX_SUMMARY_CACHE: std::sync::Mutex<Option<(CacheStamp, ProcessSummaryEvidence)>> =
    std::sync::Mutex::new(None);

#[cfg(target_os = "linux")]
pub(super) fn current_process_rows() -> Vec<agenturm_kernel::MetricRow> {
    let clock = SystemProcessClock;
    let monotonic = clock.monotonic();
    let wall = clock.wall();
    let evidence = {
        let Ok(mut cache) = LINUX_SUMMARY_CACHE.lock() else {
            return summary_rows(&ProcessSummaryEvidence::Inaccessible(
                ProcessReadError::Unavailable,
            ));
        };
        if let Some((stamp, evidence)) = &*cache
            && stamp.is_fresh(monotonic, wall)
        {
            evidence.clone()
        } else {
            *cache = None;
            let evidence = linux::current_summary();
            *cache = Some((CacheStamp::from_parts(monotonic, wall), evidence.clone()));
            evidence
        }
    };
    summary_rows(&evidence)
}

#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "macos")]
static DARWIN_SAMPLER: std::sync::Mutex<Option<ProcessSampler>> = std::sync::Mutex::new(None);

/// Clear transient cached process evidence after an explicit resume.
pub(super) fn invalidate() {
    #[cfg(target_os = "linux")]
    if let Ok(mut cache) = LINUX_SUMMARY_CACHE.lock() {
        *cache = None;
    }
    #[cfg(target_os = "macos")]
    if let Ok(mut cache) = DARWIN_SAMPLER.lock() {
        *cache = None;
    }
}

#[cfg(target_os = "macos")]
pub(super) fn darwin_host_sample() -> ProcessEvidence {
    let Ok(mut cache) = DARWIN_SAMPLER.lock() else {
        return ProcessEvidence::Inaccessible(ProcessReadError::Unavailable);
    };
    let sampler = cache.get_or_insert_with(ProcessSampler::new);
    let _ = sampler.sample(&SystemProcessClock, darwin::read_snapshot);
    sampler.evidence().clone()
}

#[cfg(target_os = "macos")]
pub(super) fn current_process_rows() -> Vec<agenturm_kernel::MetricRow> {
    summary_rows(&darwin_host_sample().summary())
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use agenturm_kernel::HostProcessState;
    use std::sync::Mutex;

    struct ManualClock {
        state: Mutex<(Instant, SystemTime)>,
    }

    impl ManualClock {
        fn new() -> Self {
            Self {
                state: Mutex::new((
                    Instant::now(),
                    SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000),
                )),
            }
        }

        fn advance(&self, monotonic: Duration, wall: Duration) {
            let mut state = self.state.lock().unwrap();
            state.0 = state.0.checked_add(monotonic).unwrap_or(state.0);
            state.1 = state.1.checked_add(wall).unwrap_or(state.1);
        }

        fn shift_wall_back(&self, delta: Duration) {
            let mut state = self.state.lock().unwrap();
            state.1 = state.1.checked_sub(delta).unwrap_or(state.1);
        }
    }

    impl ProcessClock for ManualClock {
        fn monotonic(&self) -> Instant {
            self.state.lock().unwrap().0
        }

        fn wall(&self) -> SystemTime {
            self.state.lock().unwrap().1
        }
    }

    fn process(
        pid: u32,
        start_ticks: u64,
        runtime: HostRuntime,
        state: HostProcessState,
    ) -> HostProcess {
        HostProcess {
            pid,
            parent_pid: None,
            start_ticks,
            runtime,
            state: Some(state),
            resident_bytes: Some(1024 * 1024),
            user_ticks: Some(1),
            system_ticks: Some(2),
            working_directory_name: Some("fixture-project".into()),
        }
    }

    #[test]
    fn reused_pid_does_not_inherit_state_or_history_identity() {
        let clock = ManualClock::new();
        let mut sampler = ProcessSampler::new();
        let first = process(42, 100, HostRuntime::Codex, HostProcessState::Sleeping);
        let first_identity = ProcessIdentity::from_process(&first);
        sampler.sample(&clock, || {
            Ok(ProcessSnapshot::complete(vec![first.clone()]))
        });
        assert_eq!(
            sampler.presence(first_identity),
            ProcessPresence::Present(first)
        );

        clock.advance(PROCESS_SAMPLE_AGE, PROCESS_SAMPLE_AGE);
        let reused = process(42, 200, HostRuntime::Claude, HostProcessState::Running);
        let reused_identity = ProcessIdentity::from_process(&reused);
        let evidence = sampler.sample(&clock, || {
            Ok(ProcessSnapshot::complete(vec![reused.clone()]))
        });
        assert_eq!(evidence, ProcessEvidence::Complete(vec![reused]));
        assert_eq!(sampler.presence(first_identity), ProcessPresence::Exited);
        assert_eq!(
            sampler.presence(reused_identity),
            ProcessPresence::Present(process(
                42,
                200,
                HostRuntime::Claude,
                HostProcessState::Running
            ))
        );
    }

    #[test]
    fn parent_exit_keeps_the_child_observed_by_its_own_identity() {
        let clock = ManualClock::new();
        let mut sampler = ProcessSampler::new();
        let mut child = process(11, 200, HostRuntime::Codex, HostProcessState::Sleeping);
        child.parent_pid = Some(10);
        let parent = process(10, 100, HostRuntime::Agenturm, HostProcessState::Running);
        let parent_identity = ProcessIdentity::from_process(&parent);
        let child_identity = ProcessIdentity::from_process(&child);
        sampler.sample(&clock, || {
            Ok(ProcessSnapshot::complete(vec![parent, child.clone()]))
        });

        clock.advance(PROCESS_SAMPLE_AGE, PROCESS_SAMPLE_AGE);
        child.parent_pid = Some(1);
        let evidence = sampler.sample(&clock, || {
            Ok(ProcessSnapshot::complete(vec![child.clone()]))
        });
        assert_eq!(sampler.presence(parent_identity), ProcessPresence::Exited);
        assert_eq!(
            sampler.presence(child_identity),
            ProcessPresence::Present(child)
        );
        let ProcessEvidence::Complete(rows) = evidence else {
            panic!("expected complete evidence");
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].parent_pid, Some(1));
    }

    #[test]
    fn stale_and_wake_gap_samples_are_cleared_before_resampling() {
        let clock = ManualClock::new();
        let mut sampler = ProcessSampler::new();
        let observed = process(7, 77, HostRuntime::Codex, HostProcessState::Running);
        let identity = ProcessIdentity::from_process(&observed);
        let mut reads = 0;
        let first = sampler.sample(&clock, || {
            reads += 1;
            Ok(ProcessSnapshot::complete(vec![observed.clone()]))
        });
        assert_eq!(first, ProcessEvidence::Complete(vec![observed]));
        assert_eq!(reads, 1);

        clock.advance(Duration::from_millis(500), Duration::from_millis(500));
        sampler.sample(&clock, || {
            panic!("fresh cached sample should be reused");
        });
        assert_eq!(reads, 1);

        // Age beyond the bounded lifetime forces a new read.
        clock.advance(PROCESS_SAMPLE_AGE, PROCESS_SAMPLE_AGE);
        sampler.sample(&clock, || {
            reads += 1;
            Err(ProcessReadError::Denied)
        });
        assert_eq!(reads, 2);
        assert_eq!(
            sampler.evidence(),
            &ProcessEvidence::Inaccessible(ProcessReadError::Denied)
        );
        assert_eq!(sampler.presence(identity), ProcessPresence::Unknown);

        // Resume from sleep: monotonic time may barely advance while wall time
        // jumps. The stale cache entry must be cleared, not returned.
        clock.advance(Duration::from_secs(3), Duration::from_secs(3));
        sampler.sample(&clock, || {
            reads += 1;
            Ok(ProcessSnapshot::complete(vec![process(
                8,
                88,
                HostRuntime::Pi,
                HostProcessState::Idle,
            )]))
        });
        assert_eq!(reads, 3);
        clock.advance(Duration::from_millis(50), Duration::from_secs(30));
        sampler.sample(&clock, || {
            reads += 1;
            Err(ProcessReadError::Unavailable)
        });
        assert_eq!(reads, 4);
        assert_eq!(sampler.presence(identity), ProcessPresence::Unknown);

        // A backward wall step is a clock discontinuity, never a negative age.
        clock.shift_wall_back(Duration::from_secs(120));
        sampler.sample(&clock, || {
            reads += 1;
            Ok(ProcessSnapshot::complete(Vec::new()))
        });
        assert_eq!(reads, 5);

        // Explicit resume invalidation clears transient entries immediately.
        sampler.invalidate();
        sampler.sample(&clock, || {
            reads += 1;
            Ok(ProcessSnapshot::partial(vec![process(
                9,
                99,
                HostRuntime::Kiro,
                HostProcessState::Stopped,
            )]))
        });
        assert_eq!(reads, 6);
    }

    #[test]
    fn permission_errors_are_inaccessible_not_exited_or_empty() {
        let clock = ManualClock::new();
        let mut sampler = ProcessSampler::new();
        let observed = process(21, 210, HostRuntime::Claude, HostProcessState::Sleeping);
        let identity = ProcessIdentity::from_process(&observed);
        sampler.sample(&clock, || Ok(ProcessSnapshot::complete(vec![observed])));
        clock.advance(PROCESS_SAMPLE_AGE, PROCESS_SAMPLE_AGE);
        let evidence = sampler.sample(&clock, || Err(ProcessReadError::Denied));
        assert_eq!(
            evidence,
            ProcessEvidence::Inaccessible(ProcessReadError::Denied)
        );
        assert_eq!(sampler.presence(identity), ProcessPresence::Unknown);
        let rows = summary_rows(&evidence.summary());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "Process sample");
        assert_eq!(rows[0].value, "Unavailable · access denied");

        let partial = ProcessSnapshot::partial(Vec::new()).into_evidence();
        assert_eq!(
            summary_rows(&partial.summary())[2].value,
            "Partial · some entries were skipped"
        );
        assert_eq!(
            summary_rows(&ProcessEvidence::Inaccessible(ProcessReadError::Unavailable).summary())
                [0]
            .value,
            "Unavailable"
        );
    }

    #[test]
    fn budget_exhaustion_is_partial_and_absence_is_unknown() {
        let clock = ManualClock::new();
        let mut sampler = ProcessSampler::new();
        let known = process(31, 310, HostRuntime::Codex, HostProcessState::Running);
        let known_identity = ProcessIdentity::from_process(&known);
        sampler.sample(&clock, || Ok(ProcessSnapshot::complete(vec![known])));

        clock.advance(PROCESS_SAMPLE_AGE, PROCESS_SAMPLE_AGE);
        let capped: Vec<_> = (0..(MAX_HOST_PROCESSES + 5))
            .map(|index| {
                process(
                    100 + index as u32,
                    1000 + index as u64,
                    HostRuntime::Pi,
                    HostProcessState::Sleeping,
                )
            })
            .collect();
        let evidence = sampler.sample(&clock, || Ok(ProcessSnapshot::complete(capped)));
        let ProcessEvidence::Partial(rows) = &evidence else {
            panic!("rows beyond the host bound must mark the sample partial");
        };
        assert_eq!(rows.len(), MAX_HOST_PROCESSES);
        assert_eq!(sampler.presence(known_identity), ProcessPresence::Unknown);

        // A partial snapshot that omits a previously known process cannot
        // establish exit; a complete snapshot can.
        clock.advance(PROCESS_SAMPLE_AGE, PROCESS_SAMPLE_AGE);
        sampler.sample(&clock, || Ok(ProcessSnapshot::partial(Vec::new())));
        assert_eq!(sampler.presence(known_identity), ProcessPresence::Unknown);
        clock.advance(PROCESS_SAMPLE_AGE, PROCESS_SAMPLE_AGE);
        let complete = sampler.sample(&clock, || Ok(ProcessSnapshot::complete(Vec::new())));
        assert_eq!(complete, ProcessEvidence::Complete(Vec::new()));
        assert_eq!(sampler.presence(known_identity), ProcessPresence::Exited);
    }

    #[test]
    fn a_disappeared_process_is_exited_only_after_a_complete_sample() {
        let clock = ManualClock::new();
        let mut sampler = ProcessSampler::new();
        let observed = process(41, 410, HostRuntime::OpenCode, HostProcessState::Running);
        let identity = ProcessIdentity::from_process(&observed);
        sampler.sample(&clock, || Ok(ProcessSnapshot::complete(vec![observed])));
        clock.advance(PROCESS_SAMPLE_AGE, PROCESS_SAMPLE_AGE);
        sampler.sample(&clock, || Ok(ProcessSnapshot::complete(Vec::new())));
        assert_eq!(sampler.presence(identity), ProcessPresence::Exited);
        let rows = summary_rows(&sampler.evidence().summary());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].value, "0 · 0 MiB RSS sum");
        assert_eq!(rows[1].value, "0 · 0 MiB RSS sum");
    }

    #[test]
    fn complete_snapshot_summaries_keep_runtime_groups_and_missing_rss_honest() {
        let mut agenturm = process(51, 510, HostRuntime::Agenturm, HostProcessState::Running);
        agenturm.resident_bytes = Some(2 * 1024 * 1024);
        let mut codex = process(52, 520, HostRuntime::Codex, HostProcessState::Sleeping);
        codex.resident_bytes = Some(3 * 1024 * 1024);
        let mut claude = process(53, 530, HostRuntime::Claude, HostProcessState::Idle);
        claude.resident_bytes = None;
        let evidence = ProcessSnapshot::complete(vec![claude, codex, agenturm]).into_evidence();
        let ProcessEvidence::Complete(rows) = &evidence else {
            panic!("complete snapshot expected");
        };
        assert_eq!(
            rows.iter().map(|row| row.pid).collect::<Vec<_>>(),
            [51, 52, 53]
        );
        let summary = summary_rows(&evidence.summary());
        assert_eq!(summary.len(), 2);
        assert_eq!(summary[0].value, "1 · 2 MiB RSS sum");
        assert_eq!(summary[1].value, "2 · ≥3 MiB RSS sum");
    }

    #[cfg(all(test, target_os = "linux"))]
    mod linux_tests {
        use super::*;
        use agenturm_kernel::HostRuntime;
        use std::fs;
        use std::os::unix::fs::symlink;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[test]
        fn samples_only_same_uid_known_live_names_and_uses_bounded_rss() {
            let procfs = Scratch::new();
            procfs.process("101", "agenturm", 10, "S", Some(1024));
            procfs.process("102", "agenturm-openco", 10, "R", Some(2048));
            symlink(
                "/private/install/agenturm-opencode-harness",
                procfs.0.join("102/exe"),
            )
            .unwrap();
            procfs.process("103", "codex", 10, "S", Some(8192));
            procfs.process("104", "claude", 10, "S", None);
            procfs.process("105", "pi", 11, "R", Some(99_000));
            procfs.process("106", "opencode", 10, "Z", Some(99_000));
            procfs.process("107", "node", 10, "R", Some(99_000));
            fs::write(procfs.0.join("107/cmdline"), b"codex\0private args").unwrap();
            fs::write(procfs.0.join("107/environ"), b"SECRET=private value").unwrap();
            procfs.process("108", "kiro-cli", 10, "R", Some(99_000));
            fs::write(procfs.0.join("108/status"), "x".repeat(8193)).unwrap();

            let sample = linux::scan_processes(&procfs.0, 10, 20, Duration::from_secs(60)).unwrap();
            assert!(sample.partial);
            assert_eq!(
                sample.agenturm,
                ProcessTotals {
                    count: 2,
                    rss_bytes: 3072 * 1024,
                    missing_rss: 0
                }
            );
            assert_eq!(
                sample.harnesses,
                ProcessTotals {
                    count: 2,
                    rss_bytes: 8192 * 1024,
                    missing_rss: 1
                }
            );
            let rows = summary_rows(&ProcessSummaryEvidence::Observed(sample));
            assert_eq!(rows[0].value, "2 · 3 MiB RSS sum");
            assert_eq!(rows[1].value, "2 · ≥8 MiB RSS sum");
            assert_eq!(rows[2].label, "Process sample");
        }

        #[test]
        fn entry_and_time_limits_mark_the_sample_as_partial() {
            let procfs = Scratch::new();
            for pid in ["201", "202", "203"] {
                procfs.process(pid, "codex", 10, "S", None);
            }
            let sample = linux::scan_processes(&procfs.0, 10, 2, Duration::from_secs(60)).unwrap();
            assert_eq!(sample.harnesses.count, 2);
            assert_eq!(sample.harnesses.display(), "2 · RSS unavailable");
            assert!(sample.partial);
            assert!(
                summary_rows(&ProcessSummaryEvidence::Observed(sample))[2]
                    .value
                    .contains("Partial")
            );
            assert!(
                linux::scan_processes(&procfs.0, 10, 20, Duration::ZERO)
                    .unwrap()
                    .partial
            );
        }

        #[test]
        fn rejects_mixed_real_and_effective_uids() {
            assert_eq!(proc_uid("Uid:\t1000\t0\t0\t0\n"), None);
            assert_eq!(proc_uid("Uid:\t1000\t1000\t1000\t1000\n"), Some(1000));
        }

        #[test]
        fn recognized_runtime_names_cover_agenturm_and_harness_processes() {
            assert_eq!(recognized_runtime("agenturm"), Some(HostRuntime::Agenturm));
            assert_eq!(
                recognized_runtime("agenturm-codex-harness"),
                Some(HostRuntime::CodexAdapter)
            );
            assert_eq!(recognized_runtime("codex"), Some(HostRuntime::Codex));
            assert_eq!(recognized_runtime("node"), None);
        }

        struct Scratch(PathBuf);

        impl Scratch {
            fn new() -> Self {
                static NEXT: AtomicUsize = AtomicUsize::new(0);
                let path = std::env::temp_dir().join(format!(
                    "agenturm-proc-sample-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                fs::create_dir(&path).unwrap();
                Self(path)
            }

            fn process(&self, pid: &str, name: &str, uid: u32, state: &str, rss_kib: Option<u64>) {
                let process = self.0.join(pid);
                fs::create_dir(&process).unwrap();
                let mut status =
                    format!("Name:\t{name}\nState:\t{state}\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n");
                if let Some(rss) = rss_kib {
                    status.push_str(&format!("VmRSS:\t{rss} kB\n"));
                }
                fs::write(process.join("status"), status).unwrap();
            }
        }

        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }
}
