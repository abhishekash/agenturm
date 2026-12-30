use super::{ReviewFormat, ReviewOutput, ReviewScope, render, revision};
use agenturm_kernel::artifact_revision::{
    ArtifactRevisionLink, ArtifactRevisionObservation, ArtifactRevisionProjection,
    ArtifactRevisionValue, ObservationArtifactRevisionOrigin as ObservationArtifactOrigin,
};
use agenturm_kernel::evidence_contracts::{ArtifactLinkEvidence, ArtifactRevision};
use agenturm_kernel::revision_verification::reduce_revision_verification_from_projection;
use agenturm_kernel::verification_outcome::{OutcomeScopeKey, reduce_verification_outcomes};
use agenturm_kernel::work_summary::FactRef;
use agenturm_kernel::{
    ExtensionId, FileChange, FileEdit, Observation, ObservationIdentity, ObservationKind,
    ObservationPage, ReadSnapshot,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const SOURCE: &str = "harness.synthetic-er11";
const SESSION: &str = "er11-session";
const TURN: &str = "er11-turn";
const WORKER: &str = "worker-blue";
const SIBLING: &str = "worker-amber";
const SNAPSHOT: u64 = 7;
const CANARY: &str = "fixture-payload-not-for-display";
const JOURNEYS_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test-support/fixtures/decision_journeys/journeys.json"
));

static SCRATCH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn known(byte: char) -> String {
    format!("sha256:{}", byte.to_string().repeat(64))
}

fn base(event_id: &str, at: u64, kind: ObservationKind) -> Observation {
    let mut identity = ObservationIdentity::session(SESSION);
    identity.worker_id = Some(WORKER.into());
    identity.turn_id = Some(TURN.into());
    Observation {
        harness_id: ExtensionId::parse(SOURCE).unwrap(),
        event_id: event_id.into(),
        revision: 0,
        identity,
        observed_at_unix_ns: at,
        kind,
    }
}

fn with_worker(mut row: Observation, worker: Option<&str>) -> Observation {
    row.identity.worker_id = worker.map(str::to_owned);
    row
}

fn with_turn(mut row: Observation, turn: Option<&str>) -> Observation {
    row.identity.turn_id = turn.map(str::to_owned);
    row
}

fn check(event_id: &str, at: u64, category: &str, result: &str) -> Observation {
    let mut row = base(
        event_id,
        at,
        ObservationKind::Check {
            category: category.into(),
            result: result.into(),
        },
    );
    row.identity.operation_id = Some(format!("op-{event_id}"));
    row
}

fn edit(event_id: &str, at: u64) -> Observation {
    let mut row = base(
        event_id,
        at,
        ObservationKind::FileEdit(FileEdit {
            updated: 1,
            ..FileEdit::default()
        }),
    );
    row.identity.operation_id = Some(format!("op-{event_id}"));
    row
}

fn change(event_id: &str, at: u64, files: u16, digest: String) -> Observation {
    let mut row = base(
        event_id,
        at,
        ObservationKind::FileChange(FileChange { files, digest }),
    );
    row.identity.operation_id = Some(format!("op-{event_id}"));
    row
}

fn artifact(event_id: &str, at: u64, token: char, linked_event: Option<&str>) -> Observation {
    base(
        event_id,
        at,
        ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
            artifact_kind: "workspace".into(),
            revision: ArtifactRevisionValue::Known(known(token)),
            origin: ObservationArtifactOrigin::ProducerDeclared,
            linked_fact: linked_event.map(|target| ArtifactRevisionLink {
                event_id: target.into(),
                revision: 0,
                operation_id: Some(format!("op-{target}")),
            }),
        }),
    )
}

fn lifecycle(event_id: &str, at: u64, state: &str) -> Observation {
    base(
        event_id,
        at,
        ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: None,
        },
    )
}

fn page_with(observations: Vec<Observation>, has_more: bool) -> Value {
    crate::history_page_data(ObservationPage {
        observations,
        has_more,
        snapshot_id: ReadSnapshot::from(SNAPSHOT),
    })
}

fn page(observations: Vec<Observation>) -> Value {
    page_with(observations, false)
}

