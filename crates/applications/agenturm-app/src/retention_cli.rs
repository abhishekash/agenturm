//! Explicit configuration and inspection of the writer's age policy.

use agenturm_store::{AutomaticRetentionPolicy, Store};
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
            let outcome = store
                .apply_current_automatic_retention()
                .map_err(|error| error.to_string())?;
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
                .apply_current_automatic_retention()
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
