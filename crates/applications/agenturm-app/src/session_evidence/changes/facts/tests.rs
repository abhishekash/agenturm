use super::*;
use crate::AgenturmApp;
use agenturm_kernel::{
    ExtensionId, FileChange, FileEdit, Harness, ObservationIdentity, ObservationKind,
    RawObservation,
};
use agenturm_protocol::observation::{ArtifactRevisionObservation, ArtifactRevisionOrigin};
use serde_json::json;

const SOURCE: &str = "harness.zeta-unfamiliar-e801";
const SESSION: &str = "session-e801";
const WORKER: &str = "worker-e801";
const TURN: &str = "turn-e801";

fn identity(worker: Option<&str>, turn: &str, operation: &str) -> ObservationIdentity {
    let mut identity = ObservationIdentity::session(SESSION);
    identity.worker_id = worker.map(str::to_owned);
    identity.turn_id = Some(turn.to_owned());
    identity.operation_id = Some(operation.to_owned());
    identity
}

fn raw(event_id: &str, at: u64, kind: ObservationKind) -> RawObservation {
    RawObservation {
        event_id: event_id.into(),
        revision: 0,
        identity: identity(Some(WORKER), TURN, "op-write"),
        observed_at_unix_ns: at,
        kind,
    }
}

struct SyntheticHarness {
    rows: Vec<RawObservation>,
}

impl Harness for SyntheticHarness {
    fn poll(&mut self) -> Result<Vec<RawObservation>, String> {
        Ok(std::mem::take(&mut self.rows))
    }
}

fn registered_inventory(source: &str) -> (EditFactInventory, Vec<Observation>) {
    let mut app = AgenturmApp::empty_composition();
    let mut rows = vec![
        raw(
            "write-edit",
            20,
            ObservationKind::FileEdit(FileEdit {
                added: 1,
                updated: 0,
                deleted: 0,
                moved: 0,
            }),
        ),
        raw(
            "write-target",
            21,
            ObservationKind::FileChange(FileChange {
                files: 2,
                digest: "a".repeat(64),
            }),
        ),
        RawObservation {
            event_id: "write-tool-started".into(),
            revision: 0,
            identity: identity(Some(WORKER), TURN, "op-write"),
            observed_at_unix_ns: 19,
            kind: ObservationKind::Tool {
                category: "file".into(),
                result: "started".into(),
                operation: None,
            },
        },
        RawObservation {
            event_id: "read-tool".into(),
            revision: 0,
            identity: identity(Some(WORKER), TURN, "op-read"),
            observed_at_unix_ns: 30,
            kind: ObservationKind::Tool {
                category: "file".into(),
                result: "started".into(),
                operation: None,
            },
        },
        RawObservation {
            event_id: "write-tool-result".into(),
            revision: 0,
            identity: ObservationIdentity {
                scope: ObservationScope::Session,
                session_id: Some(SESSION.into()),
                worker_id: Some(WORKER.into()),
                turn_id: None,
                operation_id: Some("op-write".into()),
            },
            observed_at_unix_ns: 22,
            kind: ObservationKind::Tool {
                category: "other".into(),
                result: "succeeded".into(),
                operation: None,
            },
        },
    ];
    rows.sort_by_key(|row| row.observed_at_unix_ns);
    app.register_harness(
        ExtensionId::parse(source).unwrap(),
        SyntheticHarness { rows },
    )
    .expect("synthetic provider registers through the ordinary path");
    let snapshot = app.refresh();
    assert!(snapshot.failures.is_empty());
    let inventory = inventory_observations(
        &snapshot.observations.iter().collect::<Vec<_>>(),
        Some(snapshot.history_snapshot_id),
    );
    (inventory, snapshot.observations)
}

