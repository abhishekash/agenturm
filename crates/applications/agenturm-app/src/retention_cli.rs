//! Explicit configuration and inspection of the writer's age policy.

use crate::local_collector::{BoundedMaintenanceOutcome, advance_bounded_retention_maintenance};
use agenturm_store::{AutomaticRetentionPolicy, RetentionOutcome, Store};
use std::path::PathBuf;
use std::time::Duration;
pub(super) const USAGE: &str = "agenturm retention <status|set|disable|run> --db <path> [--max-age-days <positive-days>]\nFor broker history use agenturm broker retention with --broker-config in place of --db.";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetentionOptions {
    db: Option<PathBuf>,
    action: Action,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Action {
    Status,
    Set(AutomaticRetentionPolicy),
    Run,
}

pub(super) fn parse(args: &[String], broker: bool) -> Result<RetentionOptions, String> {
    let [verb, flags @ ..] = args else {
        return Err(USAGE.into());
    };
    let mut db = None;
    let mut age = None;
    let (pairs, remainder) = flags.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(USAGE.into());
    }
    for [flag, value] in pairs {
        match flag.as_str() {
            "--db" if !broker && db.is_none() && !value.is_empty() && !value.starts_with("--") => {
                db = Some(value.into())
            }
            "--max-age-days" if age.is_none() => age = Some(parse_age(value)?),
            _ => return Err(USAGE.into()),
        }
    }
    if !broker && db.is_none() {
        return Err(USAGE.into());
    }
    let action = match (verb.as_str(), age) {
        ("status", None) => Action::Status,
        ("set", Some(age)) => Action::Set(AutomaticRetentionPolicy {
            max_age_ns: Some(age),
        }),
        ("disable", None) => Action::Set(AutomaticRetentionPolicy { max_age_ns: None }),
        ("run", None) => Action::Run,
        _ => return Err(USAGE.into()),
    };
    Ok(RetentionOptions { db, action })
}

fn parse_age(value: &str) -> Result<u64, String> {
    let days: f64 = value
        .parse()
        .map_err(|_| "Retention days must be positive and finite")?;
    if !days.is_finite() || days <= 0.0 {
        return Err("Retention days must be positive and finite".into());
    }
    let duration = Duration::try_from_secs_f64(days * 86_400.0)
        .map_err(|_| "Retention days exceed the supported range")?;
    let ns = u64::try_from(duration.as_nanos())
        .map_err(|_| "Retention days exceed the supported range")?;
    AutomaticRetentionPolicy {
        max_age_ns: Some(ns),
    }
    .validate()
    .map_err(|_| "Retention days exceed the supported range")?;
    Ok(ns)
}

fn encode(value: &impl serde::Serialize) -> Result<String, String> {
    serde_json::to_string_pretty(value)
        .map(|value| value + "\n")
        .map_err(|_| "Could not encode retention status".into())
}

