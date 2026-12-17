//! Compatibility for persisted age policies and explicit retention commands.

use crate::{Result, RetentionOutcome, Store, StoreError, retention};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// Retained evidence is not age-pruned by default.
pub const DEFAULT_RETENTION_AGE_NS: Option<u64> = None;
const POLICY_KEY: &str = "automatic_retention";
const POLICY_ORIGIN_KEY: &str = "automatic_retention_origin";
const POLICY_MARKER_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AutomaticRetentionPolicy {
    /// `None` explicitly disables age retention; absence of a policy is distinct.
    pub max_age_ns: Option<u64>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum RetentionPolicyOrigin {
    User,
    ManagedCompatibility,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct AutomaticRetentionOrigin {
    version: u32,
    origin: RetentionPolicyOrigin,
}

impl AutomaticRetentionPolicy {
    pub fn validate(self) -> Result<Self> {
        if self
            .max_age_ns
            .is_some_and(|age| age == 0 || age > i64::MAX as u64)
        {
            return Err(StoreError::Invalid(
                "retention age must be positive and fit SQLite time",
            ));
        }
        Ok(self)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AutomaticRetentionStatus {
    pub policy: Option<AutomaticRetentionPolicy>,
    pub cutoff_unix_ns: u64,
}

impl Store {
    pub fn automatic_retention_status(&self) -> Result<AutomaticRetentionStatus> {
        let transaction = self.connection.unchecked_transaction()?;
        let policy = read_policy(&transaction)?;
        let cutoff_unix_ns = retention::read_state(&transaction)?.cutoff_unix_ns as u64;
        Ok(AutomaticRetentionStatus {
            policy,
            cutoff_unix_ns,
        })
    }

    pub fn set_automatic_retention(&mut self, policy: AutomaticRetentionPolicy) -> Result<()> {
        self.write_automatic_retention(policy, RetentionPolicyOrigin::User)
    }

    fn write_automatic_retention(
        &mut self,
        policy: AutomaticRetentionPolicy,
        origin: RetentionPolicyOrigin,
    ) -> Result<()> {
        let policy = policy.validate()?;
        #[cfg(target_os = "linux")]
        if self.writer_lease.is_none() {
            return Err(StoreError::Invalid(
                "retention policy requires a persistent writer lease",
            ));
        }
        self.verify_write_admission()?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let marker = AutomaticRetentionOrigin {
            version: POLICY_MARKER_VERSION,
            origin,
        };
        transaction.execute(
            "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [POLICY_KEY, &serde_json::to_string(&policy)?],
        )?;
        transaction.execute(
            "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [POLICY_ORIGIN_KEY, &serde_json::to_string(&marker)?],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Disable age policies from earlier collectors without moving their cutoff.
    /// Explicitly chosen policies, including explicit disable, are preserved.
    pub fn initialize_managed_retention(&mut self) -> Result<()> {
        let legacy_age = {
            let transaction = self.connection.unchecked_transaction()?;
            let has_age =
                read_stored_policy(&transaction)?.is_some_and(|policy| policy.max_age_ns.is_some());
            let marked = read_policy_origin(&transaction)?.is_some();
            transaction.commit()?;
            has_age && !marked
        };
        if legacy_age {
            self.write_automatic_retention(
                AutomaticRetentionPolicy { max_age_ns: None },
                RetentionPolicyOrigin::ManagedCompatibility,
            )?;
        }
        Ok(())
    }

    /// Clock rollback and a longer policy never lower an established cutoff.
    /// The caller schedules this on its single writer, outside content fences.
    pub fn apply_automatic_retention(
        &mut self,
        now_unix_ns: u64,
    ) -> Result<Option<RetentionOutcome>> {
        if now_unix_ns > i64::MAX as u64 {
            return Err(StoreError::Invalid("retention clock exceeds SQLite time"));
        }
        self.verify_write_admission()?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(age) = read_policy(&transaction)?.and_then(|policy| policy.max_age_ns) else {
            return Ok(None);
        };
        let cutoff = now_unix_ns.saturating_sub(age);
        if cutoff <= retention::read_state(&transaction)?.cutoff_unix_ns as u64 {
            return Ok(None);
        }
        #[cfg(target_os = "linux")]
        if self.writer_lease.is_none() {
            return Err(StoreError::Invalid(
                "automatic retention requires a persistent writer lease",
            ));
        }
        let outcome = retention::prune_in(&transaction, cutoff)?;
        transaction.commit()?;
        Ok(Some(outcome))
    }

    pub fn apply_current_automatic_retention(&mut self) -> Result<Option<RetentionOutcome>> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| StoreError::Invalid("retention clock precedes the Unix epoch"))?;
        let nanos = u64::try_from(now.as_nanos())
            .map_err(|_| StoreError::Invalid("retention clock is outside the supported range"))?;
        self.apply_automatic_retention(nanos)
    }
}

fn read_stored_policy(connection: &Connection) -> Result<Option<AutomaticRetentionPolicy>> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [POLICY_KEY],
            |row| row.get(0),
        )
        .optional()?;
    raw.map(|raw| serde_json::from_str::<AutomaticRetentionPolicy>(&raw))
        .transpose()?
        .map(AutomaticRetentionPolicy::validate)
        .transpose()
}

fn read_policy_origin(connection: &Connection) -> Result<Option<AutomaticRetentionOrigin>> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [POLICY_ORIGIN_KEY],
            |row| row.get(0),
        )
        .optional()?;
    Ok(raw
        .and_then(|raw| serde_json::from_str::<AutomaticRetentionOrigin>(&raw).ok())
        .filter(|marker| marker.version == POLICY_MARKER_VERSION))
}

