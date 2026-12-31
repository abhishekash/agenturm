//! Explicit host measurement capture and bounded retained-history reads.

use agenturm_kernel::{
    ExtensionId, HostSample, ObservationPage, ObservationPosition, ObservationQuery,
    ObservationStore, is_host_source,
};
use agenturm_store::{MAX_HOST_HISTORY_PAGE, Store};
use serde::Deserialize;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const USAGE: &str = "agenturm host record --db <path> --source-id host.<label> [--watch [--interval-ms <1000..60000>]]\nagenturm host history --db <path> [--source-id host.<label>] [--limit <1..64>] [--before <position-json>]";
const DEFAULT_INTERVAL_MS: u64 = 5_000;
const INTERVAL_MS: std::ops::RangeInclusive<u64> = 1_000..=60_000;
const HOST_CURSOR_PREFIX: &str = "host-sample-v1:";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HostCaptureConfig {
    source_id: String,
    interval_ms: Option<u64>,
}

#[derive(Debug)]
pub(super) struct HostCaptureSchedule {
    pub source: ExtensionId,
    interval: Duration,
    next_capture: Instant,
}

pub(super) struct HostCaptureResult {
    pub source: ExtensionId,
    pub inserted: Result<usize, String>,
}

impl HostCaptureConfig {
    pub fn validate(self) -> Result<HostCaptureSchedule, String> {
        if !cfg!(any(target_os = "linux", target_os = "macos")) {
            return Err(
                "Managed Host capture requires Linux procfs or macOS host statistics".into(),
            );
        }
        if !is_host_source(&self.source_id) {
            return Err("Managed Host capture requires a host.<label> source ID".into());
        }
        let source = ExtensionId::parse(self.source_id)
            .map_err(|_| "Invalid managed Host capture source ID")?;
        let interval_ms = self.interval_ms.unwrap_or(DEFAULT_INTERVAL_MS);
        if !INTERVAL_MS.contains(&interval_ms) {
            return Err("Managed Host capture interval must be 1000 to 60000 milliseconds".into());
        }
        Ok(HostCaptureSchedule {
            source,
            interval: Duration::from_millis(interval_ms),
            next_capture: Instant::now(),
        })
    }
}

impl HostCaptureSchedule {
    pub fn capture_due(&mut self, store: &mut impl ObservationStore) -> Option<HostCaptureResult> {
        self.capture_due_at(Instant::now(), store, default_host_capture)
    }