#[test]
fn facts_synthetic_registered_provider_inventories_typed_reports_without_provider_branches() {
    let unfamiliar = registered_inventory(SOURCE);
    let other = registered_inventory("harness.other-synthetic-e801");
    assert_eq!(unfamiliar.0.facts.len(), 2);
    assert_eq!(other.0.facts.len(), 2);
    for (fact, other) in unfamiliar.0.facts.iter().zip(other.0.facts.iter()) {
        assert_eq!(fact.class(), other.class());
        assert_eq!(fact.kind, other.kind);
        assert_eq!(fact.action, other.action);
        assert_eq!(fact.counts, other.counts);
        assert_eq!(fact.files, other.files);
        assert_eq!(fact.digest, other.digest);
        assert_eq!(fact.outcome, other.outcome);
    }
    for (fact, row) in unfamiliar.0.facts.iter().zip(
        unfamiliar
            .1
            .iter()
            .filter(|row| {
                matches!(
                    row.kind,
                    ObservationKind::FileEdit(_) | ObservationKind::FileChange(_)
                )
            })
            .collect::<Vec<_>>(),
    ) {
        assert_eq!(fact.identity.source_id(), Some(SOURCE));
        assert_eq!(fact.identity.session_id(), Some(SESSION));
        assert_eq!(fact.identity.worker_id(), Some(WORKER));
        assert_eq!(fact.identity.turn_id(), Some(TURN));
        assert_eq!(fact.identity.event_id(), Some(row.event_id.as_str()));
        assert_eq!(fact.identity.revision(), Some(row.revision));
        assert_eq!(
            fact.identity.observed_at_unix_ns(),
            Some(row.observed_at_unix_ns)
        );
    }
    assert!(
        unfamiliar
            .0
            .facts
            .iter()
            .all(|fact| fact.class() == FileEvidenceClass::Report)
    );
    assert!(
        unfamiliar
            .0
            .facts
            .iter()
            .all(|fact| fact.class() != FileEvidenceClass::WriteOrCheckout)
    );
    assert!(
        unfamiliar
            .0
            .facts
            .iter()
            .all(|fact| !fact.has_proven_paths())
    );
}

#[test]
fn facts_read_only_file_tool_is_never_a_write_or_edit() {
    let (inventory, _) = registered_inventory(SOURCE);
    assert_eq!(inventory.edit_reports().count(), 2);
    // The unpaired read-like file tool is retained only as unclassified
    // activity; its operation had no typed FileEdit/FileChange report.
    let read = inventory
        .unclassified_file_operations
        .iter()
        .find(|fact| fact.identity.event_id() == Some("read-tool"))
        .expect("unpaired file tool is retained");
    assert_eq!(read.class(), FileEvidenceClass::Unclassified);
    assert_eq!(read.kind, FileEvidenceKind::GenericFileOperation);
    assert_eq!(read.action, RecordedFileAction::Unknown);
    assert!(!read.is_edit_report());
    assert!(
        inventory
            .facts
            .iter()
            .all(|fact| fact.identity.event_id() != Some("read-tool"))
    );
    // The synthesized write's generic file tool row does not duplicate its
    // typed report either.
    assert!(
        inventory
            .facts
            .iter()
            .chain(inventory.unclassified_file_operations.iter())
            .all(|fact| fact.identity.event_id() != Some("write-tool-started"))
    );
    assert_eq!(inventory.edit_reports().count(), 2);
}

#[test]
fn facts_report_counts_and_digest_never_become_paths_or_line_totals() {
    let (inventory, _) = registered_inventory(SOURCE);
    let edit = inventory
        .facts
        .iter()
        .find(|fact| fact.kind == FileEvidenceKind::ReportedEditCounts)
        .expect("FileEdit report");
    assert_eq!(
        edit.counts,
        Some(FileEditCounts {
            added: 1,
            updated: 0,
            deleted: 0,
            moved: 0
        })
    );
    assert_eq!(edit.action, RecordedFileAction::Create);
    assert_eq!(edit.outcome, RecordedOutcome::Reported);
    assert_eq!(
        edit.related_tool_result
            .as_ref()
            .map(|result| result.outcome),
        Some(RecordedOutcome::SucceededReported)
    );
    assert!(!edit.has_proven_paths());
    assert!(edit.files.is_none());
    assert!(edit.digest.is_none());

    let target = inventory
        .facts
        .iter()
        .find(|fact| fact.kind == FileEvidenceKind::ReportedTargets)
        .expect("FileChange report");
    assert_eq!(target.files, Some(2));
    assert_eq!(target.digest.as_deref(), Some("a".repeat(64).as_str()));
    assert!(target.counts.is_none());
    assert!(!target.has_proven_paths());
    assert!(
        inventory
            .edit_reports()
            .all(|fact| fact.counts.is_none_or(|counts| counts.total() > 0))
    );
}