pub fn execute_retention(options: &RetentionOptions) -> Result<String, String> {
    let db = options.db.as_ref().ok_or("Supply a history database")?;
    match options.action {
        Action::Status => {
            let store = Store::open_read_only(db).map_err(|error| error.to_string())?;
            encode(
                &store
                    .automatic_retention_status()
                    .map_err(|error| error.to_string())?,
            )
        }
        Action::Set(policy) => {
            let mut store = Store::open_collector(db).map_err(|error| error.to_string())?;
            store
                .set_automatic_retention(policy)
                .map_err(|error| error.to_string())?;
            encode(
                &store
                    .automatic_retention_status()
                    .map_err(|error| error.to_string())?,
            )
        }
        Action::Run => {
            if !db.is_file() {
                return Err("Automatic retention requires an existing history".into());
            }
            let mut store = Store::open_collector(db).map_err(|error| error.to_string())?;
            let bounded = advance_bounded_retention_maintenance(&mut store, db)?;
            let outcome = match bounded {
                BoundedMaintenanceOutcome::Advanced(step) => {
                    step.cutoff_unix_ns.map(|cutoff_unix_ns| RetentionOutcome {
                        cutoff_unix_ns,
                        removed_observations: step.removed_observations,
                        minimum_snapshot_id: step.minimum_snapshot_id,
                    })
                }
                BoundedMaintenanceOutcome::Idle | BoundedMaintenanceOutcome::Protected => None,
            };
            encode(
                &serde_json::json!({"outcome": outcome, "status": store.automatic_retention_status().map_err(|error| error.to_string())?}),
            )
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn execute_broker(
    options: &RetentionOptions,
    store: &agenturm_storage_service::NativeStore,
) -> Result<String, String> {
    match options.action {
        Action::Status => encode(
            &store
                .automatic_retention_status()
                .map_err(|error| error.to_string())?,
        ),
        Action::Set(policy) => encode(
            &store
                .set_automatic_retention(policy)
                .map_err(|error| error.to_string())?,
        ),
        Action::Run => {
            let outcome = store
                .advance_bounded_retention_maintenance()
                .map_err(|error| error.to_string())?;
            encode(
                &serde_json::json!({"outcome": outcome, "status": store.automatic_retention_status().map_err(|error| error.to_string())?}),
            )
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod v2_b01_tests {
    use crate::{ConfiguredCollector, ValidatedCollectionConfig};
    use agenturm_store::{AutomaticRetentionPolicy, Store};
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    const DAY_NS: u64 = 86_400 * 1_000_000_000;
    static UNIQUE: AtomicU64 = AtomicU64::new(0);

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "agenturm-retention-startup-{}-{}",
                std::process::id(),
                UNIQUE.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn empty_config(root: &Path) -> ValidatedCollectionConfig {
        ValidatedCollectionConfig {
            provider_display_names: BTreeMap::new(),
            roster_formats: BTreeMap::new(),
            plugin_host: root.join("plugin-host"),
            sources: Vec::new(),
            follow: None,
            native_scope: None,
            host_capture: None,
        }
    }

    fn start_managed_collector(deferred: bool, db: &Path, config: ValidatedCollectionConfig) {
        let store = Store::open_collector(db).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let collector = if deferred {
            ConfiguredCollector::with_local_store_deferred(
                config,
                db.to_owned(),
                store,
                Some(&stop),
            )
        } else {
            ConfiguredCollector::with_local_store(config, db.to_owned(), store, Some(&stop))
        }
        .unwrap();
        drop(collector);
    }

    #[test]
    fn v2_b01_explicit_retention_survives_both_managed_startup_paths() {
        for deferred in [false, true] {
            let root = Scratch::new();
            let db = root.0.join("history.sqlite");
            let mut store = Store::open_collector(&db).unwrap();
            store
                .set_automatic_retention(AutomaticRetentionPolicy {
                    max_age_ns: Some(30 * DAY_NS),
                })
                .unwrap();
            drop(store);
            start_managed_collector(deferred, &db, empty_config(&root.0));
            let saved = Store::open_read_only(&db).unwrap();
            assert_eq!(
                saved.automatic_retention_status().unwrap().policy,
                Some(AutomaticRetentionPolicy {
                    max_age_ns: Some(30 * DAY_NS)
                })
            );
            drop(saved);

            let mut store = Store::open_collector(&db).unwrap();
            store
                .set_automatic_retention(AutomaticRetentionPolicy { max_age_ns: None })
                .unwrap();
            drop(store);
            start_managed_collector(deferred, &db, empty_config(&root.0));
            let saved = Store::open_read_only(&db).unwrap();
            assert_eq!(
                saved.automatic_retention_status().unwrap().policy,
                Some(AutomaticRetentionPolicy { max_age_ns: None })
            );
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod v2_b05_tests {
    use super::{execute_broker, execute_retention, parse};
    use agenturm_kernel::{Observation, ObservationIdentity, ObservationKind, ObservationStore};
    use agenturm_store::{AutomaticRetentionPolicy, Store, WorkspaceAnchor, WorkspaceLedger};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    const DAY_NS: u64 = 86_400 * 1_000_000_000;
    static UNIQUE: AtomicU64 = AtomicU64::new(0);

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "agenturm-retention-b05-{}-{}",
                std::process::id(),
                UNIQUE.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn now_ns() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
    }

    fn seed_old(db: &Path, count: usize, session: &str, now: u64) {
        let mut store = Store::open_collector(db).unwrap();
        let mut start = 0;
        let mut chunk = 0;
        while start < count {
            let end = (start + 400).min(count);
            let rows: Vec<Observation> = (start..end)
                .map(|index| Observation {
                    harness_id: agenturm_kernel::ExtensionId::parse("harness.fixture").unwrap(),
                    event_id: format!("{session}-event-{index}"),
                    revision: 0,
                    identity: ObservationIdentity::session(session),
                    observed_at_unix_ns: now - 60 * DAY_NS + index as u64,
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
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(30 * DAY_NS),
            })
            .unwrap();
    }

    fn install_empty_protection_schema(db: &Path) {
        let store = Store::open_collector(db).unwrap();
        let history_identity = store.history_identity().unwrap();
        drop(store);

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

    fn run_options(db: &Path) -> super::RetentionOptions {
        parse(
            &[
                "run".into(),
                "--db".into(),
                db.to_string_lossy().into_owned(),
            ],
            false,
        )
        .unwrap()
    }

    #[test]
    fn v2_b05_retention_run_is_bounded_per_invocation() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        seed_old(&db, 1201, "run-session", now_ns());
        install_empty_protection_schema(&db);
        let options = run_options(&db);

        let first: serde_json::Value =
            serde_json::from_str(&execute_retention(&options).unwrap()).unwrap();
        assert_eq!(first["outcome"]["removed_observations"], 500);
        assert_eq!(first["status"]["cutoff_unix_ns"], 0);
        assert_eq!(
            Store::open_read_only(&db)
                .unwrap()
                .observations()
                .unwrap()
                .len(),
            701
        );

        let second: serde_json::Value =
            serde_json::from_str(&execute_retention(&options).unwrap()).unwrap();
        assert_eq!(second["outcome"]["removed_observations"], 500);
        assert_eq!(second["status"]["cutoff_unix_ns"], 0);
        assert_eq!(
            Store::open_read_only(&db)
                .unwrap()
                .observations()
                .unwrap()
                .len(),
            201
        );

        let third: serde_json::Value =
            serde_json::from_str(&execute_retention(&options).unwrap()).unwrap();
        assert_eq!(third["outcome"]["removed_observations"], 201);
        assert!(third["status"]["cutoff_unix_ns"].as_u64().unwrap() > 0);
        assert_eq!(
            Store::open_read_only(&db)
                .unwrap()
                .observations()
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn v2_b05_retention_run_preserves_saved_task_protection() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let now = now_ns();
        seed_old(&db, 5, "protected-run-session", now);
        WorkspaceLedger::open(&db)
            .unwrap()
            .create_task(
                Some(&WorkspaceAnchor {
                    harness_id: agenturm_kernel::ExtensionId::parse("harness.fixture").unwrap(),
                    session_id: "protected-run-session".into(),
                    worker_id: None,
                    turn_id: None,
                }),
                "Protected run task",
                "Keep evidence",
            )
            .unwrap();
        let result: serde_json::Value =
            serde_json::from_str(&execute_retention(&run_options(&db)).unwrap()).unwrap();
        assert!(result["outcome"].is_null());
        assert_eq!(result["status"]["cutoff_unix_ns"], 0);
        let store = Store::open_read_only(&db).unwrap();
        assert_eq!(store.observations().unwrap().len(), 5);
        assert!(store.retention_maintenance_status().unwrap().is_none());
    }

    #[test]
    fn v2_b05_broker_execute_broker_run_is_bounded_and_preserves_unresolved_reason() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        seed_old(&db, 1201, "broker-run-session", now_ns());
        install_empty_protection_schema(&db);
        let socket = scratch.0.join("broker.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let history = db.clone();
        let server = std::thread::spawn(move || {
            let mut store = Store::open_collector(&history).unwrap();
            let allowed = std::collections::BTreeSet::new();
            for _ in 0..3 {
                let (stream, _) = listener.accept().unwrap();
                agenturm_storage_service::test_transport::serve_once(
                    stream, &mut store, &allowed, &history,
                )
                .unwrap();
            }
        });
        let client = agenturm_storage_service::test_transport::connect(&socket).unwrap();
        let options = parse(&["run".into()], true).unwrap();

        let first: serde_json::Value =
            serde_json::from_str(&execute_broker(&options, &client).unwrap()).unwrap();
        assert_eq!(first["outcome"]["removed_observations"], 500);
        assert_eq!(first["status"]["cutoff_unix_ns"], 0);
        let store = Store::open_read_only(&db).unwrap();
        assert_eq!(store.observations().unwrap().len(), 701);
        let status = store.retention_maintenance_status().unwrap().unwrap();
        assert_eq!(status.batches_committed, 1);
        assert_eq!(status.removed_observations, 500);
        drop(store);

        let mut sidecar = db.as_os_str().to_os_string();
        sidecar.push(".workspace.sqlite");
        let sidecar = PathBuf::from(sidecar);
        std::fs::write(&sidecar, b"not a sqlite workspace sidecar").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let error = execute_broker(&options, &client).unwrap_err();
        assert!(error.contains("protection state is unresolved"), "{error}");
        assert!(error.contains("saved-task ledger"), "{error}");
        assert!(!error.contains("broker history is unavailable"), "{error}");
        server.join().unwrap();

        let store = Store::open_read_only(&db).unwrap();
        assert_eq!(store.observations().unwrap().len(), 701);
        assert_eq!(
            store
                .retention_maintenance_status()
                .unwrap()
                .unwrap()
                .batches_committed,
            1
        );
        assert_eq!(
            store.automatic_retention_status().unwrap().cutoff_unix_ns,
            0
        );
    }

    #[test]
    fn v2_b05_retention_run_fails_closed_on_unresolved_protection() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        seed_old(&db, 5, "unresolved-run-session", now_ns());
        let mut sidecar = db.as_os_str().to_os_string();
        sidecar.push(".workspace.sqlite");
        let sidecar = PathBuf::from(sidecar);
        std::fs::write(&sidecar, b"not a sqlite workspace sidecar").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let error = execute_retention(&run_options(&db)).unwrap_err();
        assert!(error.contains("protection state is unresolved"), "{error}");
        let store = Store::open_read_only(&db).unwrap();
        assert_eq!(store.observations().unwrap().len(), 5);
        assert!(store.retention_maintenance_status().unwrap().is_none());
        assert_eq!(
            store.automatic_retention_status().unwrap().cutoff_unix_ns,
            0
        );
    }
}