    fn capture_due_at(
        &mut self,
        now: Instant,
        store: &mut impl ObservationStore,
        capture: impl FnOnce() -> Result<HostSample, String>,
    ) -> Option<HostCaptureResult> {
        if now < self.next_capture {
            return None;
        }
        let result = capture_host_sample(store, &self.source, capture);
        self.next_capture = now + self.interval;
        Some(HostCaptureResult {
            source: self.source.clone(),
            inserted: result.map(|receipt| receipt.inserted),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostOptions {
    db: Option<PathBuf>,
    settings: HostSettings,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum HostSettings {
    Record {
        source: ExtensionId,
        watch: Option<Duration>,
    },
    History(ObservationQuery),
}

pub(super) fn parse(args: &[String], broker: bool) -> Result<HostOptions, String> {
    let (verb, mut args) = args.split_first().ok_or(USAGE)?;
    let (mut db, mut source, mut limit, mut before, mut interval) = (None, None, None, None, None);
    let mut watch = false;
    while let Some((flag, rest)) = args.split_first() {
        args = rest;
        if flag == "--watch" && !watch && verb == "record" {
            watch = true;
            continue;
        }
        let (value, rest) = args
            .split_first()
            .filter(|(value, _)| !value.is_empty() && !value.starts_with("--"))
            .ok_or(USAGE)?;
        args = rest;
        match flag.as_str() {
            "--db" if !broker && db.is_none() => db = Some(PathBuf::from(value)),
            "--source-id" if source.is_none() && is_host_source(value) => {
                source = Some(ExtensionId::parse(value.clone()).map_err(|_| USAGE)?);
            }
            "--interval-ms" if verb == "record" && interval.is_none() => {
                interval = Some(Duration::from_millis(
                    value
                        .parse()
                        .ok()
                        .filter(|ms| INTERVAL_MS.contains(ms))
                        .ok_or(USAGE)?,
                ));
            }
            "--limit" if verb == "history" && limit.is_none() => {
                limit = Some(
                    value
                        .parse()
                        .ok()
                        .filter(|value| (1..=MAX_HOST_HISTORY_PAGE).contains(value))
                        .ok_or(USAGE)?,
                );
            }
            "--before" if verb == "history" && before.is_none() => {
                before =
                    Some(serde_json::from_str::<ObservationPosition>(value).map_err(|_| USAGE)?);
            }
            _ => return Err(USAGE.into()),
        }
    }
    if !broker && db.is_none() {
        return Err(USAGE.into());
    }
    let settings = match verb.as_str() {
        "record" if watch || interval.is_none() => HostSettings::Record {
            source: source.ok_or(USAGE)?,
            watch: watch.then(|| interval.unwrap_or(Duration::from_millis(DEFAULT_INTERVAL_MS))),
        },
        "history" => HostSettings::History(ObservationQuery {
            harness_id: source.map(|source| source.as_str().to_owned()),
            snapshot_id: before.as_ref().map(|position| position.snapshot_id),
            before,
            ..ObservationQuery::latest(limit.unwrap_or(MAX_HOST_HISTORY_PAGE))
        }),
        _ => return Err(USAGE.into()),
    };
    Ok(HostOptions { db, settings })
}

pub fn execute(options: &HostOptions, output: impl Write) -> Result<(), String> {
    let db = options.db.as_deref().ok_or(USAGE)?;
    match &options.settings {
        HostSettings::History(query) => {
            let store = Store::open_read_only(db).map_err(|error| error.to_string())?;
            print_page(
                store
                    .query_host_history(query, None)
                    .map_err(|error| error.to_string())?,
                output,
            )
        }
        HostSettings::Record { source, watch } => {
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                let _ = (source, watch, output);
                Err("Host capture requires Linux procfs or macOS host statistics".into())
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                let mut store = Store::open_collector(db).map_err(|error| error.to_string())?;
                record(&mut store, source, *watch, output)
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn execute_broker(
    options: &HostOptions,
    mut store: agenturm_storage_service::NativeStore,
    output: impl Write,
) -> Result<(), String> {
    match &options.settings {
        HostSettings::History(query) => {
            let identity = store
                .history_identity()
                .map_err(|error| error.to_string())?;
            let store = store
                .with_workspace_identity(&identity)
                .map_err(|error| error.to_string())?;
            print_page(
                store
                    .query_host_history(query)
                    .map_err(|error| error.to_string())?,
                output,
            )
        }
        HostSettings::Record { source, watch } => record(&mut store, source, *watch, output),
    }
}

fn print_page(page: ObservationPage, mut output: impl Write) -> Result<(), String> {
    let result = serde_json::json!({
        "snapshot_id":page.snapshot_id,
        "older":page.older_position(),
        "samples":page.observations,
    });
    writeln!(output, "{result}").map_err(|error| error.to_string())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn record(
    store: &mut impl ObservationStore,
    source: &ExtensionId,
    watch: Option<Duration>,
    mut output: impl Write,
) -> Result<(), String> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let stop = Arc::new(AtomicBool::new(false));
    let _signals = crate::WatchSignalRegistrations::new(Arc::clone(&stop))?;
    while !stop.load(Ordering::Relaxed) {
        let receipt = commit_sample(store, source)?;
        if let Err(error) = writeln!(
            output,
            "{}",
            serde_json::json!({
                "source_id":source.as_str(), "event_id":receipt.event_id, "inserted":receipt.inserted
            })
        )
        .and_then(|()| output.flush())
        {
            if error.kind() == std::io::ErrorKind::BrokenPipe {
                break;
            }
            return Err(error.to_string());
        }
        let Some(interval) = watch else {
            break;
        };
        let next = Instant::now() + interval;
        while let Some(remaining) = next.checked_duration_since(Instant::now()) {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(50)));
        }
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn default_host_capture() -> Result<HostSample, String> {
    crate::cockpit_host::capture()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn default_host_capture() -> Result<HostSample, String> {
    Err("Host capture requires Linux procfs or macOS host statistics".into())
}

#[derive(Debug)]
struct HostReceipt {
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    event_id: String,
    inserted: usize,
}

fn commit_sample(
    store: &mut impl ObservationStore,
    source: &ExtensionId,
) -> Result<HostReceipt, String> {
    capture_host_sample(store, source, default_host_capture)
}

fn capture_host_sample(
    store: &mut impl ObservationStore,
    source: &ExtensionId,
    capture: impl FnOnce() -> Result<HostSample, String>,
) -> Result<HostReceipt, String> {
    use std::io::Read;
    use std::time::{SystemTime, UNIX_EPOCH};

    // Reject unauthorized principals and foreign checkpoint formats before
    // reading host metrics. The commit independently checks source grant and CAS.
    let cursor = validate_host_capture_target(store, source)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| u64::try_from(time.as_nanos()).ok())
        .ok_or("Cannot time-stamp the host sample")?;
    let mut identity = [0_u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut identity))
        .map_err(|_| "Cannot generate a host event ID")?;
    let event_id = format!("{HOST_CURSOR_PREFIX}{:032x}", u128::from_be_bytes(identity));
    let sample = capture()?;
    commit_host_sample(store, source, cursor.as_deref(), event_id, now, sample)
}

fn validate_host_capture_target(
    store: &impl ObservationStore,
    source: &ExtensionId,
) -> Result<Option<String>, String> {
    if !is_host_source(source.as_str()) {
        return Err("Managed Host capture requires a host.<label> source ID".into());
    }
    let cursor = store.source_cursor(source.as_str())?;
    if cursor
        .as_deref()
        .is_some_and(|cursor| !cursor.starts_with(HOST_CURSOR_PREFIX))
    {
        return Err("Host source already belongs to another collector format".into());
    }
    Ok(cursor)
}

fn commit_host_sample(
    store: &mut impl ObservationStore,
    source: &ExtensionId,
    cursor: Option<&str>,
    event_id: String,
    observed_at_unix_ns: u64,
    sample: HostSample,
) -> Result<HostReceipt, String> {
    use agenturm_kernel::{Observation, ObservationIdentity, ObservationKind};

    if !is_host_source(source.as_str()) {
        return Err("Managed Host capture requires a host.<label> source ID".into());
    }
    if cursor.is_some_and(|cursor| !cursor.starts_with(HOST_CURSOR_PREFIX)) {
        return Err("Host source already belongs to another collector format".into());
    }
    if !sample.is_valid() {
        return Err("Invalid host sample".into());
    }
    let row = Observation {
        harness_id: source.clone(),
        identity: ObservationIdentity::source(),
        event_id: event_id.clone(),
        revision: 0,
        observed_at_unix_ns,
        kind: ObservationKind::HostSample(sample),
    };
    let receipt = store.commit(source.as_str(), cursor, &event_id, &[row])?;
    Ok(HostReceipt {
        event_id,
        inserted: receipt.inserted,
    })
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use agenturm_kernel::{
        HostCpu, HostPlatform, HostProcess, HostRuntime, Observation, ObservationKind,
    };
    use std::cell::Cell;
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn synthetic_sample(hostname: &str) -> HostSample {
        HostSample {
            boot_id: "12345678-1234-1234-1234-123456789abc".into(),
            hostname: Some(hostname.into()),
            platform: Some(if cfg!(target_os = "macos") {
                HostPlatform::MacOs
            } else {
                HostPlatform::Linux
            }),
            clock_ticks_per_second: Some(100),
            cpu: Some(HostCpu {
                user_ticks: Some(10),
                nice_ticks: Some(1),
                system_ticks: Some(2),
                idle_ticks: Some(3),
                io_wait_ticks: None,
                irq_ticks: None,
                soft_irq_ticks: None,
                steal_ticks: None,
            }),
            load_1m_milli: Some(125),
            load_5m_milli: None,
            load_15m_milli: Some(0),
            memory_total_bytes: Some(8 * 1024 * 1024 * 1024),
            memory_available_bytes: Some(4 * 1024 * 1024 * 1024),
            disk_free_bytes: Some(200 * 1024 * 1024 * 1024),
            disk_total_bytes: Some(500 * 1024 * 1024 * 1024),
            processes: Vec::new(),
            processes_partial: true,
        }
    }

    fn times(page: &ObservationPage) -> Vec<u64> {
        page.observations
            .iter()
            .map(|row| row.observed_at_unix_ns)
            .collect()
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "agenturm-host-cli-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir_all(&root).unwrap();
            Self(fs::canonicalize(root).unwrap())
        }

        fn db(&self) -> PathBuf {
            self.0.join("history.sqlite")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn config_and_cli_validate_host_source_interval_and_history_bounds() {
        let config = |text: &str| serde_json::from_str::<HostCaptureConfig>(text);
        let schedule = config(r#"{"source_id":"host.workstation","interval_ms":1500}"#)
            .unwrap()
            .validate()
            .unwrap();
        assert_eq!(schedule.source.as_str(), "host.workstation");
        assert_eq!(schedule.interval, Duration::from_millis(1500));
        let default = config(r#"{"source_id":"host.workstation"}"#)
            .unwrap()
            .validate()
            .unwrap();
        assert_eq!(default.interval, Duration::from_millis(DEFAULT_INTERVAL_MS));
        for invalid in [
            r#"{"source_id":"harness.codex"}"#,
            r#"{"source_id":"host."}"#,
            r#"{"source_id":"host.workstation","interval_ms":999}"#,
            r#"{"source_id":"host.workstation","interval_ms":60001}"#,
        ] {
            assert!(config(invalid).unwrap().validate().is_err(), "{invalid}");
        }
        assert!(config(r#"{"source_id":"host.workstation","extra":true}"#).is_err());

        let record = parse(
            &args(&[
                "record",
                "--db",
                "history.sqlite",
                "--source-id",
                "host.workstation",
                "--watch",
                "--interval-ms",
                "1500",
            ]),
            false,
        )
        .unwrap();
        let HostSettings::Record { source, watch } = record.settings else {
            panic!("expected record settings");
        };
        assert_eq!(source.as_str(), "host.workstation");
        assert_eq!(watch, Some(Duration::from_millis(1500)));

        let one_shot = parse(
            &args(&[
                "record",
                "--db",
                "history.sqlite",
                "--source-id",
                "host.workstation",
            ]),
            false,
        )
        .unwrap();
        let HostSettings::Record { watch, .. } = one_shot.settings else {
            panic!("expected record settings");
        };
        assert_eq!(watch, None);

        let history = parse(
            &args(&[
                "history",
                "--db",
                "history.sqlite",
                "--source-id",
                "host.workstation",
                "--limit",
                "2",
            ]),
            false,
        )
        .unwrap();
        let HostSettings::History(query) = history.settings else {
            panic!("expected history settings");
        };
        assert_eq!(query.harness_id.as_deref(), Some("host.workstation"));
        assert_eq!(query.limit, 2);

        for invalid in [
            args(&[
                "record",
                "--db",
                "history.sqlite",
                "--source-id",
                "harness.codex",
            ]),
            args(&["record", "--db", "history.sqlite", "--source-id", "host."]),
            args(&[
                "record",
                "--db",
                "history.sqlite",
                "--source-id",
                "host.workstation",
                "--interval-ms",
                "1000",
            ]),
            args(&["history", "--db", "history.sqlite", "--limit", "0"]),
            args(&["history", "--db", "history.sqlite", "--limit", "65"]),
            args(&[
                "history",
                "--db",
                "history.sqlite",
                "--source-id",
                "harness.codex",
            ]),
            args(&["record", "--source-id", "host.workstation"]),
        ] {
            assert!(parse(&invalid, false).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn schedule_records_repeated_intervals_and_isolates_sampler_errors() {
        let mut store = Store::open(":memory:").unwrap();
        let source = ExtensionId::parse("host.fixture").unwrap();
        let start = Instant::now();
        let mut schedule = HostCaptureSchedule {
            source: source.clone(),
            interval: Duration::from_secs(2),
            next_capture: start,
        };
        let calls = Cell::new(0);
        let first = schedule
            .capture_due_at(start, &mut store, || {
                calls.set(calls.get() + 1);
                Ok(synthetic_sample("fixture-host"))
            })
            .unwrap();
        assert_eq!(first.source, source);
        assert_eq!(first.inserted.unwrap(), 1);
        assert_eq!(schedule.next_capture, start + Duration::from_secs(2));
        assert!(
            schedule
                .capture_due_at(start + Duration::from_millis(1999), &mut store, || {
                    panic!("sampler must not run before the interval")
                })
                .is_none()
        );
        assert_eq!(calls.get(), 1);

        let second = schedule
            .capture_due_at(start + Duration::from_secs(2), &mut store, || {
                Ok(synthetic_sample("fixture-host"))
            })
            .unwrap();
        assert_eq!(second.inserted.unwrap(), 1);
        assert_eq!(schedule.next_capture, start + Duration::from_secs(4));
        let page = store
            .query_host_history(&ObservationQuery::latest(10), None)
            .unwrap();
        assert_eq!(page.observations.len(), 2);
        assert!(page.observations.iter().all(|row| row.harness_id == source));

        let failed = schedule
            .capture_due_at(start + Duration::from_secs(4), &mut store, || {
                Err("metrics denied".into())
            })
            .unwrap();
        assert_eq!(failed.inserted.unwrap_err(), "metrics denied");
        assert_eq!(schedule.next_capture, start + Duration::from_secs(6));
        assert_eq!(
            store
                .query_host_history(&ObservationQuery::latest(10), None)
                .unwrap()
                .observations
                .len(),
            2
        );
    }

    #[test]
    fn capture_refuses_unhosted_sources_foreign_formats_and_invalid_samples_before_sampling() {
        let mut store = Store::open(":memory:").unwrap();
        let called = Cell::new(false);
        let bad_source = ExtensionId::parse("harness.codex").unwrap();
        let error = capture_host_sample(&mut store, &bad_source, || {
            called.set(true);
            Ok(synthetic_sample("fixture-host"))
        })
        .unwrap_err();
        assert!(error.contains("host.<label>"));
        assert!(!called.get());
        assert!(store.observation_page(10).unwrap().observations.is_empty());

        let host_source = ExtensionId::parse("host.foreign").unwrap();
        let cursor = validate_host_capture_target(&store, &host_source).unwrap();
        assert_eq!(cursor, None);
        commit_host_sample(
            &mut store,
            &host_source,
            cursor.as_deref(),
            "foreign-cursor".into(),
            10,
            synthetic_sample("fixture-host"),
        )
        .unwrap();
        let error = validate_host_capture_target(&store, &host_source).unwrap_err();
        assert!(error.contains("another collector format"));
        let called = Cell::new(false);
        let error = capture_host_sample(&mut store, &host_source, || {
            called.set(true);
            Ok(synthetic_sample("fixture-host"))
        })
        .unwrap_err();
        assert!(error.contains("another collector format"));
        assert!(!called.get());

        let valid_source = ExtensionId::parse("host.valid").unwrap();
        let cursor = validate_host_capture_target(&store, &valid_source).unwrap();
        let mut invalid = synthetic_sample("fixture-host");
        invalid.boot_id = "not-a-uuid".into();
        assert!(
            commit_host_sample(
                &mut store,
                &valid_source,
                cursor.as_deref(),
                "host-sample-v1:invalid".into(),
                11,
                invalid,
            )
            .is_err()
        );
        assert!(
            !store
                .observation_page(20)
                .unwrap()
                .observations
                .iter()
                .any(|row| row.harness_id == valid_source)
        );
    }

    #[test]
    fn one_shot_cli_record_and_history_reopen_with_real_capture() {
        let scratch = Scratch::new();
        let db = scratch.db();
        let db_text = db.to_string_lossy().into_owned();
        let mut output = Vec::new();
        let options = parse(
            &args(&["record", "--db", &db_text, "--source-id", "host.local"]),
            false,
        )
        .unwrap();
        execute(&options, &mut output).unwrap();
        let receipt: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(receipt["source_id"], "host.local");
        assert_eq!(receipt["inserted"], 1);
        assert!(
            receipt["event_id"]
                .as_str()
                .is_some_and(|event_id| event_id.starts_with(HOST_CURSOR_PREFIX))
        );

        let reader = Store::open_read_only(&db).unwrap();
        let page = reader
            .query_host_history(
                &ObservationQuery {
                    harness_id: Some("host.local".into()),
                    ..ObservationQuery::latest(10)
                },
                None,
            )
            .unwrap();
        assert_eq!(page.observations.len(), 1);
        let row = &page.observations[0];
        assert_eq!(row.harness_id.as_str(), "host.local");
        assert!(row.observed_at_unix_ns > 0);
        assert_eq!(row.identity, agenturm_kernel::ObservationIdentity::source());
        let ObservationKind::HostSample(sample) = &row.kind else {
            panic!("expected host sample");
        };
        assert!(sample.is_valid());
        let expected_platform = if cfg!(target_os = "macos") {
            HostPlatform::MacOs
        } else {
            HostPlatform::Linux
        };
        assert_eq!(sample.platform, Some(expected_platform));
        assert_eq!(sample.boot_id.len(), 36);
        drop(reader);

        let mut history = Vec::new();
        let options = parse(
            &args(&["history", "--db", &db_text, "--source-id", "host.local"]),
            false,
        )
        .unwrap();
        execute(&options, &mut history).unwrap();
        let page: serde_json::Value = serde_json::from_slice(&history).unwrap();
        let samples = page["samples"].as_array().unwrap();
        assert_eq!(samples.len(), 1);
        let recorded: Observation = serde_json::from_value(samples[0].clone()).unwrap();
        assert_eq!(recorded.harness_id.as_str(), "host.local");
        assert!(matches!(recorded.kind, ObservationKind::HostSample(_)));

        let reopened = Store::open_read_only(&db).unwrap();
        assert_eq!(
            reopened
                .query_host_history(
                    &ObservationQuery {
                        harness_id: Some("host.local".into()),
                        ..ObservationQuery::latest(10)
                    },
                    None,
                )
                .unwrap()
                .observations
                .len(),
            1
        );
    }

    #[test]
    fn host_history_pages_remain_bounded_pinned_and_retain_two_sources_across_reopen() {
        let scratch = Scratch::new();
        let db = scratch.db();
        let alpha = ExtensionId::parse("host.alpha").unwrap();
        let beta = ExtensionId::parse("host.beta").unwrap();
        let db_text = db.to_string_lossy().into_owned();
        {
            let mut store = Store::open_collector(&db).unwrap();
            for number in 1..=5_u64 {
                let cursor = validate_host_capture_target(&store, &alpha).unwrap();
                commit_host_sample(
                    &mut store,
                    &alpha,
                    cursor.as_deref(),
                    format!("host-sample-v1:{number:032x}"),
                    number * 100,
                    synthetic_sample("alpha-host"),
                )
                .unwrap();
            }
            for (number, timestamp) in [(1_u64, 350_u64), (2, 450)] {
                let cursor = validate_host_capture_target(&store, &beta).unwrap();
                commit_host_sample(
                    &mut store,
                    &beta,
                    cursor.as_deref(),
                    format!("host-sample-v1:{number:032x}"),
                    timestamp,
                    synthetic_sample("beta-host"),
                )
                .unwrap();
            }
            assert!(
                store
                    .query_observations(&ObservationQuery::latest(20))
                    .unwrap()
                    .observations
                    .is_empty()
            );

            let latest = store
                .query_host_history(
                    &ObservationQuery {
                        harness_id: Some("host.alpha".into()),
                        ..ObservationQuery::latest(2)
                    },
                    None,
                )
                .unwrap();
            assert_eq!(times(&latest), vec![400, 500]);
            assert!(latest.has_more);
            let position = latest.older_position().unwrap();
            let older = store
                .query_host_history(
                    &ObservationQuery {
                        harness_id: Some("host.alpha".into()),
                        snapshot_id: Some(position.snapshot_id),
                        before: Some(position.clone()),
                        ..ObservationQuery::latest(2)
                    },
                    None,
                )
                .unwrap();
            assert_eq!(times(&older), vec![200, 300]);
            assert!(older.has_more);
            let oldest_position = older.older_position().unwrap();
            let oldest = store
                .query_host_history(
                    &ObservationQuery {
                        harness_id: Some("host.alpha".into()),
                        snapshot_id: Some(oldest_position.snapshot_id),
                        before: Some(oldest_position),
                        ..ObservationQuery::latest(2)
                    },
                    None,
                )
                .unwrap();
            assert_eq!(times(&oldest), vec![100]);
            assert!(!oldest.has_more);

            let snapshot = latest.snapshot_id;
            let cursor = validate_host_capture_target(&store, &alpha).unwrap();
            commit_host_sample(
                &mut store,
                &alpha,
                cursor.as_deref(),
                "host-sample-v1:00000000000000000000000000000006".into(),
                600,
                synthetic_sample("alpha-host"),
            )
            .unwrap();
            let pinned = store
                .query_host_history(
                    &ObservationQuery {
                        harness_id: Some("host.alpha".into()),
                        snapshot_id: Some(snapshot),
                        ..ObservationQuery::latest(2)
                    },
                    None,
                )
                .unwrap();
            assert_eq!(times(&pinned), vec![400, 500]);
            let newest = store
                .query_host_history(
                    &ObservationQuery {
                        harness_id: Some("host.alpha".into()),
                        ..ObservationQuery::latest(2)
                    },
                    None,
                )
                .unwrap();
            assert_eq!(times(&newest), vec![500, 600]);

            let beta_page = store
                .query_host_history(
                    &ObservationQuery {
                        harness_id: Some("host.beta".into()),
                        ..ObservationQuery::latest(10)
                    },
                    None,
                )
                .unwrap();
            assert_eq!(times(&beta_page), vec![350, 450]);
            assert!(beta_page.observations.iter().all(|row| {
                row.harness_id == beta
                    && matches!(
                        &row.kind,
                        ObservationKind::HostSample(sample)
                            if sample.hostname.as_deref() == Some("beta-host")
                    )
            }));
            let all = store
                .query_host_history(&ObservationQuery::latest(10), None)
                .unwrap();
            assert_eq!(all.observations.len(), 8);
            assert!(all.observations.iter().any(|row| row.harness_id == alpha));
            assert!(all.observations.iter().any(|row| row.harness_id == beta));

            let mut output = Vec::new();
            let options = parse(
                &args(&[
                    "history",
                    "--db",
                    &db_text,
                    "--source-id",
                    "host.alpha",
                    "--limit",
                    "2",
                    "--before",
                    &serde_json::to_string(&position).unwrap(),
                ]),
                false,
            )
            .unwrap();
            execute(&options, &mut output).unwrap();
            let page: serde_json::Value = serde_json::from_slice(&output).unwrap();
            let samples = page["samples"].as_array().unwrap();
            assert_eq!(samples.len(), 2);
            let page_times = samples
                .iter()
                .map(|row| row["observed_at_unix_ns"].as_u64().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(page_times, vec![200, 300]);
        }

        let reader = Store::open_read_only(&db).unwrap();
        assert!(
            reader
                .query_observations(&ObservationQuery::latest(20))
                .unwrap()
                .observations
                .is_empty()
        );
        assert_eq!(
            times(
                &reader
                    .query_host_history(
                        &ObservationQuery {
                            harness_id: Some("host.alpha".into()),
                            ..ObservationQuery::latest(10)
                        },
                        None,
                    )
                    .unwrap()
            ),
            vec![100, 200, 300, 400, 500, 600]
        );
        drop(reader);
        let reopened = Store::open_collector(&db).unwrap();
        assert_eq!(
            times(
                &reopened
                    .query_host_history(
                        &ObservationQuery {
                            harness_id: Some("host.alpha".into()),
                            ..ObservationQuery::latest(10)
                        },
                        None,
                    )
                    .unwrap()
            ),
            vec![100, 200, 300, 400, 500, 600]
        );
    }

    #[test]
    fn host_samples_require_explicit_host_history_and_stay_out_of_ordinary_queries() {
        let mut store = Store::open(":memory:").unwrap();
        let host = ExtensionId::parse("host.privacy").unwrap();
        let mut sample = synthetic_sample("privacy-host");
        sample.processes.push(HostProcess {
            pid: 42,
            parent_pid: Some(1),
            start_ticks: 10,
            runtime: HostRuntime::Codex,
            state: None,
            resident_bytes: Some(4096),
            user_ticks: None,
            system_ticks: None,
            working_directory_name: Some("privacy-project".into()),
        });
        assert!(sample.is_valid());
        let cursor = validate_host_capture_target(&store, &host).unwrap();
        commit_host_sample(
            &mut store,
            &host,
            cursor.as_deref(),
            "host-sample-v1:00000000000000000000000000000001".into(),
            100,
            sample,
        )
        .unwrap();

        let query = ObservationQuery::latest(10);
        assert!(
            store
                .query_observations(&query)
                .unwrap()
                .observations
                .is_empty()
        );
        assert!(store.observation_page(10).unwrap().observations.is_empty());
        assert!(
            store
                .query_observations_from_sources(&query, &BTreeSet::from([host.clone()]))
                .unwrap()
                .observations
                .is_empty()
        );
        let other_allowed = BTreeSet::from([ExtensionId::parse("harness.codex").unwrap()]);
        assert!(
            store
                .query_host_history(&query, Some(&other_allowed))
                .unwrap()
                .observations
                .is_empty()
        );

        let explicit = store
            .query_host_history(&query, Some(&BTreeSet::from([host])))
            .unwrap();
        assert_eq!(explicit.observations.len(), 1);
        let ObservationKind::HostSample(recorded) = &explicit.observations[0].kind else {
            panic!("expected host sample");
        };
        assert_eq!(recorded.hostname.as_deref(), Some("privacy-host"));
        assert_eq!(
            recorded.processes[0].working_directory_name.as_deref(),
            Some("privacy-project")
        );
    }

    #[test]
    fn competing_writer_process_is_refused_and_reader_history_still_works() {
        const CHILD_DB: &str = "AGENTURM_TEST_HOST_CLI_WRITER_DATABASE";
        const CHILD_MODE: &str = "AGENTURM_TEST_HOST_CLI_WRITER_MODE";
        const TEST_NAME: &str =
            "host_cli::tests::competing_writer_process_is_refused_and_reader_history_still_works";

        if let Some(database) = std::env::var_os(CHILD_DB) {
            let db_text = database.to_string_lossy().into_owned();
            let mut output = Vec::new();
            if std::env::var_os(CHILD_MODE).is_some_and(|mode| mode == "record") {
                let options = parse(
                    &args(&["record", "--db", &db_text, "--source-id", "host.contended"]),
                    false,
                )
                .unwrap();
                let error = execute(&options, &mut output).unwrap_err();
                assert!(error.to_lowercase().contains("lease"), "{error}");
                assert!(output.is_empty());
            } else {
                let options = parse(
                    &args(&["history", "--db", &db_text, "--source-id", "host.alpha"]),
                    false,
                )
                .unwrap();
                execute(&options, &mut output).unwrap();
                let page: serde_json::Value = serde_json::from_slice(&output).unwrap();
                assert_eq!(page["samples"].as_array().unwrap().len(), 1);
            }
            return;
        }

        let scratch = Scratch::new();
        let db = scratch.db();
        let mut writer = Store::open_collector(&db).unwrap();
        let alpha = ExtensionId::parse("host.alpha").unwrap();
        let cursor = validate_host_capture_target(&writer, &alpha).unwrap();
        commit_host_sample(
            &mut writer,
            &alpha,
            cursor.as_deref(),
            "host-sample-v1:00000000000000000000000000000001".into(),
            1,
            synthetic_sample("alpha-host"),
        )
        .unwrap();
        let run_child = |mode: &str| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST_NAME, "--nocapture"])
                .env(CHILD_DB, &db)
                .env(CHILD_MODE, mode)
                .output()
                .unwrap()
        };
        let blocked = run_child("record");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&blocked.stdout),
            String::from_utf8_lossy(&blocked.stderr)
        );
        assert!(blocked.status.success(), "{text}");
        assert!(text.contains("1 passed"), "{text}");
        let reader = run_child("history");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&reader.stdout),
            String::from_utf8_lossy(&reader.stderr)
        );
        assert!(reader.status.success(), "{text}");
        assert!(text.contains("1 passed"), "{text}");
        drop(writer);
    }
}