#[test]
fn facts_latest_revision_wins_and_tool_result_pairs_by_exact_operation() {
    let base_identity = identity(Some(WORKER), TURN, "op-write");
    let observations = [
        Observation {
            harness_id: ExtensionId::parse(SOURCE).unwrap(),
            event_id: "edit".into(),
            revision: 0,
            identity: base_identity.clone(),
            observed_at_unix_ns: 10,
            kind: ObservationKind::FileEdit(FileEdit {
                added: 1,
                ..FileEdit::default()
            }),
        },
        Observation {
            harness_id: ExtensionId::parse(SOURCE).unwrap(),
            event_id: "edit".into(),
            revision: 1,
            identity: base_identity.clone(),
            observed_at_unix_ns: 11,
            kind: ObservationKind::FileEdit(FileEdit {
                updated: 1,
                ..FileEdit::default()
            }),
        },
        Observation {
            harness_id: ExtensionId::parse(SOURCE).unwrap(),
            event_id: "result".into(),
            revision: 0,
            identity: ObservationIdentity {
                scope: ObservationScope::Session,
                session_id: Some(SESSION.into()),
                worker_id: Some(WORKER.into()),
                turn_id: None,
                operation_id: Some("op-write".into()),
            },
            observed_at_unix_ns: 12,
            kind: ObservationKind::Tool {
                category: "other".into(),
                result: "failed".into(),
                operation: None,
            },
        },
        Observation {
            harness_id: ExtensionId::parse(SOURCE).unwrap(),
            event_id: "other-worker".into(),
            revision: 0,
            identity: identity(Some("worker-other"), TURN, "op-write"),
            observed_at_unix_ns: 13,
            kind: ObservationKind::FileEdit(FileEdit {
                deleted: 1,
                ..FileEdit::default()
            }),
        },
    ];
    let refs: Vec<&Observation> = observations.iter().collect();
    let inventory = inventory_observations(&refs, None);
    assert_eq!(inventory.facts.len(), 2);
    let same_worker = inventory
        .facts
        .iter()
        .find(|fact| fact.identity.worker_id() == Some(WORKER))
        .expect("same worker fact");
    assert_eq!(same_worker.counts.expect("counts").updated, 1);
    assert_eq!(same_worker.counts.expect("counts").added, 0);
    assert_eq!(
        same_worker
            .related_tool_result
            .as_ref()
            .map(|result| result.outcome),
        Some(RecordedOutcome::FailedReported)
    );
    let other = inventory
        .facts
        .iter()
        .find(|fact| fact.identity.worker_id() == Some("worker-other"))
        .expect("other worker fact");
    assert_eq!(
        other.related_tool_result, None,
        "exact operation identity includes the worker"
    );
}

#[test]
fn facts_legacy_archive_classifies_report_read_write_checkout_commit_honestly() {
    let record = |action: &str, path: Option<&str>| LegacyFileRecord {
        receiver_id: "receiver-e801".into(),
        source_id: Some("legacy.source".into()),
        service: Some("legacy-service".into()),
        agent_id: Some("agent-a".into()),
        session_id: Some("legacy-session".into()),
        turn_id: Some("legacy-turn".into()),
        event_id: Some(format!("event-{action}")),
        time_unix_nano: Some(100),
        action: action.into(),
        result: Some("success".into()),
        paths: path
            .and_then(|path| RecordedPath::new(RecordedPathRole::Recorded, path))
            .into_iter()
            .collect(),
        paths_complete: true,
        rename_from: None,
        rename_to: None,
    };
    let records = vec![
        record("report", Some("src/report.rs")),
        record("read", Some("src/read.rs")),
        record("write", Some("src/write.rs")),
        record("checkout", None),
        record("commit", None),
        record("unknown-action", Some("src/unknown.rs")),
    ];
    let inventory = inventory_legacy_records(&records);
    assert_eq!(inventory.facts.len(), 6);
    let fact = |action: &str| {
        inventory
            .facts
            .iter()
            .find(|fact| fact.identity.event_id() == Some(format!("event-{action}").as_str()))
            .expect("legacy fact")
    };
    assert_eq!(fact("report").class(), FileEvidenceClass::Report);
    assert_eq!(fact("report").kind, FileEvidenceKind::RecordedReport);
    assert_eq!(fact("read").class(), FileEvidenceClass::Read);
    assert!(!fact("read").is_edit_report());
    assert_eq!(fact("write").class(), FileEvidenceClass::WriteOrCheckout);
    assert_eq!(fact("write").kind, FileEvidenceKind::RecordedWrite);
    assert_eq!(fact("write").outcome, RecordedOutcome::SucceededReported);
    assert!(fact("write").has_proven_paths());
    assert_eq!(fact("checkout").class(), FileEvidenceClass::WriteOrCheckout);
    assert_eq!(fact("checkout").kind, FileEvidenceKind::RecordedCheckout);
    assert!(!fact("checkout").has_proven_paths());
    assert_eq!(fact("commit").class(), FileEvidenceClass::Commit);
    assert_eq!(fact("commit").kind, FileEvidenceKind::RecordedCommit);
    assert!(!fact("commit").has_proven_paths());
    assert_eq!(
        fact("unknown-action").class(),
        FileEvidenceClass::Unclassified
    );
    assert!(!fact("unknown-action").is_edit_report());
    assert_eq!(
        inventory.write_facts().count(),
        2,
        "write and checkout only"
    );
    assert_eq!(inventory.commit_facts().count(), 1);
    assert_eq!(inventory.facts_of_class(FileEvidenceClass::Read).count(), 1);
    assert_eq!(
        inventory.edit_reports().count(),
        1,
        "only explicit write is an edit report"
    );
}

