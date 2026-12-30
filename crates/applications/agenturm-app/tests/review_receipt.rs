use agenturm_kernel::artifact_revision::{
    ArtifactRevisionLink, ArtifactRevisionObservation, ArtifactRevisionValue,
    ObservationArtifactRevisionOrigin as ObservationArtifactOrigin,
};
use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationStore,
};
use agenturm_store::Store;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static SCRATCH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[test]
fn receipt_preserves_the_exact_scope_and_private_destinations() {
    let scratch = Scratch::new();
    let db = scratch.0.join("history.sqlite");
    let destination = scratch.0.join("receipt");
    let mut store = Store::open(&db).unwrap();
    let codex = ExtensionId::parse("harness.codex").unwrap();
    let pi = ExtensionId::parse("harness.pi").unwrap();
    let row = |source: &ExtensionId,
               event: &str,
               timestamp,
               session: &str,
               turn,
               worker: Option<&str>| {
        let mut identity = ObservationIdentity::session(session);
        identity.turn_id = Some(turn);
        identity.worker_id = worker.map(str::to_owned);
        Observation {
            harness_id: source.clone(),
            event_id: event.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: timestamp,
            kind: ObservationKind::Message {
                role: "user".into(),
            },
        }
    };
    for (source, rows) in [
        (
            &codex,
            vec![
                row(&codex, "root-older", 1, "session", "turn".into(), None),
                row(&codex, "root-newer", 2, "session", "turn".into(), None),
                row(
                    &codex,
                    "other-worker",
                    3,
                    "session",
                    "turn".into(),
                    Some("worker"),
                ),
                row(&codex, "other-session", 4, "sibling", "turn".into(), None),
                row(&codex, "other-turn", 5, "session", "sibling".into(), None),
            ],
        ),
        (
            &pi,
            vec![row(&pi, "other-source", 6, "session", "turn".into(), None)],
        ),
    ] {
        store
            .commit(source.as_str(), None, "loaded", &rows)
            .unwrap();
    }
    drop(store);
    let review = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_agenturm"))
            .args([
                "review",
                "--harness-id",
                "harness.codex",
                "--session-id",
                "session",
                "--turn-id",
                "turn",
                "--limit",
                "1",
            ])
            .arg("--db")
            .arg(&db)
            .args(extra)
            .output()
            .unwrap()
    };
    let read_json = |output: Output| {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let legacy = read_json(review(&[]));
    assert_eq!(legacy.as_object().unwrap().len(), 4);
    assert!(
        legacy["history_identity"]
            .as_str()
            .is_some_and(|identity| !identity.is_empty())
    );
    let directory = destination.to_str().unwrap();
    let receipt = read_json(review(&["--format", "json", "--output", directory]));
    for key in ["observations", "has_more", "next_before"] {
        assert_eq!(receipt[key], legacy[key]);
    }
    assert_eq!(receipt["format"], "agenturm-review-receipt/1");
    assert_eq!(
        receipt["scope"],
        json!({
            "source_id":"harness.codex",
            "harness_id":"harness.codex",
            "session_id":"session",
            "turn_id":"turn",
            "worker_id":null,
            "worker_scope":"workerless",
        })
    );
    assert_eq!(
        receipt["snapshot_id"],
        receipt["next_before"]["snapshot_id"]
    );
    assert_eq!(receipt["observations"][0]["event_id"], "root-newer");
    assert_eq!(
        receipt["observations"][0]["observation"],
        json!({"kind":"message","role":"user"})
    );
    let saved_json = std::fs::read(destination.join("review.json")).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&saved_json).unwrap(),
        receipt
    );
    let markdown = std::fs::read_to_string(destination.join("review.md")).unwrap();
    assert!(markdown.contains("# Review receipt"));
    assert!(markdown.contains("Worker   Workerless"));
    assert!(markdown.contains("## Older evidence cursor"));
    let html = std::fs::read_to_string(destination.join("review.html")).unwrap();
    assert!(html.contains("&quot;event_id&quot;: &quot;root-newer&quot;"));
    assert!(!review(&["--output", directory]).status.success());
    assert_eq!(
        std::fs::read(destination.join("review.json")).unwrap(),
        saved_json
    );

    let worker = read_json(review(&["--format", "json", "--worker-id", "worker"]));
    assert_eq!(worker["scope"]["worker_id"], "worker");
    assert_eq!(worker["observations"][0]["event_id"], "other-worker");
    assert_eq!(worker["has_more"], false);
    assert!(worker["snapshot_id"].is_string());
    assert!(!review(&["--format", "unsupported"]).status.success());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&destination)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        for name in ["review.json", "review.md", "review.html"] {
            assert_eq!(
                std::fs::metadata(destination.join(name))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }
}