fn scope() -> ReviewScope<'static> {
    ReviewScope {
        harness_id: SOURCE,
        session_id: SESSION,
        turn_id: Some(TURN),
        trace_id: None,
        worker_id: Some(WORKER),
        historical: false,
    }
}

fn historical_scope() -> ReviewScope<'static> {
    ReviewScope {
        historical: true,
        ..scope()
    }
}

fn workerless_scope() -> ReviewScope<'static> {
    ReviewScope {
        worker_id: None,
        ..scope()
    }
}

fn all_workers_scope() -> ReviewScope<'static> {
    ReviewScope {
        turn_id: None,
        worker_id: None,
        ..scope()
    }
}

fn render_format(page: Value, scope: ReviewScope<'_>, format: ReviewFormat) -> String {
    render(
        page,
        scope,
        SNAPSHOT.into(),
        &ReviewOutput {
            format: Some(format),
            directory: None,
        },
    )
    .unwrap()
}

fn render_json(page: Value, scope: ReviewScope<'_>) -> Value {
    serde_json::from_str(&render_format(page, scope, ReviewFormat::Json)).unwrap()
}

fn artifact_revision_link_events(receipt: &Value) -> Vec<String> {
    receipt["revision_verification"]["scopes"][0]["artifact_links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|link| link["fact"]["event_id"].as_str().unwrap().to_owned())
        .collect()
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let sequence = SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "agenturm-er11-receipt-{}-{sequence}",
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

#[test]
fn exact_recorded_revision_pass_is_rendered_faithfully_without_checkout_claim() {
    let rows = vec![
        base(
            "request-user",
            50,
            ObservationKind::Message {
                role: "user".into(),
            },
        ),
        artifact("artifact-exact", 100, 'e', Some("check-exact")),
        check("check-exact", 200, "test", "passed"),
        lifecycle("complete", 250, "completed"),
    ];
    let receipt = render_json(page(rows.clone()), scope());
    assert_eq!(receipt["revision_verification"]["mode"], "exact_turn");
    assert_eq!(
        receipt["revision_verification"]["verdict"],
        json!("passed_for_recorded_revision")
    );
    assert_eq!(
        receipt["revision_verification"]["current_worktree_verified"],
        json!(false)
    );
    let scoped = &receipt["revision_verification"]["scopes"][0];
    assert_eq!(scoped["verdict"], "passed_for_recorded_revision");
    assert_eq!(scoped["selected_artifact"]["revision"], json!(known('e')));
    assert_eq!(scoped["selected_artifact"]["origin"], "producer_declared");
    assert_eq!(scoped["artifact_links"][0]["link_state"], "exact");
    assert_eq!(
        scoped["artifact_links"][0]["verdict"],
        "passed_for_recorded_revision"
    );
    assert_eq!(
        scoped["artifact_links"][0]["matches_selected_artifact"],
        json!(true)
    );
    assert_eq!(scoped["coverage"]["complete"], json!(true));
    assert_eq!(
        receipt["revision_verification"]["recorded_sequence"][0]["kind"],
        "check"
    );
    assert!(
        receipt["revision_verification"]["remaining_unverified"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line
                .as_str()
                .unwrap()
                .contains("present checkout is not verified"))
    );

    for format in [
        ReviewFormat::Text,
        ReviewFormat::Markdown,
        ReviewFormat::Html,
    ] {
        let rendered = render_format(page(rows.clone()), scope(), format);
        for marker in [
            "Evidence handoff",
            "Request availability: available in loaded evidence",
            "Owner/scope: source",
            "Recorded checks and changes in order",
            "Check · test · passed",
            "Artifact-link evidence",
            "passed_for_recorded_revision",
            "linked artifact workspace @ sha256:",
            "matches selected recorded revision: yes",
            "Remaining unverified work",
            "present checkout is not verified",
            "Revision coverage",
            "Next human action",
        ] {
            assert!(rendered.contains(marker), "missing {marker} in tour");
        }
        let lower = rendered.to_ascii_lowercase();
        for forbidden in [
            "current worktree passes",
            "current worktree verified",
            "certified",
            "approved for release",
        ] {
            assert!(!lower.contains(forbidden), "forbidden claim {forbidden}");
        }
    }
}

#[test]
fn chronological_pass_before_later_change_never_becomes_exact_revision_proof() {
    let linked_rows = vec![
        artifact("artifact-old", 90, 'a', Some("check-pass")),
        check("check-pass", 100, "test", "passed"),
        edit("edit-later", 300),
    ];
    let receipt = render_json(page(linked_rows.clone()), scope());
    assert_eq!(
        receipt["revision_verification"]["verdict"],
        "passed_before_later_change"
    );
    assert_ne!(
        receipt["revision_verification"]["verdict"],
        "passed_for_recorded_revision"
    );
    let check_link = &receipt["revision_verification"]["scopes"][0]["artifact_links"][0];
    assert_eq!(check_link["verdict"], "passed_before_later_change");
    assert_eq!(check_link["stale"], json!(true));
    assert_eq!(check_link["changes_after"][0]["event_id"], "edit-later");
    let remaining = receipt["revision_verification"]["remaining_unverified"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line.as_str().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        remaining.contains("occurred after check 'test' passed and is not covered"),
        "{remaining}"
    );
    assert!(!remaining.contains("passed_for_recorded_revision"));
    let text = render_format(page(linked_rows), scope(), ReviewFormat::Markdown);
    assert!(text.contains("passed_before_later_change"));
    assert!(text.contains("not covered"));
    assert!(!text.contains("passed_for_recorded_revision"));

    // Even a chronological pass with no artifact linkage never becomes exact.
    let unlinked = vec![
        check("check-pass", 100, "test", "passed"),
        edit("edit-later", 300),
    ];
    let receipt = render_json(page(unlinked), scope());
    assert_eq!(
        receipt["revision_verification"]["verdict"],
        "passed_before_later_change"
    );
    assert_eq!(
        receipt["revision_verification"]["scopes"][0]["artifact_links"][0]["link_state"],
        "missing"
    );
}

#[test]
fn exact_and_unlinked_failures_stay_distinct() {
    let exact = render_json(
        page(vec![
            artifact("artifact-fail", 100, 'f', Some("check-fail")),
            check("check-fail", 200, "test", "failed"),
            lifecycle("complete", 250, "completed"),
        ]),
        scope(),
    );
    assert_eq!(
        exact["revision_verification"]["verdict"],
        "failed_for_recorded_revision"
    );
    assert_eq!(
        exact["revision_verification"]["scopes"][0]["contradictions"][0]["kind"],
        "failed_check"
    );
    assert!(
        exact["revision_verification"]["remaining_unverified"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line
                .as_str()
                .unwrap()
                .contains("Check 'test' failed for the recorded revision."))
    );
    let text = render_format(
        page(vec![
            artifact("artifact-fail", 100, 'f', Some("check-fail")),
            check("check-fail", 200, "test", "failed"),
            lifecycle("complete", 250, "completed"),
        ]),
        scope(),
        ReviewFormat::Markdown,
    );
    assert!(text.contains("failed_for_recorded_revision"));
    assert!(!text.contains("passed_for_recorded_revision"));

    let unlinked = render_json(
        page(vec![
            check("check-fail", 200, "test", "failed"),
            lifecycle("complete", 250, "completed"),
        ]),
        scope(),
    );
    assert_eq!(
        unlinked["revision_verification"]["verdict"],
        "revision_or_coverage_unknown"
    );
    assert_ne!(
        unlinked["revision_verification"]["verdict"],
        "failed_for_recorded_revision"
    );
    assert_eq!(
        unlinked["revision_verification"]["scopes"][0]["artifact_links"][0]["link_state"],
        "missing"
    );
    assert!(
        unlinked["revision_verification"]["remaining_unverified"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line
                .as_str()
                .unwrap()
                .contains("no exact recorded-revision result"))
    );
}

#[test]
fn no_applicable_check_and_unknown_coverage_are_rendered_faithfully() {
    let completed = render_json(page(vec![lifecycle("complete", 250, "completed")]), scope());
    assert_eq!(
        completed["revision_verification"]["verdict"],
        "no_applicable_check_recorded"
    );
    assert_eq!(
        completed["revision_verification"]["scopes"][0]["coverage"]["complete"],
        json!(true)
    );
    assert_eq!(
        completed["revision_verification"]["scopes"][0]["contradictions"][0]["kind"],
        "no_applicable_check"
    );
    let marker = render_format(
        page(vec![lifecycle("complete", 250, "completed")]),
        scope(),
        ReviewFormat::Text,
    );
    assert!(marker.contains("no_applicable_check_recorded"));

    let empty = render_json(page(Vec::new()), scope());
    assert_eq!(
        empty["revision_verification"]["verdict"],
        "revision_or_coverage_unknown"
    );
    assert_eq!(
        empty["revision_verification"]["scopes"][0]["coverage"]["scope_retained"],
        json!(false)
    );
    assert!(
        empty["revision_verification"]["remaining_unverified"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line
                .as_str()
                .unwrap()
                .contains("No exact verification scope was retained"))
    );

    let partial = render_json(
        page_with(vec![lifecycle("complete", 250, "completed")], true),
        scope(),
    );
    assert_eq!(
        partial["revision_verification"]["verdict"],
        "revision_or_coverage_unknown"
    );
    assert_eq!(
        partial["revision_verification"]["scopes"][0]["coverage"]["page_truncated"],
        json!(true)
    );
    assert_eq!(
        partial["revision_verification"]["scopes"][0]["coverage"]["complete"],
        json!(false)
    );
    assert!(
        partial["revision_verification"]["scopes"][0]["coverage"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("partial_outcome_coverage"))
    );

    // Historical records may be superseded; the reader must not claim exact
    // recorded-revision proof from them.
    let historical = render_json(
        page(vec![
            artifact("artifact-exact", 100, 'e', Some("check-exact")),
            check("check-exact", 200, "test", "passed"),
            lifecycle("complete", 250, "completed"),
        ]),
        historical_scope(),
    );
    assert_eq!(
        historical["revision_verification"]["verdict"],
        "revision_or_coverage_unknown"
    );
    assert_eq!(
        historical["revision_verification"]["historical"],
        json!(true)
    );
}

#[test]
fn wrong_worker_and_wrong_revision_are_excluded() {
    let rows = vec![
        artifact("artifact-blue", 100, 'b', Some("check-blue-failed")),
        check("check-blue-failed", 200, "test", "failed"),
        with_worker(
            artifact("artifact-amber", 100, 'c', Some("check-amber-pass")),
            Some(SIBLING),
        ),
        with_worker(
            check("check-amber-pass", 150, "test", "passed"),
            Some(SIBLING),
        ),
    ];
    let receipt = render_json(page(rows), scope());
    assert_eq!(
        receipt["revision_verification"]["verdict"],
        "failed_for_recorded_revision"
    );
    assert_eq!(
        receipt["revision_verification"]["scopes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        artifact_revision_link_events(&receipt),
        vec!["check-blue-failed".to_string()]
    );
    let rendered = format!(
        "{}\n{}",
        serde_json::to_string(&receipt["revision_verification"]).unwrap(),
        render_format(
            page(vec![
                artifact("artifact-blue", 100, 'b', Some("check-blue-failed")),
                check("check-blue-failed", 200, "test", "failed"),
                with_worker(
                    artifact("artifact-amber", 100, 'c', Some("check-amber-pass")),
                    Some(SIBLING),
                ),
                with_worker(
                    check("check-amber-pass", 150, "test", "passed"),
                    Some(SIBLING)
                ),
            ]),
            scope(),
            ReviewFormat::Markdown,
        )
        .split("## Latest captured request")
        .next()
        .unwrap()
        .to_owned()
    );
    assert!(!rendered.contains("check-amber-pass"));
    assert!(!rendered.contains("artifact-amber"));

    // A workerless exact turn does not adopt a named worker's observations.
    let workerless = render_json(
        page(vec![
            artifact("artifact-blue", 100, 'b', Some("check-blue-failed")),
            check("check-blue-failed", 200, "test", "failed"),
        ]),
        workerless_scope(),
    );
    assert_eq!(
        workerless["revision_verification"]["verdict"],
        "revision_or_coverage_unknown"
    );
    assert_eq!(
        workerless["revision_verification"]["owner_scope"]["worker_scope"],
        "workerless"
    );
    assert!(
        workerless["revision_verification"]["recorded_sequence"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        workerless["revision_verification"]["scopes"][0]["coverage"]["scope_retained"],
        json!(false)
    );

    // A pass linked to an older revision never validates the selected revision.
    let wrong_revision = render_json(
        page(vec![
            artifact("artifact-old", 100, 'd', Some("check-old-pass")),
            check("check-old-pass", 150, "test", "passed"),
            artifact("artifact-new", 300, 'b', None),
        ]),
        scope(),
    );
    assert_eq!(
        wrong_revision["revision_verification"]["verdict"],
        "revision_or_coverage_unknown"
    );
    let scoped = &wrong_revision["revision_verification"]["scopes"][0];
    assert_eq!(scoped["selected_artifact"]["revision"], json!(known('b')));
    assert_eq!(scoped["artifact_links"][0]["link_state"], "exact");
    assert_eq!(
        scoped["artifact_links"][0]["linked_artifact"]["revision"],
        json!(known('d'))
    );
    assert_eq!(
        scoped["artifact_links"][0]["matches_selected_artifact"],
        json!(false)
    );
    assert_eq!(scoped["artifact_links"][0]["verdict"], "other_revision");
    assert!(
        scoped["coverage"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("linked_different_revision"))
    );
    let wrong_text = render_format(
        page(vec![
            artifact("artifact-old", 100, 'd', Some("check-old-pass")),
            check("check-old-pass", 150, "test", "passed"),
            artifact("artifact-new", 300, 'b', None),
        ]),
        scope(),
        ReviewFormat::Markdown,
    );
    assert!(wrong_text.contains("revision_or_coverage_unknown"));
    assert!(wrong_text.contains("different recorded revision"));
    assert!(!wrong_text.contains("passed_for_recorded_revision"));
}

#[test]
fn session_wide_receipt_reports_each_exact_scope_without_aggregating() {
    let amber = with_worker(
        with_turn(
            artifact("artifact-amber", 100, 'c', Some("check-amber-fail")),
            Some("turn-amber"),
        ),
        Some(SIBLING),
    );
    let amber_check = with_worker(
        with_turn(
            check("check-amber-fail", 150, "lint", "failed"),
            Some("turn-amber"),
        ),
        Some(SIBLING),
    );
    let rows = vec![
        artifact("artifact-blue", 100, 'b', Some("check-blue-pass")),
        check("check-blue-pass", 150, "test", "passed"),
        amber,
        amber_check,
    ];
    let receipt = render_json(page(rows.clone()), all_workers_scope());
    let verification = &receipt["revision_verification"];
    assert_eq!(verification["mode"], "recorded_scopes");
    assert_eq!(verification["verdict"], Value::Null);
    let scopes = verification["scopes"].as_array().unwrap();
    assert_eq!(scopes.len(), 2);
    let verdicts = scopes
        .iter()
        .map(|scope| {
            (
                scope["scope"]["worker_id"].as_str().unwrap().to_owned(),
                scope["verdict"].as_str().unwrap().to_owned(),
            )
        })
        .collect::<Vec<_>>();
    assert!(verdicts.contains(&(WORKER.to_string(), "passed_for_recorded_revision".into())));
    assert!(verdicts.contains(&(SIBLING.to_string(), "failed_for_recorded_revision".into())));
    assert!(
        verification["next_human_action"]
            .as_str()
            .unwrap()
            .contains("no single session-wide verdict is asserted")
    );
    let text = render_format(page(rows), all_workers_scope(), ReviewFormat::Text);
    assert!(text.contains("passed_for_recorded_revision"));
    assert!(text.contains("failed_for_recorded_revision"));
    assert!(text.contains("no single session-wide verdict is asserted"));
}

#[test]
fn recorded_checks_and_changes_are_ordered_and_corrected_revisions_win() {
    let stale = check("check-pass", 100, "test", "failed");
    let corrected = Observation {
        revision: 1,
        ..check("check-pass", 100, "test", "passed")
    };
    let rows = vec![
        edit("edit-later", 300),
        check("check-lint", 200, "lint", "passed"),
        stale,
        corrected,
    ];
    let receipt = render_json(page(rows), scope());
    let sequence = receipt["revision_verification"]["recorded_sequence"]
        .as_array()
        .unwrap();
    assert_eq!(sequence.len(), 3);
    assert_eq!(
        sequence
            .iter()
            .map(|entry| entry["event_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["check-pass", "check-lint", "edit-later"]
    );
    assert_eq!(
        sequence
            .iter()
            .map(|entry| entry["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["check", "check", "file_edit"]
    );
    assert_eq!(sequence[0]["result"], "passed");
    assert_eq!(sequence[0]["revision"], 1);
    assert_eq!(
        sequence
            .iter()
            .map(|entry| entry["observed_at_unix_ns"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [100, 200, 300]
    );
}

#[test]
fn formatter_omits_private_commitments_and_unadmitted_observation_fields() {
    let rows = vec![
        artifact("artifact-exact", 100, 'e', Some("check-exact")),
        check("check-exact", 150, "test", "passed"),
        change("change-private", 200, 1, CANARY.into()),
    ];
    let mut page_value = page(rows);
    // An unadmitted payload field on a check row must be rejected rather than
    // carried into the artifact-aware receipt presentation.
    page_value["observations"][1]["observation"]["raw_output"] = json!(CANARY);
    let observations = revision::observations_from_page(&page_value["observations"]);
    assert_eq!(observations.len(), 2, "the malformed check row is skipped");
    let presentation = revision::receipt_presentation(
        &observations,
        revision::ScopeFilter {
            source_id: SOURCE,
            session_id: SESSION,
            worker_id: Some(WORKER),
            turn_id: Some(TURN),
        },
        Some(SNAPSHOT.into()),
        false,
        false,
    );
    let combined = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        presentation.to_json(SNAPSHOT.into(), true),
        presentation.handoff_text(true, SNAPSHOT.into()),
        presentation.sequence_text(),
        presentation.artifact_evidence_text(),
        presentation.remaining_text(),
        presentation.coverage_text()
    );
    assert!(!combined.contains(CANARY), "private payload leaked");
    assert!(!combined.contains("digest"));
    assert!(
        presentation
            .sequence_text()
            .contains("1 reported target · write unverified")
    );
}

#[test]
fn private_export_preserves_modes_no_overwrite_and_artifact_sections() {
    let scratch = Scratch::new();
    let destination = scratch.0.join("receipt");
    let page_value = page(vec![
        artifact("artifact-exact", 100, 'e', Some("check-exact")),
        change("change-target", 120, 1, "a".repeat(64)),
        check("check-exact", 150, "test", "passed"),
    ]);
    let markdown = render(
        page_value.clone(),
        scope(),
        SNAPSHOT.into(),
        &ReviewOutput {
            format: Some(ReviewFormat::Markdown),
            directory: Some(destination.clone()),
        },
    )
    .unwrap();
    assert!(markdown.contains("passed_for_recorded_revision"));
    assert!(markdown.contains("## Artifact-link evidence"));
    let saved_json = std::fs::read(destination.join("review.json")).unwrap();
    let parsed: Value = serde_json::from_slice(&saved_json).unwrap();
    assert_eq!(
        parsed["revision_verification"]["verdict"],
        "passed_for_recorded_revision"
    );
    let saved_markdown = std::fs::read(destination.join("review.md")).unwrap();
    let saved_html = std::fs::read(destination.join("review.html")).unwrap();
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
    let second = render(
        page_value,
        scope(),
        SNAPSHOT.into(),
        &ReviewOutput {
            format: Some(ReviewFormat::Markdown),
            directory: Some(destination.clone()),
        },
    );
    assert!(second.is_err());
    assert_eq!(
        std::fs::read(destination.join("review.json")).unwrap(),
        saved_json
    );
    assert_eq!(
        std::fs::read(destination.join("review.md")).unwrap(),
        saved_markdown
    );
    assert_eq!(
        std::fs::read(destination.join("review.html")).unwrap(),
        saved_html
    );
}

fn observation_from_fact(fact: &FactRef, kind: ObservationKind) -> Observation {
    let mut identity = ObservationIdentity::session(fact.session_id.clone().unwrap_or_default());
    identity.worker_id = fact.worker_id.clone();
    identity.turn_id = fact.turn_id.clone();
    identity.operation_id = fact.operation_id.clone();
    Observation {
        harness_id: fact.source_id.clone(),
        event_id: fact.event_id.clone(),
        revision: fact.revision,
        identity,
        observed_at_unix_ns: fact.observed_at_unix_ns.unwrap_or(0),
        kind,
    }
}

fn fixture_scope(decision: &Value) -> OutcomeScopeKey {
    let owner = &decision["selected_owner"];
    OutcomeScopeKey {
        source_id: ExtensionId::parse(owner["source_id"].as_str().unwrap()).unwrap(),
        session_id: owner["session_id"].as_str().unwrap().into(),
        worker_id: owner["worker_id"].as_str().map(str::to_owned),
        turn_id: owner["turn_id"].as_str().map(str::to_owned),
    }
}

fn fixture_presentation(fixture: &Value, id: &str) -> (revision::RevisionScopePresentation, Value) {
    let journey = fixture["journeys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|journey| journey["id"] == id)
        .unwrap()
        .clone();
    let mut observations = Vec::new();
    for check in journey["checks"].as_array().unwrap() {
        let fact: FactRef = serde_json::from_value(check["fact"].clone()).unwrap();
        observations.push(observation_from_fact(
            &fact,
            ObservationKind::Check {
                category: check["category"].as_str().unwrap().into(),
                result: check["result"].as_str().unwrap().into(),
            },
        ));
    }
    if let Some(changes) = journey["changes"].as_array() {
        for change in changes {
            let fact: FactRef = serde_json::from_value(change.clone()).unwrap();
            observations.push(observation_from_fact(
                &fact,
                ObservationKind::FileEdit(FileEdit {
                    updated: 1,
                    ..FileEdit::default()
                }),
            ));
        }
    }
    let snapshot = observations
        .first()
        .map(|row| ReadSnapshot::from(row.observed_at_unix_ns.max(SNAPSHOT)))
        .unwrap_or(ReadSnapshot::from(SNAPSHOT));
    let refs: Vec<&Observation> = observations.iter().collect();
    let outcomes = reduce_verification_outcomes(&refs, Some(snapshot), false);
    let projection = ArtifactRevisionProjection {
        artifact_revisions: serde_json::from_value::<Vec<ArtifactRevision>>(
            journey["artifact_revisions"].clone(),
        )
        .unwrap_or_default(),
        links: serde_json::from_value::<Vec<ArtifactLinkEvidence>>(
            journey["artifact_links"].clone(),
        )
        .unwrap_or_default(),
        unresolved_links: 0,
    };
    let reduction = reduce_revision_verification_from_projection(&outcomes, &projection);
    let scope = fixture_scope(&journey["decision"]);
    let presentation = revision::present_from_reduction(&reduction, &scope, false);
    (presentation, journey)
}

#[test]
fn receipt_consumes_er06_decision_fixtures_for_exact_and_stale_revision_verdicts() {
    let fixture: Value = serde_json::from_str(JOURNEYS_JSON).unwrap();
    let (exact, exact_journey) = fixture_presentation(&fixture, "exact_same_revision_pass");
    assert_eq!(
        exact.verdict,
        exact_journey["decision"]["revision_verdict"]
            .as_str()
            .unwrap()
    );
    assert_eq!(exact.verdict, "passed_for_recorded_revision");
    assert_eq!(
        exact.next_human_action,
        "Review the retained evidence for the recorded revision; re-run checks if you need to verify the present checkout."
    );
    assert!(
        exact
            .remaining_unverified
            .iter()
            .any(|line| line.contains("present checkout is not verified"))
    );

    let (stale, stale_journey) = fixture_presentation(&fixture, "fail_pass_later_edit");
    assert_eq!(
        stale.verdict,
        stale_journey["decision"]["revision_verdict"]
            .as_str()
            .unwrap()
    );
    assert_eq!(stale.verdict, "passed_before_later_change");
    assert_ne!(stale.verdict, "passed_for_recorded_revision");
    let wrong = stale_journey["wrong_decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|wrong| wrong["id"] == "promote_stale_pass_to_exact")
        .unwrap();
    assert_ne!(
        stale.verdict,
        wrong["overrides"]["revision_verdict"].as_str().unwrap()
    );
}