fn read_policy(connection: &Connection) -> Result<Option<AutomaticRetentionPolicy>> {
    if read_policy_origin(connection)?.is_none() {
        return Ok(None);
    }
    read_stored_policy(connection)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use agenturm_kernel::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationQuery,
        ObservationStore,
    };
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static UNIQUE: AtomicU64 = AtomicU64::new(0);
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "agenturm-age-policy-{}-{}",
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

    #[test]
    fn managed_retention_is_unlimited_across_restarts() {
        let root = Scratch::new();
        let path = root.0.join("new.sqlite");
        let mut store = Store::open(&path).unwrap();
        store.initialize_managed_retention().unwrap();
        assert!(store.automatic_retention_status().unwrap().policy.is_none());
        write_unmarked_policy(
            &store,
            AutomaticRetentionPolicy {
                max_age_ns: Some(14 * 86_400 * 1_000_000_000),
            },
        );
        drop(store);
        let mut reopened = Store::open(&path).unwrap();
        reopened.initialize_managed_retention().unwrap();
        assert_eq!(
            reopened
                .automatic_retention_status()
                .unwrap()
                .policy
                .unwrap()
                .max_age_ns,
            None
        );
        drop(reopened);
        let preexisting = root.0.join("preexisting.sqlite");
        std::fs::File::create(&preexisting).unwrap();
        let mut store = Store::open(&preexisting).unwrap();
        store.initialize_managed_retention().unwrap();
        assert!(store.automatic_retention_status().unwrap().policy.is_none());
        drop(store);
        let readonly = Store::open_read_only(&preexisting).unwrap();
        assert!(
            readonly
                .automatic_retention_status()
                .unwrap()
                .policy
                .is_none()
        );
    }

    #[test]
    fn age_policy_retains_checkpoint_replay_and_never_rewinds_the_cutoff() {
        let root = Scratch::new();
        let path = root.0.join("history.sqlite");
        let mut store = Store::open(&path).unwrap();
        let row = |event: &str, timestamp| Observation {
            harness_id: ExtensionId::parse("harness.test").unwrap(),
            event_id: event.into(),
            revision: 0,
            identity: ObservationIdentity::session("one"),
            observed_at_unix_ns: timestamp,
            kind: ObservationKind::SessionStarted,
        };
        let rows = [row("old", 10), row("recent", 30)];
        store
            .commit("harness.test", None, "cursor-one", &rows)
            .unwrap();
        let before = store
            .query_observations(&ObservationQuery::latest(10))
            .unwrap()
            .snapshot_id;
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(10),
            })
            .unwrap();
        let outcome = store.apply_automatic_retention(30).unwrap().unwrap();
        assert_eq!(outcome.removed_observations, 1);
        assert_eq!(outcome.cutoff_unix_ns, 20);
        assert_eq!(
            store
                .query_observations(&ObservationQuery::latest(10))
                .unwrap()
                .observations[0]
                .event_id,
            "recent"
        );
        assert_eq!(
            store.source_cursor("harness.test").unwrap().as_deref(),
            Some("cursor-one")
        );
        assert!(
            store
                .commit("harness.test", None, "cursor-one", &rows)
                .is_ok()
        );
        let mut expired = ObservationQuery::latest(10);
        expired.snapshot_id = Some(before);
        assert!(store.query_observations(&expired).is_err());
        assert!(store.apply_automatic_retention(29).unwrap().is_none());
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(100),
            })
            .unwrap();
        assert!(store.apply_automatic_retention(31).unwrap().is_none());
        store
            .set_automatic_retention(AutomaticRetentionPolicy { max_age_ns: None })
            .unwrap();
        assert!(store.apply_automatic_retention(1_000).unwrap().is_none());
        assert_eq!(
            store.automatic_retention_status().unwrap().cutoff_unix_ns,
            20
        );
        let backup = root.0.join("backup.sqlite");
        store.backup_to(&backup).unwrap();
        let saved = Store::open_read_only(&backup).unwrap();
        assert_eq!(
            saved.automatic_retention_status().unwrap(),
            store.automatic_retention_status().unwrap()
        );
    }

    #[test]
    fn invalid_policy_cannot_replace_current_policy_or_delete_history() {
        let root = Scratch::new();
        let mut store = Store::open(root.0.join("history.sqlite")).unwrap();
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(10),
            })
            .unwrap();
        let original = store.automatic_retention_status().unwrap();
        for max_age_ns in [Some(0), Some(u64::MAX)] {
            assert!(
                store
                    .set_automatic_retention(AutomaticRetentionPolicy { max_age_ns })
                    .is_err()
            );
            assert_eq!(store.automatic_retention_status().unwrap(), original);
        }
        assert!(store.apply_automatic_retention(u64::MAX).is_err());
        assert_eq!(store.automatic_retention_status().unwrap(), original);
    }

    const DAY_NS: u64 = 86_400 * 1_000_000_000;

    fn row(event: &str, timestamp: u64) -> Observation {
        Observation {
            harness_id: ExtensionId::parse("harness.test").unwrap(),
            event_id: event.into(),
            revision: 0,
            identity: ObservationIdentity::session("one"),
            observed_at_unix_ns: timestamp,
            kind: ObservationKind::SessionStarted,
        }
    }

    fn stored_policy(store: &Store) -> Option<AutomaticRetentionPolicy> {
        store
            .connection
            .query_row(
                "SELECT value FROM agenturm_store_meta WHERE key = ?1",
                [POLICY_KEY],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .unwrap()
            .map(|raw| serde_json::from_str(&raw).unwrap())
    }

    fn write_unmarked_policy(store: &Store, policy: AutomaticRetentionPolicy) {
        store
            .connection
            .execute(
                "DELETE FROM agenturm_store_meta WHERE key = 'automatic_retention_origin'",
                [],
            )
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [POLICY_KEY, &serde_json::to_string(&policy).unwrap()],
            )
            .unwrap();
    }

    fn assert_user_origin_marker(store: &Store) {
        let raw: String = store
            .connection
            .query_row(
                "SELECT value FROM agenturm_store_meta WHERE key = 'automatic_retention_origin'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let marker: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(marker["version"], 1);
        assert_eq!(marker["origin"], "user");
    }

    #[test]
    fn v2_b01_explicit_30_day_policy_survives_restart() {
        let root = Scratch::new();
        let path = root.0.join("explicit.sqlite");
        let mut store = Store::open(&path).unwrap();
        store.initialize_managed_retention().unwrap();
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(30 * DAY_NS),
            })
            .unwrap();
        drop(store);

        // Both managed startup paths call initialize_managed_retention; keep
        // the explicit policy across each reopened startup.
        for _ in 0..2 {
            let mut reopened = Store::open(&path).unwrap();
            reopened.initialize_managed_retention().unwrap();
            assert_eq!(
                reopened
                    .automatic_retention_status()
                    .unwrap()
                    .policy
                    .unwrap()
                    .max_age_ns,
                Some(30 * DAY_NS)
            );
            drop(reopened);
        }

        let mut active = Store::open(&path).unwrap();
        assert_user_origin_marker(&active);
        active.initialize_managed_retention().unwrap();
        active
            .commit(
                "harness.test",
                None,
                "cursor-one",
                &[row("old", 1), row("recent", 31 * DAY_NS)],
            )
            .unwrap();
        let outcome = active
            .apply_automatic_retention(31 * DAY_NS + 1)
            .unwrap()
            .unwrap();
        assert_eq!(outcome.removed_observations, 1);
        assert_eq!(outcome.cutoff_unix_ns, DAY_NS + 1);
    }

    #[test]
    fn v2_b01_disabled_policy_survives_restart() {
        let root = Scratch::new();
        let path = root.0.join("disabled.sqlite");
        let mut store = Store::open(&path).unwrap();
        store
            .commit("harness.test", None, "cursor-one", &[row("fixture", 1)])
            .unwrap();
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(DAY_NS),
            })
            .unwrap();
        store
            .set_automatic_retention(AutomaticRetentionPolicy { max_age_ns: None })
            .unwrap();
        assert_user_origin_marker(&store);
        drop(store);

        for _ in 0..2 {
            let mut reopened = Store::open(&path).unwrap();
            reopened.initialize_managed_retention().unwrap();
            let status = reopened.automatic_retention_status().unwrap();
            assert_eq!(
                status.policy,
                Some(AutomaticRetentionPolicy { max_age_ns: None })
            );
            assert!(
                reopened
                    .apply_automatic_retention(100 * DAY_NS)
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                reopened
                    .query_observations(&ObservationQuery::latest(10))
                    .unwrap()
                    .observations
                    .len(),
                1
            );
            drop(reopened);
        }
    }

    #[test]
    fn v2_b01_legacy_unmarked_policy_is_not_silently_activated() {
        let root = Scratch::new();
        let path = root.0.join("legacy.sqlite");
        let mut store = Store::open(&path).unwrap();
        store
            .commit(
                "harness.test",
                None,
                "cursor-one",
                &[row("old", 1), row("recent", 10 * DAY_NS)],
            )
            .unwrap();
        write_unmarked_policy(
            &store,
            AutomaticRetentionPolicy {
                max_age_ns: Some(DAY_NS),
            },
        );
        assert!(store.automatic_retention_status().unwrap().policy.is_none());
        assert!(
            store
                .apply_automatic_retention(10 * DAY_NS)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store
                .query_observations(&ObservationQuery::latest(10))
                .unwrap()
                .observations
                .len(),
            2
        );

        store.initialize_managed_retention().unwrap();
        let status = store.automatic_retention_status().unwrap();
        assert_eq!(
            status.policy,
            Some(AutomaticRetentionPolicy { max_age_ns: None })
        );
        assert_eq!(status.cutoff_unix_ns, 0);
        assert!(
            store
                .apply_automatic_retention(10 * DAY_NS)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            stored_policy(&store),
            Some(AutomaticRetentionPolicy { max_age_ns: None })
        );
        drop(store);

        let mut reopened = Store::open(&path).unwrap();
        reopened.initialize_managed_retention().unwrap();
        assert_eq!(
            reopened.automatic_retention_status().unwrap().policy,
            Some(AutomaticRetentionPolicy { max_age_ns: None })
        );
        assert!(
            reopened
                .apply_automatic_retention(10 * DAY_NS)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            reopened
                .query_observations(&ObservationQuery::latest(10))
                .unwrap()
                .observations
                .len(),
            2
        );
    }

    #[test]
    fn v2_b01_existing_cutoff_never_moves_backwards() {
        let root = Scratch::new();
        let path = root.0.join("cutoff.sqlite");
        let mut store = Store::open(&path).unwrap();
        store
            .commit(
                "harness.test",
                None,
                "cursor-one",
                &[row("old", 1), row("recent", 100)],
            )
            .unwrap();
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(10),
            })
            .unwrap();
        let first = store.apply_automatic_retention(30).unwrap().unwrap();
        assert_eq!(first.cutoff_unix_ns, 20);
        assert_eq!(first.removed_observations, 1);
        drop(store);

        // An old history can carry an applied cutoff beside an unmarked age.
        // Managed startup disables the age without moving the cutoff.
        let mut legacy = Store::open(&path).unwrap();
        write_unmarked_policy(
            &legacy,
            AutomaticRetentionPolicy {
                max_age_ns: Some(10),
            },
        );
        assert!(legacy.apply_automatic_retention(40).unwrap().is_none());
        legacy.initialize_managed_retention().unwrap();
        assert_eq!(
            legacy.automatic_retention_status().unwrap().cutoff_unix_ns,
            20
        );
        assert!(legacy.apply_automatic_retention(50).unwrap().is_none());
        drop(legacy);

        let mut reopened = Store::open(&path).unwrap();
        reopened.initialize_managed_retention().unwrap();
        assert_eq!(
            reopened
                .automatic_retention_status()
                .unwrap()
                .cutoff_unix_ns,
            20
        );
        reopened
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(100),
            })
            .unwrap();
        assert!(reopened.apply_automatic_retention(31).unwrap().is_none());
        assert_eq!(
            reopened
                .automatic_retention_status()
                .unwrap()
                .cutoff_unix_ns,
            20
        );
        let forward = reopened.apply_automatic_retention(1_000).unwrap().unwrap();
        assert_eq!(forward.cutoff_unix_ns, 900);
        reopened
            .set_automatic_retention(AutomaticRetentionPolicy { max_age_ns: None })
            .unwrap();
        assert!(reopened.apply_automatic_retention(1_001).unwrap().is_none());
        assert_eq!(
            reopened
                .automatic_retention_status()
                .unwrap()
                .cutoff_unix_ns,
            900
        );
    }
}