#[test]
fn artifact_aware_receipt_export_reports_exact_and_unknown_revisions() {
    let scratch = Scratch::new();
    let db = scratch.0.join("history.sqlite");
    let destination = scratch.0.join("receipt");
    let mut store = Store::open(&db).unwrap();
    let source = ExtensionId::parse("harness.synthetic-er11-cli").unwrap();
    let session = "er11-cli-session";
    let turn = "er11-cli-turn";
    let worker = "worker-blue";
    let token = |byte: char| format!("sha256:{}", byte.to_string().repeat(64));
    let identity = |worker_id: Option<&str>, turn_id: &str, operation: Option<&str>| {
        let mut identity = ObservationIdentity::session(session);
        identity.worker_id = worker_id.map(str::to_owned);
        identity.turn_id = Some(turn_id.into());
        identity.operation_id = operation.map(str::to_owned);
        identity
    };
    let check = |event: &str, at: u64, worker_id: Option<&str>, turn_id: &str| Observation {
        harness_id: source.clone(),
        event_id: event.into(),
        revision: 0,
        identity: identity(worker_id, turn_id, Some(&format!("op-{event}"))),
        observed_at_unix_ns: at,
        kind: ObservationKind::Check {
            category: "test".into(),
            result: "passed".into(),
        },
    };
    let artifact = |event: &str,
                    at: u64,
                    worker_id: Option<&str>,
                    turn_id: &str,
                    byte: char,
                    linked: Option<&str>| Observation {
        harness_id: source.clone(),
        event_id: event.into(),
        revision: 0,
        identity: identity(worker_id, turn_id, None),
        observed_at_unix_ns: at,
        kind: ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
            artifact_kind: "workspace".into(),
            revision: ArtifactRevisionValue::Known(token(byte)),
            origin: ObservationArtifactOrigin::ProducerDeclared,
            linked_fact: linked.map(|event| ArtifactRevisionLink {
                event_id: event.into(),
                revision: 0,
                operation_id: Some(format!("op-{event}")),
            }),
        }),
    };
    let rows = vec![
        artifact(
            "artifact-exact",
            100,
            Some(worker),
            turn,
            'e',
            Some("check-exact"),
        ),
        check("check-exact", 200, Some(worker), turn),
        Observation {
            harness_id: source.clone(),
            event_id: "complete".into(),
            revision: 0,
            identity: identity(Some(worker), turn, None),
            observed_at_unix_ns: 250,
            kind: ObservationKind::Lifecycle {
                state: "completed".into(),
                reason_code: None,
            },
        },
        artifact(
            "artifact-sibling",
            100,
            Some("worker-amber"),
            turn,
            'c',
            Some("check-sibling"),
        ),
        check("check-sibling", 150, Some("worker-amber"), turn),
        artifact(
            "artifact-old",
            100,
            None,
            "turn-old",
            'd',
            Some("check-old-pass"),
        ),
        check("check-old-pass", 150, None, "turn-old"),
        artifact("artifact-new", 300, None, "turn-old", 'b', None),
    ];
    store
        .commit(source.as_str(), None, "loaded", &rows)
        .unwrap();
    drop(store);
    let review = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_agenturm"))
            .args([
                "review",
                "--harness-id",
                source.as_str(),
                "--session-id",
                session,
            ])
            .arg("--db")
            .arg(&db)
            .args(extra)
            .output()
            .unwrap()
    };
    let directory = destination.to_str().unwrap();
    let output = review(&[
        "--turn-id",
        turn,
        "--worker-id",
        worker,
        "--format",
        "json",
        "--output",
        directory,
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        receipt["revision_verification"]["verdict"],
        "passed_for_recorded_revision"
    );
    assert_eq!(
        receipt["revision_verification"]["current_worktree_verified"],
        json!(false)
    );
    assert_eq!(
        receipt["revision_verification"]["scopes"][0]["artifact_links"][0]["fact"]["event_id"],
        "check-exact"
    );
    let verification = serde_json::to_string(&receipt["revision_verification"]).unwrap();
    assert!(!verification.contains("check-sibling"));
    assert!(!verification.contains("artifact-sibling"));
    let saved_json = std::fs::read(destination.join("review.json")).unwrap();
    let markdown = std::fs::read_to_string(destination.join("review.md")).unwrap();
    let html = std::fs::read_to_string(destination.join("review.html")).unwrap();
    assert!(markdown.contains("passed_for_recorded_revision"));
    assert!(html.contains("passed_for_recorded_revision"));
    assert!(markdown.contains("## Artifact-link evidence"));
    let second = review(&[
        "--turn-id",
        turn,
        "--worker-id",
        worker,
        "--format",
        "json",
        "--output",
        directory,
    ]);
    assert!(!second.status.success());
    assert_eq!(
        std::fs::read(destination.join("review.json")).unwrap(),
        saved_json
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&destination)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        for name in ["review.json", "review.md", "review.html"] {
            assert_eq!(
                std::fs::metadata(destination.join(name))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    let wrong_output = review(&["--turn-id", "turn-old", "--format", "json"]);
    assert!(
        wrong_output.status.success(),
        "{}",
        String::from_utf8_lossy(&wrong_output.stderr)
    );
    let wrong: Value = serde_json::from_slice(&wrong_output.stdout).unwrap();
    assert_eq!(
        wrong["revision_verification"]["verdict"],
        "revision_or_coverage_unknown"
    );
    assert_ne!(
        wrong["revision_verification"]["verdict"],
        "passed_for_recorded_revision"
    );
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let sequence = SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "agenturm-review-receipt-{}-{sequence}",
            std::process::id()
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