#[test]
fn facts_legacy_raw_file_events_classify_only_explicit_file_actions() {
    let event = |action: &str| {
        LegacyFileRecord::from_event_json(&json!({
            "receiver_id": "receiver-e801", "id": 7, "source_id": "legacy.source",
            "service": "legacy-service", "agent_id": "agent-a", "session_id": "legacy-session",
            "turn_id": "legacy-turn", "time_unix_nano": 55, "domain": "file",
            "action": action, "subject": "src/lib.rs", "result": "success"
        }))
        .expect("file domain event parses")
    };
    assert_eq!(legacy_action("read").0, FileEvidenceKind::RecordedRead);
    assert_eq!(legacy_action("report").0, FileEvidenceKind::RecordedReport);
    assert_eq!(
        legacy_action("checkout").0,
        FileEvidenceKind::RecordedCheckout
    );
    assert_eq!(legacy_action("commit").0, FileEvidenceKind::RecordedCommit);
    let write = inventory_legacy_records(&[event("write")]);
    assert_eq!(write.edit_reports().count(), 1);
    let read = inventory_legacy_records(&[event("read")]);
    assert_eq!(read.edit_reports().count(), 0);
    assert_eq!(read.facts_of_class(FileEvidenceClass::Read).count(), 1);
    let checkout = inventory_legacy_records(&[event("checkout")]);
    assert_eq!(
        checkout.facts[0].class(),
        FileEvidenceClass::WriteOrCheckout
    );
    assert_eq!(checkout.facts[0].kind, FileEvidenceKind::RecordedCheckout);
    assert_eq!(checkout.edit_reports().count(), 0);
    let commit = inventory_legacy_records(&[event("commit")]);
    assert_eq!(commit.facts[0].class(), FileEvidenceClass::Commit);
    assert_eq!(commit.edit_reports().count(), 0);
    assert!(
        LegacyFileRecord::from_event_json(&json!({
            "receiver_id": "receiver-e801", "domain": "shell", "action": "write"
        }))
        .is_none(),
        "non-file domain events are not legacy file facts"
    );
}

#[test]
fn facts_legacy_review_edits_inventory_preserves_identity_paths_and_rename_pairs() {
    let review = json!({
        "format": "agenturm-review-v1",
        "edits": [
            {
                "source": {
                    "receiver_id": "receiver-e801", "id": "edit-1", "source_id": "legacy.source",
                    "service": "legacy-service", "agent_id": "agent-a", "session_id": "legacy-session",
                    "turn_id": "legacy-turn", "time_unix_nano": 40
                },
                "path": "src/lib.rs", "action": "edit", "source_action": "edit",
                "paths": [{"path": "src/lib.rs", "role": "recorded"}],
                "paths_complete": true, "from_path": null, "to_path": null,
                "result": "success", "effect": "recorded success"
            },
            {
                "source": {
                    "receiver_id": "receiver-e801", "id": 2, "session_id": "legacy-session",
                    "time_unix_nano": 41
                },
                "path": "src/old.rs", "action": "rename", "source_action": "rename",
                "paths": [
                    {"path": "src/old.rs", "role": "recorded"},
                    {"path": "src/old.rs", "role": "from"},
                    {"path": "src/new.rs", "role": "to"}
                ],
                "paths_complete": true, "from_path": "src/old.rs", "to_path": "src/new.rs",
                "result": "success", "effect": "recorded success"
            },
            {
                "source": {
                    "receiver_id": "receiver-e801", "id": "incomplete", "session_id": "legacy-session"
                },
                "path": "src/a.rs", "action": "rename", "source_action": "rename",
                "paths": [{"path": "src/a.rs", "role": "recorded"}],
                "paths_complete": false, "from_path": null, "to_path": null,
                "result": "not reported", "effect": "attempt; effect unknown"
            }
        ]
    });
    let inventory = inventory_legacy_review_edits(&review);
    assert_eq!(inventory.facts.len(), 3);
    let edit = &inventory.facts[0];
    let FileFactIdentity::LegacyArchive(identity) = &edit.identity else {
        panic!("legacy identity expected");
    };
    assert_eq!(identity.receiver_id, "receiver-e801");
    assert_eq!(identity.event_id.as_deref(), Some("edit-1"));
    assert_eq!(identity.session_id.as_deref(), Some("legacy-session"));
    assert_eq!(identity.time_unix_nano, Some(40));
    assert!(edit.has_proven_paths());
    assert_eq!(edit.outcome, RecordedOutcome::SucceededReported);
    let rename = &inventory.facts[1];
    assert_eq!(
        rename.rename,
        Some(RenamePair {
            from: "src/old.rs".into(),
            to: "src/new.rs".into()
        })
    );
    assert_eq!(rename.action, RecordedFileAction::Rename);
    // Incomplete rename paths are retained explicitly but never guessed.
    let incomplete = &inventory.facts[2];
    assert_eq!(incomplete.rename, None);
    assert!(
        incomplete
            .paths
            .as_ref()
            .is_some_and(|paths| !paths.complete)
    );
    assert_eq!(incomplete.outcome, RecordedOutcome::Unknown);
}

