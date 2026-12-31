//! Synthetic artifact/revision store admission, correction and replay tests.

use agenturm_kernel::artifact_revision::{
    ArtifactRevisionLink, ArtifactRevisionObservation, ArtifactRevisionValue,
    ObservationArtifactRevisionOrigin as ArtifactRevisionOrigin, project_artifact_revisions,
};
use agenturm_kernel::evidence_contracts::EvidenceBasis;
use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationQuery,
    ObservationScope, ObservationStore,
};
use agenturm_store::Store;

const SOURCE: &str = "harness.zeta-artifact-revision";

fn token(byte: char) -> String {
    format!("sha256:{}", byte.to_string().repeat(64))
}

fn identity(operation_id: Option<&str>) -> ObservationIdentity {
    ObservationIdentity {
        scope: ObservationScope::Session,
        session_id: Some("session-shared".into()),
        worker_id: Some("worker-alpha".into()),
        turn_id: Some("turn-shared".into()),
        operation_id: operation_id.map(str::to_owned),
    }
}

fn check() -> Observation {
    Observation {
        harness_id: ExtensionId::parse(SOURCE).unwrap(),
        event_id: "check-pass-a".into(),
        revision: 0,
        identity: identity(Some("op-check-a")),
        observed_at_unix_ns: 200,
        kind: ObservationKind::Check {
            category: "test".into(),
            result: "passed".into(),
        },
    }
}

fn artifact(revision: u32, byte: char) -> Observation {
    Observation {
        harness_id: ExtensionId::parse(SOURCE).unwrap(),
        event_id: "artifact-rev-a".into(),
        revision,
        identity: identity(None),
        observed_at_unix_ns: 100,
        kind: ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
            artifact_kind: "workspace".into(),
            revision: ArtifactRevisionValue::Known(token(byte)),
            origin: ArtifactRevisionOrigin::ProducerDeclared,
            linked_fact: Some(ArtifactRevisionLink {
                event_id: "check-pass-a".into(),
                revision: 0,
                operation_id: Some("op-check-a".into()),
            }),
        }),
    }
}

#[test]
fn artifact_revision_commit_correction_and_replay_are_idempotent() {
    let mut store = Store::open(":memory:").unwrap();
    let first_rows = vec![check(), artifact(0, 'a')];
    let first = store
        .commit(SOURCE, None, "cursor-1", &first_rows)
        .expect("synthetic artifact batch commits");
    assert_eq!(first.inserted, 2);
    assert!(!first.replay);

    let replay = store
        .commit(SOURCE, None, "cursor-1", &first_rows)
        .expect("identical replay is accepted");
    assert_eq!(replay.inserted, 0);
    assert!(replay.replay);

    let page = store
        .query_observations(&ObservationQuery::latest(10))
        .unwrap();
    assert_eq!(page.observations.len(), 2);
    let projection = project_artifact_revisions(&page.observations, Some(page.snapshot_id));
    assert_eq!(projection.artifact_revisions.len(), 1);
    assert_eq!(projection.links.len(), 1);
    assert_eq!(projection.links[0].basis, EvidenceBasis::Recorded);
    let exact = projection.links[0]
        .exact_recorded_artifact()
        .expect("recorded revision is exact after reopen/query");
    assert_eq!(exact.known_revision().unwrap().as_str(), token('a'));
    assert_eq!(projection.links[0].fact.event_id, "check-pass-a");

    let correction = store
        .commit(SOURCE, Some("cursor-1"), "cursor-2", &[artifact(1, 'b')])
        .expect("new event revision is retained as correction");
    assert_eq!(correction.inserted, 1);
    assert!(!correction.replay);
    let correction_replay = store
        .commit(SOURCE, Some("cursor-1"), "cursor-2", &[artifact(1, 'b')])
        .expect("identical correction replay is accepted");
    assert_eq!(correction_replay.inserted, 0);
    assert!(correction_replay.replay);

    let page = store
        .query_observations(&ObservationQuery::latest(10))
        .unwrap();
    assert_eq!(
        page.observations.len(),
        3,
        "both correction revisions stay retained"
    );
    let projection = project_artifact_revisions(&page.observations, Some(page.snapshot_id));
    assert_eq!(projection.artifact_revisions.len(), 1);
    assert_eq!(projection.links.len(), 1);
    assert_eq!(
        projection.links[0]
            .exact_recorded_artifact()
            .unwrap()
            .known_revision()
            .unwrap()
            .as_str(),
        token('b')
    );
    let repeated = project_artifact_revisions(&page.observations, Some(page.snapshot_id));
    assert_eq!(projection, repeated);
    assert_eq!(
        store.source_cursor(SOURCE).unwrap().as_deref(),
        Some("cursor-2")
    );
}

#[test]
fn store_rejects_unbounded_artifact_revision_metadata_without_advancing_cursor() {
    let mut store = Store::open(":memory:").unwrap();
    let mut invalid = artifact(0, 'a');
    let ObservationKind::ArtifactRevision(payload) = &mut invalid.kind else {
        unreachable!()
    };
    payload.artifact_kind = "../private".into();
    let error = store
        .commit(SOURCE, None, "cursor-1", &[invalid])
        .expect_err("invalid artifact revision metadata is rejected");
    assert!(!error.contains("private"));
    assert_eq!(store.source_cursor(SOURCE).unwrap(), None);
}
