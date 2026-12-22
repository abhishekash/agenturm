//! Candidate-only bridge from the public V5 `MetadataGrant` API to the
//! internal history compactor authority. The bridge always revalidates the
//! exact enabled persisted grant row and fails closed on any mismatch.

use super::history_compactor::{
    self, ArchiveGrantTarget, HistoryCompactionError, HistoryCompactionGrant,
    HistoryCompactionOutcome,
};
use super::*;
use crate::content_grant::{MetadataGrant, MetadataGrantKind, MetadataGrantScope};
use crate::v2_receipts::AdmissionOutcome;
use crate::{
    ObservationBatch, ObservationIdentity, ObservationKind, StoredObservation, StoredScope,
};
use agenturm_kernel::ExtensionId;
use rusqlite::params;
use sha2::{Digest, Sha256};

const SOURCE: &str = "fixture.metadata";
const OTHER_SOURCE: &str = "fixture.other-metadata";
const SESSION: &str = "d08-grant-session";
const OTHER_SESSION: &str = "d08-grant-other-session";
const READ_INCARNATION: &str = "fedcba9876543210fedcba9876543210";

impl HistoryCompactionGrant {
    pub(crate) fn from_metadata(
        connection: &Connection,
        grant: &MetadataGrant,
        session_id: Option<String>,
    ) -> std::result::Result<Self, HistoryCompactionError> {
        let authority = grant
            .verify_persisted(connection)
            .map_err(HistoryCompactionError::Sqlite)?
            .ok_or(HistoryCompactionError::GrantChanged)?;
        let bound = authority.grant();
        let scope = bound.scope();
        Ok(Self {
            source_id: scope.source_id().as_str().to_owned(),
            session_id,
            target: ArchiveGrantTarget::from_metadata(scope.kind()),
            source_fingerprint: scope.source_fingerprint(),
            epoch: bound.epoch(),
            nonce: authority.nonce(),
        })
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod candidate_tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Scratch {
        root: PathBuf,
    }

    impl Scratch {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "agenturm-d08-grant-authority-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).expect("create isolated synthetic temp directory");
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
                .expect("restrict synthetic temp directory");
            Self { root }
        }

        fn open_store(&self, name: &str) -> CompactStore {
            let path = self.root.join(format!("{name}.sqlite"));
            let store = CompactStore::create_fresh_v5(&path).expect("create fresh V5 store");
            store
                .connection
                .execute(
                    "INSERT INTO agenturm_store_meta(key,value)
                     VALUES ('read_incarnation', ?1)",
                    params![READ_INCARNATION],
                )
                .expect("seed synthetic read incarnation");
            store
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn metadata_scope(
        source_id: &str,
        kind: MetadataGrantKind,
        fingerprint_domain: &[u8],
    ) -> MetadataGrantScope {
        MetadataGrantScope::new(
            ExtensionId::parse(source_id).expect("valid fixture source ID"),
            kind,
            Sha256::digest(fingerprint_domain).into(),
        )
    }

    fn usage_observation(
        event_id: &str,
        revision: u32,
        session_id: &str,
        observed_at_unix_ns: u64,
    ) -> StoredObservation {
        StoredObservation {
            event_id: event_id.to_owned(),
            revision,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some(session_id.to_owned()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns,
            kind: ObservationKind::Usage {
                input_tokens: Some(11),
                output_tokens: Some(3),
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: Some(14),
            },
        }
    }

    fn usage_batch(
        expected_cursor: Option<&str>,
        next_cursor: &str,
        observation: StoredObservation,
    ) -> ObservationBatch {
        ObservationBatch::new_deterministic(
            SOURCE,
            expected_cursor.map(str::to_owned),
            next_cursor,
            vec![observation],
        )
        .expect("valid deterministic observation batch")
    }

    fn compact(
        store: &mut CompactStore,
        grant: &HistoryCompactionGrant,
        cutoff_unix_ns: u64,
    ) -> std::result::Result<HistoryCompactionOutcome, HistoryCompactionError> {
        history_compactor::compact_one_batch(
            &mut store.connection,
            grant,
            cutoff_unix_ns,
            None,
            &[],
        )
    }

    fn scalar(store: &CompactStore, sql: &str) -> i64 {
        store
            .connection
            .query_row(sql, [], |row| row.get(0))
            .expect("scalar fixture query")
    }

    fn hot_observations(store: &CompactStore) -> i64 {
        scalar(store, "SELECT COUNT(*) FROM agenturm_observations")
    }

    fn hot_locators(store: &CompactStore) -> i64 {
        scalar(
            store,
            "SELECT COUNT(*) FROM agenturm_v4_observation_locators WHERE state = 'hot'",
        )
    }

    fn archive_locators(store: &CompactStore) -> i64 {
        scalar(
            store,
            "SELECT COUNT(*) FROM agenturm_v4_observation_locators WHERE state = 'archive'",
        )
    }

    fn archived_blocks(store: &CompactStore) -> i64 {
        scalar(store, "SELECT COUNT(*) FROM agenturm_evidence_blocks")
    }

    #[test]
    fn v2_d08g_metadata_compaction_authority() {
        let scratch = Scratch::new("authority");
        let mut store = scratch.open_store("authority");
        let scope = metadata_scope(
            SOURCE,
            MetadataGrantKind::Usage,
            b"d08:metadata-authority:fingerprint",
        );
        let public_grant = store
            .grant_evidence_metadata(&scope)
            .expect("persist public V5 metadata grant");
        let batch = usage_batch(
            None,
            "metadata-cursor-1",
            usage_observation("metadata-usage-0001", 0, SESSION, 1),
        );
        assert!(matches!(
            store.admit_batch(&batch).expect("admit usage observation"),
            AdmissionOutcome::Committed { inserted: 1, .. }
        ));

        let authority = HistoryCompactionGrant::from_metadata(
            &store.connection,
            &public_grant,
            Some(SESSION.into()),
        )
        .expect("bridge persisted public grant");
        assert_eq!(authority.source_id, SOURCE);
        assert_eq!(authority.session_id.as_deref(), Some(SESSION));
        assert_eq!(authority.target, ArchiveGrantTarget::Usage);
        assert_eq!(authority.source_fingerprint, scope.source_fingerprint());
        assert_eq!(authority.epoch, public_grant.epoch());

        let outcome = compact(&mut store, &authority, 1).expect("compact with bridged authority");
        assert_eq!(outcome.selected_records, 1);
        assert_eq!(outcome.archived_records, 1);
        assert_eq!(outcome.oversized_records, 0);
        assert!(outcome.committed);
        assert_eq!(hot_observations(&store), 0);
        assert_eq!(hot_locators(&store), 0);
        assert_eq!(archive_locators(&store), 1);
        assert_eq!(archived_blocks(&store), 1);

        assert!(
            store
                .revoke_evidence_metadata(&scope)
                .expect("revoke public metadata grant")
        );
        assert!(matches!(
            HistoryCompactionGrant::from_metadata(
                &store.connection,
                &public_grant,
                Some(SESSION.into())
            ),
            Err(HistoryCompactionError::GrantChanged)
        ));
        assert!(matches!(
            compact(&mut store, &authority, 1),
            Err(HistoryCompactionError::GrantChanged)
        ));
        assert_eq!(archive_locators(&store), 1);
        store
            .check_integrity()
            .expect("persisted grant authority archive remains valid");
    }

    #[test]
    fn v2_d08_grant_authority_denies_wrong_source_scope_and_owner() {
        let scratch = Scratch::new("mismatch");
        let mut store = scratch.open_store("mismatch");
        let scope = metadata_scope(SOURCE, MetadataGrantKind::Usage, b"mismatch:usage");
        let public_grant = store
            .grant_evidence_metadata(&scope)
            .expect("persist Usage grant");
        let trace_scope = metadata_scope(SOURCE, MetadataGrantKind::TraceSpan, b"mismatch:trace");
        let trace_grant = store
            .grant_evidence_metadata(&trace_scope)
            .expect("persist TraceSpan grant");

        let session_batch = usage_batch(
            None,
            "mismatch-cursor-1",
            usage_observation("mismatch-session-0001", 0, SESSION, 1),
        );
        assert!(matches!(
            store
                .admit_batch(&session_batch)
                .expect("admit session observation"),
            AdmissionOutcome::Committed { inserted: 1, .. }
        ));
        let other_batch = usage_batch(
            Some("mismatch-cursor-1"),
            "mismatch-cursor-2",
            usage_observation("mismatch-other-0001", 0, OTHER_SESSION, 1),
        );
        assert!(matches!(
            store
                .admit_batch(&other_batch)
                .expect("admit other-session observation"),
            AdmissionOutcome::Committed { inserted: 1, .. }
        ));

        // Forged source identity is denied before compaction.
        let forged_source_grant = MetadataGrant::from_parts(
            metadata_scope(OTHER_SOURCE, MetadataGrantKind::Usage, b"mismatch:usage"),
            public_grant.epoch(),
            [0x41; 16],
        );
        assert!(matches!(
            HistoryCompactionGrant::from_metadata(
                &store.connection,
                &forged_source_grant,
                Some(SESSION.into())
            ),
            Err(HistoryCompactionError::GrantChanged)
        ));

        // Even a real grant persisted for another source cannot compact this source.
        let other_scope = metadata_scope(OTHER_SOURCE, MetadataGrantKind::Usage, b"mismatch:usage");
        let other_grant = store
            .grant_evidence_metadata(&other_scope)
            .expect("persist other-source grant");
        let other_authority = HistoryCompactionGrant::from_metadata(
            &store.connection,
            &other_grant,
            Some(SESSION.into()),
        )
        .expect("bridge other-source grant");
        assert!(matches!(
            compact(&mut store, &other_authority, 1),
            Err(HistoryCompactionError::GrantChanged)
        ));
        assert_eq!(hot_observations(&store), 2);

        // Forged kind or fingerprint bindings are denied.
        let forged_kind_grant = MetadataGrant::from_parts(
            metadata_scope(SOURCE, MetadataGrantKind::TraceSpan, b"mismatch:usage"),
            public_grant.epoch(),
            [0x42; 16],
        );
        assert!(matches!(
            HistoryCompactionGrant::from_metadata(
                &store.connection,
                &forged_kind_grant,
                Some(SESSION.into())
            ),
            Err(HistoryCompactionError::GrantChanged)
        ));
        let forged_fingerprint_grant = MetadataGrant::from_parts(
            metadata_scope(SOURCE, MetadataGrantKind::Usage, b"mismatch:changed"),
            public_grant.epoch(),
            [0x43; 16],
        );
        assert!(matches!(
            HistoryCompactionGrant::from_metadata(
                &store.connection,
                &forged_fingerprint_grant,
                Some(SESSION.into())
            ),
            Err(HistoryCompactionError::GrantChanged)
        ));

        // A real grant for another metadata kind cannot select this Usage row.
        let trace_authority = HistoryCompactionGrant::from_metadata(
            &store.connection,
            &trace_grant,
            Some(SESSION.into()),
        )
        .expect("bridge real TraceSpan grant");
        let trace_outcome =
            compact(&mut store, &trace_authority, 1).expect("compact with TraceSpan scope");
        assert_eq!(trace_outcome.selected_records, 0);
        assert_eq!(trace_outcome.archived_records, 0);
        assert!(!trace_outcome.committed);
        assert_eq!(hot_observations(&store), 2);

        // Source-scoped authority does not select session-owned observations.
        let source_authority =
            HistoryCompactionGrant::from_metadata(&store.connection, &public_grant, None)
                .expect("bridge source-scoped authority");
        let source_outcome =
            compact(&mut store, &source_authority, 1).expect("compact with source scope");
        assert_eq!(source_outcome.selected_records, 0);
        assert_eq!(source_outcome.archived_records, 0);
        assert!(!source_outcome.committed);

        // An authority bound to the other session archives only its own owner.
        let other_session_authority = HistoryCompactionGrant::from_metadata(
            &store.connection,
            &public_grant,
            Some(OTHER_SESSION.into()),
        )
        .expect("bridge other-session authority");
        let other_session_outcome = compact(&mut store, &other_session_authority, 1)
            .expect("compact other-session observation");
        assert_eq!(other_session_outcome.selected_records, 1);
        assert_eq!(other_session_outcome.archived_records, 1);
        assert!(other_session_outcome.committed);
        assert_eq!(hot_observations(&store), 1);
        assert_eq!(archive_locators(&store), 1);
        let remaining_event: String = store
            .connection
            .query_row("SELECT event_id FROM agenturm_observations", [], |row| {
                row.get(0)
            })
            .expect("read remaining hot observation");
        assert_eq!(remaining_event, "mismatch-session-0001");

        // The exact session binding archives only the remaining own observation.
        let session_authority = HistoryCompactionGrant::from_metadata(
            &store.connection,
            &public_grant,
            Some(SESSION.into()),
        )
        .expect("bridge session authority");
        let session_outcome =
            compact(&mut store, &session_authority, 1).expect("compact session observation");
        assert_eq!(session_outcome.selected_records, 1);
        assert_eq!(session_outcome.archived_records, 1);
        assert!(session_outcome.committed);
        assert_eq!(hot_observations(&store), 0);
        assert_eq!(hot_locators(&store), 0);
        assert_eq!(archive_locators(&store), 2);
        assert_eq!(archived_blocks(&store), 2);
        store
            .check_integrity()
            .expect("owner-scoped archives remain valid");
    }

    #[test]
    fn v2_d08_grant_authority_denies_revoked_and_expired_grants() {
        let scratch = Scratch::new("expiry");
        let mut store = scratch.open_store("expiry");
        let scope = metadata_scope(SOURCE, MetadataGrantKind::Usage, b"expiry:usage");
        let original = store
            .grant_evidence_metadata(&scope)
            .expect("persist original Usage grant");
        let trace_scope = metadata_scope(SOURCE, MetadataGrantKind::TraceSpan, b"expiry:trace");
        let trace_grant = store
            .grant_evidence_metadata(&trace_scope)
            .expect("persist unrelated TraceSpan grant");
        let batch = usage_batch(
            None,
            "expiry-cursor-1",
            usage_observation("expiry-usage-0001", 0, SESSION, 1),
        );
        assert!(matches!(
            store.admit_batch(&batch).expect("admit observation"),
            AdmissionOutcome::Committed { inserted: 1, .. }
        ));
        let old_authority = HistoryCompactionGrant::from_metadata(
            &store.connection,
            &original,
            Some(SESSION.into()),
        )
        .expect("bridge original grant");

        // Revocation denies both fresh bridging and previously issued authority.
        assert!(
            store
                .revoke_evidence_metadata(&scope)
                .expect("revoke Usage grant")
        );
        assert!(matches!(
            HistoryCompactionGrant::from_metadata(
                &store.connection,
                &original,
                Some(SESSION.into())
            ),
            Err(HistoryCompactionError::GrantChanged)
        ));
        assert!(matches!(
            compact(&mut store, &old_authority, 1),
            Err(HistoryCompactionError::GrantChanged)
        ));
        assert_eq!(hot_observations(&store), 1);

        // Revocation is scoped: an unrelated metadata grant remains bridgeable.
        assert!(
            HistoryCompactionGrant::from_metadata(
                &store.connection,
                &trace_grant,
                Some(SESSION.into())
            )
            .is_ok()
        );

        // Re-approval replaces the epoch and invalidates the prior binding.
        let renewed = store
            .grant_evidence_metadata(&scope)
            .expect("renew Usage grant");
        assert!(renewed.epoch() > original.epoch());
        assert_ne!(
            renewed.binding_fingerprint(),
            original.binding_fingerprint()
        );
        assert!(matches!(
            HistoryCompactionGrant::from_metadata(
                &store.connection,
                &original,
                Some(SESSION.into())
            ),
            Err(HistoryCompactionError::GrantChanged)
        ));
        assert!(matches!(
            compact(&mut store, &old_authority, 1),
            Err(HistoryCompactionError::GrantChanged)
        ));
        let renewed_authority = HistoryCompactionGrant::from_metadata(
            &store.connection,
            &renewed,
            Some(SESSION.into()),
        )
        .expect("bridge renewed grant");
        let renewed_outcome =
            compact(&mut store, &renewed_authority, 1).expect("compact with renewed grant");
        assert_eq!(renewed_outcome.archived_records, 1);
        assert!(renewed_outcome.committed);
        assert_eq!(hot_observations(&store), 0);

        // A changed source fingerprint rotates the epoch and expires the old grant.
        let rotated_scope =
            metadata_scope(SOURCE, MetadataGrantKind::Usage, b"expiry:usage:rotated");
        let rotated = store
            .grant_evidence_metadata(&rotated_scope)
            .expect("persist rotated fingerprint grant");
        assert!(rotated.epoch() > renewed.epoch());
        assert!(matches!(
            HistoryCompactionGrant::from_metadata(
                &store.connection,
                &renewed,
                Some(SESSION.into())
            ),
            Err(HistoryCompactionError::GrantChanged)
        ));
        assert!(matches!(
            compact(&mut store, &renewed_authority, 1),
            Err(HistoryCompactionError::GrantChanged)
        ));

        let second_batch = usage_batch(
            Some("expiry-cursor-1"),
            "expiry-cursor-2",
            usage_observation("expiry-usage-0002", 0, SESSION, 2),
        );
        assert!(matches!(
            store
                .admit_batch(&second_batch)
                .expect("admit second observation"),
            AdmissionOutcome::Committed { inserted: 1, .. }
        ));
        let rotated_authority = HistoryCompactionGrant::from_metadata(
            &store.connection,
            &rotated,
            Some(SESSION.into()),
        )
        .expect("bridge rotated grant");
        let rotated_outcome =
            compact(&mut store, &rotated_authority, 2).expect("compact with rotated grant");
        assert_eq!(rotated_outcome.archived_records, 1);
        assert!(rotated_outcome.committed);
        assert_eq!(hot_observations(&store), 0);
        assert_eq!(archived_blocks(&store), 2);
        store
            .check_integrity()
            .expect("renewed and rotated archives remain valid");
    }

    #[test]
    fn v2_d08_grant_authority_preserves_replay_and_correction_semantics() {
        let scratch = Scratch::new("replay");
        let mut store = scratch.open_store("replay");
        let scope = metadata_scope(SOURCE, MetadataGrantKind::Usage, b"replay:usage");
        let grant = store
            .grant_evidence_metadata(&scope)
            .expect("persist Usage grant");
        let authority =
            HistoryCompactionGrant::from_metadata(&store.connection, &grant, Some(SESSION.into()))
                .expect("bridge persisted grant");
        let original_batch = usage_batch(
            None,
            "replay-cursor-1",
            usage_observation("replay-event-0001", 0, SESSION, 1),
        );
        assert!(matches!(
            store
                .admit_batch(&original_batch)
                .expect("admit original revision"),
            AdmissionOutcome::Committed { inserted: 1, .. }
        ));
        let first = compact(&mut store, &authority, 1).expect("archive original revision");
        assert_eq!(first.selected_records, 1);
        assert_eq!(first.archived_records, 1);
        assert!(first.committed);
        assert_eq!(hot_observations(&store), 0);
        assert_eq!(archive_locators(&store), 1);
        assert_eq!(archived_blocks(&store), 1);

        // Replaying the original receipt is zero-write after archive.
        let changes_before_replay = store.connection.total_changes();
        let replay = store
            .admit_batch(&original_batch)
            .expect("replay archived original receipt");
        assert!(matches!(replay, AdmissionOutcome::Replay { .. }));
        assert_eq!(store.connection.total_changes(), changes_before_replay);
        assert_eq!(hot_observations(&store), 0);
        assert_eq!(archive_locators(&store), 1);
        assert_eq!(archived_blocks(&store), 1);

        // Re-running compaction with no hot candidates is a committed no-op.
        let duplicate = compact(&mut store, &authority, 1).expect("repeat compaction");
        assert_eq!(duplicate.selected_records, 0);
        assert_eq!(duplicate.archived_records, 0);
        assert!(!duplicate.committed);
        assert_eq!(archive_locators(&store), 1);
        assert_eq!(archived_blocks(&store), 1);

        // A later correction is admitted hot and archives under the same grant.
        let correction_batch = usage_batch(
            Some("replay-cursor-1"),
            "replay-cursor-2",
            usage_observation("replay-event-0001", 1, SESSION, 2),
        );
        assert!(matches!(
            store
                .admit_batch(&correction_batch)
                .expect("admit correction revision"),
            AdmissionOutcome::Committed { inserted: 1, .. }
        ));
        assert_eq!(hot_observations(&store), 1);
        assert_eq!(hot_locators(&store), 1);
        assert_eq!(archive_locators(&store), 1);
        let corrected = compact(&mut store, &authority, 2).expect("archive correction revision");
        assert_eq!(corrected.selected_records, 1);
        assert_eq!(corrected.archived_records, 1);
        assert!(corrected.committed);
        assert_eq!(hot_observations(&store), 0);
        assert_eq!(hot_locators(&store), 0);
        assert_eq!(archive_locators(&store), 2);
        assert_eq!(archived_blocks(&store), 2);

        // Original and correction receipts both replay without writing after both archives.
        let changes_before_replays = store.connection.total_changes();
        assert!(matches!(
            store
                .admit_batch(&original_batch)
                .expect("replay original after correction archive"),
            AdmissionOutcome::Replay { .. }
        ));
        assert!(matches!(
            store
                .admit_batch(&correction_batch)
                .expect("replay correction after archive"),
            AdmissionOutcome::Replay { .. }
        ));
        assert_eq!(store.connection.total_changes(), changes_before_replays);
        assert_eq!(hot_observations(&store), 0);
        assert_eq!(archive_locators(&store), 2);
        assert_eq!(archived_blocks(&store), 2);
        store
            .check_integrity()
            .expect("replayed and corrected archives remain valid");
    }

    #[test]
    fn v2_d08_grant_authority_refuses_forged_scope_and_epoch_escalation() {
        let scratch = Scratch::new("forged");
        let mut store = scratch.open_store("forged");
        let scope = metadata_scope(SOURCE, MetadataGrantKind::Usage, b"forged:usage");
        let public_grant = store
            .grant_evidence_metadata(&scope)
            .expect("persist Usage grant");
        let batch = usage_batch(
            None,
            "forged-cursor-1",
            usage_observation("forged-usage-0001", 0, SESSION, 1),
        );
        assert!(matches!(
            store.admit_batch(&batch).expect("admit observation"),
            AdmissionOutcome::Committed { inserted: 1, .. }
        ));

        let forged_scopes = [
            (
                "wrong source",
                MetadataGrantScope::new(
                    ExtensionId::parse(OTHER_SOURCE).expect("valid other source"),
                    MetadataGrantKind::Usage,
                    scope.source_fingerprint(),
                ),
            ),
            (
                "wrong kind",
                MetadataGrantScope::new(
                    ExtensionId::parse(SOURCE).expect("valid source"),
                    MetadataGrantKind::TraceSpan,
                    scope.source_fingerprint(),
                ),
            ),
            (
                "wrong fingerprint",
                metadata_scope(SOURCE, MetadataGrantKind::Usage, b"forged:changed"),
            ),
        ];
        for (label, forged_scope) in forged_scopes {
            let forged = MetadataGrant::from_parts(forged_scope, public_grant.epoch(), [0x5a; 16]);
            assert!(
                matches!(
                    HistoryCompactionGrant::from_metadata(
                        &store.connection,
                        &forged,
                        Some(SESSION.into())
                    ),
                    Err(HistoryCompactionError::GrantChanged)
                ),
                "{label} must not bridge to compaction authority"
            );
        }
        for (label, epoch) in [
            ("elevated epoch", public_grant.epoch().saturating_add(10)),
            ("zero epoch", 0),
            ("negative epoch", -1),
        ] {
            let forged = MetadataGrant::from_parts(scope.clone(), epoch, [0x5a; 16]);
            assert!(
                matches!(
                    HistoryCompactionGrant::from_metadata(
                        &store.connection,
                        &forged,
                        Some(SESSION.into())
                    ),
                    Err(HistoryCompactionError::GrantChanged)
                ),
                "{label} must not bridge to compaction authority"
            );
        }

        // Forged attempts never alter the persisted grant; the exact grant still
        // authorizes only its own scope.
        let authority = HistoryCompactionGrant::from_metadata(
            &store.connection,
            &public_grant,
            Some(SESSION.into()),
        )
        .expect("bridge exact persisted grant");
        assert_eq!(authority.source_id, SOURCE);
        assert_eq!(authority.target, ArchiveGrantTarget::Usage);
        assert_eq!(authority.source_fingerprint, scope.source_fingerprint());
        assert_eq!(authority.epoch, public_grant.epoch());
        let outcome = compact(&mut store, &authority, 1).expect("compact exact scope");
        assert_eq!(outcome.archived_records, 1);
        assert!(outcome.committed);
        assert_eq!(hot_observations(&store), 0);
        store
            .check_integrity()
            .expect("forged attempts leave persisted grant state valid");
    }
}