#[test]
fn facts_artifact_revisions_distinguish_commit_and_workspace_without_file_delta() {
    let mut app = AgenturmApp::empty_composition();
    let artifact = |event_id: &str, kind: &str, token: &str, at: u64| RawObservation {
        event_id: event_id.into(),
        revision: 0,
        identity: ObservationIdentity {
            scope: ObservationScope::Session,
            session_id: Some(SESSION.into()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns: at,
        kind: ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
            artifact_kind: kind.into(),
            revision: ArtifactRevisionValue::Known(token.into()),
            origin: ArtifactRevisionOrigin::ProducerDeclared,
            linked_fact: None,
        }),
    };
    app.register_harness(
        ExtensionId::parse(SOURCE).unwrap(),
        SyntheticHarness {
            rows: vec![
                artifact("commit-rev", "git_commit", "sha256:aaaa", 10),
                artifact("workspace-rev", "workspace", "sha256:bbbb", 11),
            ],
        },
    )
    .unwrap();
    let snapshot = app.refresh();
    assert!(snapshot.failures.is_empty());
    let refs: Vec<&Observation> = snapshot.observations.iter().collect();
    let inventory = inventory_observations(&refs, Some(snapshot.history_snapshot_id));
    assert_eq!(inventory.facts.len(), 2);
    let commit = &inventory.facts[0];
    assert_eq!(commit.class(), FileEvidenceClass::Commit);
    assert_eq!(commit.kind, FileEvidenceKind::CommitArtifact);
    assert_eq!(commit.artifact_revision.as_deref(), Some("sha256:aaaa"));
    assert!(!commit.has_proven_paths());
    assert!(commit.files.is_none());
    let workspace = &inventory.facts[1];
    assert_eq!(workspace.class(), FileEvidenceClass::WriteOrCheckout);
    assert_eq!(workspace.kind, FileEvidenceKind::WorkspaceRevision);
    assert_eq!(workspace.action, RecordedFileAction::WorkspaceRevision);
    assert!(!workspace.has_proven_paths());
    assert_eq!(inventory.write_facts().count(), 1);
    assert_eq!(
        inventory.edit_reports().count(),
        0,
        "artifacts never become file edits"
    );
}

#[test]
fn facts_support_matrix_documents_every_registered_adapter_and_legacy_archive() {
    let adapters: Vec<&str> = SUPPORT_MATRIX.iter().map(|row| row.adapter).collect();
    for expected in [
        "Claude Code",
        "Codex",
        "Pi",
        "OpenCode",
        "Kiro",
        "Legacy Python receiver archive",
    ] {
        assert!(adapters.contains(&expected), "matrix documents {expected}");
    }
    assert_eq!(adapters.len(), 6);
    for row in SUPPORT_MATRIX {
        for field in [
            row.report_facts,
            row.read_facts,
            row.write_checkout_facts,
            row.commit_facts,
            row.authorized_detail,
        ] {
            assert!(
                !field.trim().is_empty(),
                "{} has no blank fields",
                row.adapter
            );
        }
        assert!(
            row.authorized_detail.contains("grant")
                || row.authorized_detail.contains("Kiro")
                || row.authorized_detail.contains("archive"),
            "{} documents its authorized detail path",
            row.adapter
        );
    }
}
