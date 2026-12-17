use super::*;
use agenturm_kernel::{FileEdit, ObservationIdentity};

const SOURCE: &str = "harness.codex";
const SESSION: &str = "session-g04";
const WORKER: &str = "worker-g04";
const TURN: &str = "turn-g04";

fn session_record() -> RecordedSession {
    RecordedSession {
        harness_id: SOURCE.into(),
        provider_display_name: None,
        session_id: SESSION.into(),
        worker_id: Some(WORKER.into()),
        task_title: Some("Synthetic release check".into()),
        native_context: None,
        project_path: Some("/synthetic/payments-api".into()),
        project_origin: Some(agenturm_ui::ProjectOrigin::NativeRecordedWorkspace),
        updated_at_unix_ns: 10_000_000_000,
        snapshot_id: Default::default(),
        state: None,
        reason: None,
        turn_id: Some(TURN.into()),
        worker_failures: Vec::new(),
        worker_failures_truncated: false,
        parent_session_id: None,
        relationship_kind: None,
        review_version: agenturm_ui::ReviewVersion {
            receipt_sequence: 4,
            retained_observations: 2,
        },
        reviewed: false,
        review_status_known: true,
        pending_status_known: true,
        history_identity: None,
        pending_requests: Vec::new(),
        home_evidence: Default::default(),
    }
}

fn observation(sequence: u64, kind: ObservationKind, turn: Option<&str>) -> Observation {
    let mut identity = ObservationIdentity::session(SESSION);
    identity.worker_id = Some(WORKER.into());
    identity.turn_id = turn.map(str::to_owned);
    Observation {
        harness_id: ExtensionId::parse(SOURCE).unwrap(),
        event_id: format!("event-{sequence}"),
        revision: 0,
        identity,
        observed_at_unix_ns: sequence * 1_000_000_000,
        kind,
    }
}

fn edit(sequence: u64, added: u16, updated: u16, turn: Option<&str>) -> Observation {
    let mut row = observation(
        sequence,
        ObservationKind::FileEdit(FileEdit {
            added,
            updated,
            ..FileEdit::default()
        }),
        turn,
    );
    row.identity.operation_id = Some(format!("edit-op-{sequence}"));
    row
}

fn check(sequence: u64, category: &str, result: &str, turn: Option<&str>) -> Observation {
    observation(
        sequence,
        ObservationKind::Check {
            category: category.into(),
            result: result.into(),
        },
        turn,
    )
}

fn lifecycle(sequence: u64, state: &str, reason: Option<&str>, turn: Option<&str>) -> Observation {
    observation(
        sequence,
        ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: reason.map(str::to_owned),
        },
        turn,
    )
}

fn panes_for(
    session: &RecordedSession,
    rows: Vec<Observation>,
    truncated: bool,
) -> (Snapshot, SessionPaneIds) {
    let mut snapshot = Snapshot {
        observations: rows,
        observations_truncated: truncated,
        ..Snapshot::default()
    };
    let panes = add_session_panes(&mut snapshot, session);
    (snapshot, panes)
}

fn overview_rows<'a>(snapshot: &'a Snapshot, panes: &SessionPaneIds) -> &'a [MetricRow] {
    &snapshot.panes[&panes.overview].rows
}

fn details_rows<'a>(snapshot: &'a Snapshot, panes: &SessionPaneIds) -> &'a [MetricRow] {
    &snapshot.panes[&panes.details].rows
}

fn value<'a>(rows: &'a [MetricRow], label: &str) -> Option<&'a str> {
    rows.iter()
        .find(|row| row.label == label)
        .map(|row| row.value.as_str())
}

#[test]
fn v2_g04_clean() {
    let mut session = session_record();
    session.state = Some("completed".into());
    let rows = vec![
        observation(
            1,
            ObservationKind::Message {
                role: "user".into(),
            },
            Some(TURN),
        ),
        lifecycle(2, "running", None, Some(TURN)),
        edit(3, 2, 1, Some(TURN)),
        observation(
            4,
            ObservationKind::Message {
                role: "assistant".into(),
            },
            Some(TURN),
        ),
        check(5, "test", "passed", Some(TURN)),
        lifecycle(6, "completed", None, Some(TURN)),
        observation(
            7,
            ObservationKind::Message {
                role: "assistant".into(),
            },
            Some(TURN),
        ),
    ];
    let (snapshot, panes) = panes_for(&session, rows, false);
    let overview = overview_rows(&snapshot, &panes);
    let labels: Vec<&str> = overview.iter().map(|row| row.label.as_str()).collect();

    for forbidden in [
        "Source",
        "Session",
        "Worker",
        "Task title",
        "Provider",
        "Project",
        "Project source",
        "Recorded state",
        "Last recorded update",
        "Latest turn evidence",
        "Recorded turns on page",
        "Message role",
        "Latest attributable progress",
        "Failures",
        "Usage",
        "Evidence coverage",
    ] {
        assert!(
            !labels.contains(&forbidden),
            "overview repeats header/technical or empty metric {forbidden}: {overview:?}"
        );
    }
    assert!(
        !overview
            .iter()
            .any(|row| row.value.contains("Message role")),
        "assistant message-role filler leaked into summary: {overview:?}"
    );
    for row in overview {
        assert!(!row.value.is_empty(), "empty row value: {row:?}");
        for empty in [
            "No file edits on this page",
            "No checks on this page",
            "No failures recorded on this page",
            "No usage recorded on this page",
        ] {
            assert!(
                !row.value.contains(empty),
                "stacked empty metric {empty}: {overview:?}"
            );
        }
    }

    let recent = value(overview, "Recent work").expect("recent work row");
    assert!(recent.contains("Turn completed"), "{recent}");
    let edits = value(overview, "Reported edits").expect("reported edits row");
    assert!(
        edits.contains("reported edit")
            && edits.contains("added 2")
            && edits.contains("updated 1")
            && edits.contains("not verified writes"),
        "{edits}"
    );
    let checks = value(overview, "Checks").expect("checks row");
    assert!(checks.starts_with("Passed"), "{checks}");
    assert!(checks.contains("test"), "{checks}");
    let outcome = value(overview, "Outcome").expect("outcome row");
    assert!(outcome.contains("completed"), "{outcome}");
    assert!(
        !labels.contains(&"Coverage"),
        "complete page needs no coverage warning: {overview:?}"
    );
    assert!(!labels.contains(&"Failure"), "{overview:?}");
    assert!(!labels.contains(&"Needs action"), "{overview:?}");
    assert!(
        value(overview, "Open")
            .expect("navigation row")
            .contains("Prompts"),
        "{overview:?}"
    );
}

#[test]
fn v2_g04_partial() {
    let mut session = session_record();
    session.pending_status_known = false;
    let rows = vec![
        edit(1, 1, 0, Some(TURN)),
        check(2, "test", "passed", Some(TURN)),
    ];
    let (snapshot, panes) = panes_for(&session, rows.clone(), true);
    let overview = overview_rows(&snapshot, &panes);
    let warnings: Vec<_> = overview
        .iter()
        .filter(|row| row.label.contains("Coverage") || row.value.starts_with("Partial ·"))
        .collect();
    assert_eq!(
        warnings.len(),
        1,
        "one concise coverage warning expected: {overview:?}"
    );
    let warning = warnings[0];
    assert_eq!(warning.label, "Coverage");
    assert!(warning.value.contains("Partial"), "{}", warning.value);
    assert!(
        warning.value.contains("earlier observations omitted"),
        "{}",
        warning.value
    );
    assert!(
        warning.value.contains("pending request status unknown"),
        "{}",
        warning.value
    );
    assert!(!warning.value.contains("Loaded page"), "{}", warning.value);

    let mut complete_session = session_record();
    complete_session.pending_status_known = true;
    let (complete, complete_panes) = panes_for(&complete_session, rows, false);
    let complete_overview = overview_rows(&complete, &complete_panes);
    assert!(
        !complete_overview
            .iter()
            .any(|row| { row.label.contains("Coverage") || row.value.starts_with("Partial ·") }),
        "complete page must not carry a coverage warning: {complete_overview:?}"
    );

    let many_checks: Vec<_> = (0..40_u64)
        .map(|index| {
            check(
                index + 1,
                "test",
                if index == 0 { "failed" } else { "passed" },
                Some(TURN),
            )
        })
        .collect();
    let (truncated_collection, truncated_panes) = panes_for(&complete_session, many_checks, false);
    let truncated_overview = overview_rows(&truncated_collection, &truncated_panes);
    let collection_warnings: Vec<_> = truncated_overview
        .iter()
        .filter(|row| row.label.contains("Coverage") || row.value.starts_with("Partial ·"))
        .collect();
    assert_eq!(
        collection_warnings.len(),
        1,
        "collection limit keeps one warning: {truncated_overview:?}"
    );
    assert!(
        collection_warnings[0]
            .value
            .contains("retained records are incomplete"),
        "{:?}",
        collection_warnings[0]
    );
}

#[test]
fn v2_g04_details() {
    let mut session = session_record();
    session.task_title = Some("Implement payments retry".into());
    session.project_path = Some("/synthetic/payments-api".into());
    session.project_origin = Some(agenturm_ui::ProjectOrigin::NativeRecordedWorkspace);
    session.state = Some("failed".into());
    session.reason = Some("tool_error".into());
    session.updated_at_unix_ns = 5_000_000_000;
    session.reviewed = true;
    session.review_version = agenturm_ui::ReviewVersion {
        receipt_sequence: 9,
        retained_observations: 4,
    };
    session.parent_session_id = Some("parent-g04".into());
    session.relationship_kind = Some(agenturm_kernel::RelationshipKind::Delegated);
    session.history_identity = Some("history-g04".into());
    session.native_context = Some(Box::new(agenturm_ui::NativeSessionContext {
        recent_permission: Some("SECRET_NATIVE_PERMISSION_G04".into()),
        agent_name: Some("payments-worker".into()),
        agent_role: Some("worker".into()),
        agent_path: Some("/synthetic/agent".into()),
        model_provider: Some("synthetic-model".into()),
        last_activity: Some("Retrying checkout".into()),
    }));

    let mut spawn = observation(
        8,
        ObservationKind::WorkerSpawn(agenturm_kernel::WorkerSpawn {
            child_worker_id: "child-g04".into(),
        }),
        Some(TURN),
    );
    spawn.identity.operation_id = Some("spawn-op".into());
    let rows = vec![
        observation(
            1,
            ObservationKind::Message {
                role: "user".into(),
            },
            Some(TURN),
        ),
        edit(2, 2, 1, Some(TURN)),
        check(3, "cargo test", "passed", Some(TURN)),
        observation(
            4,
            ObservationKind::Usage {
                input_tokens: Some(10),
                output_tokens: Some(20),
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: Some(30),
            },
            Some(TURN),
        ),
        check(5, "cargo clippy", "failed", Some(TURN)),
        observation(
            6,
            ObservationKind::Diagnostic {
                code: "tool_error".into(),
                severity: "error".into(),
            },
            Some(TURN),
        ),
        lifecycle(7, "failed", Some("tool_error"), Some(TURN)),
        spawn,
    ];
    let (snapshot, panes) = panes_for(&session, rows, true);
    let overview = overview_rows(&snapshot, &panes);
    let details = details_rows(&snapshot, &panes);

    let expected = [
        ("Source", SOURCE),
        ("Session", SESSION),
        ("Worker", WORKER),
        ("Task title", "Implement payments retry"),
        ("Project", "/synthetic/payments-api"),
        ("Project source", "Native session workspace"),
        ("Agent name", "payments-worker"),
        ("Agent role", "worker"),
        ("Agent path", "/synthetic/agent"),
        ("Model provider", "synthetic-model"),
        ("Last recorded activity", "Retrying checkout"),
        ("Parent session", "parent-g04"),
        ("Recorded state", "failed"),
        ("Recorded reason", "tool_error"),
        ("Review state", "Reviewed for this record"),
        ("History identity", "history-g04"),
        ("Declared child workers on page", "1"),
    ];
    for (label, expected) in expected {
        assert_eq!(
            value(details, label),
            Some(expected),
            "{label}: {details:?}"
        );
    }
    assert!(
        value(details, "Relationship").is_some_and(|value| !value.is_empty()),
        "{details:?}"
    );
    assert!(
        value(details, "Review evidence").is_some_and(|value| value.contains("sequence 9")),
        "{details:?}"
    );
    assert!(
        value(details, "Collection")
            .is_some_and(|value| value.contains("earlier observations are available")),
        "{details:?}"
    );
    assert!(
        value(details, "Capture policy")
            .is_some_and(|value| value.contains("require a current grant")),
        "{details:?}"
    );
    assert!(
        value(details, "Latest observation").is_some_and(|value| !value.is_empty()),
        "{details:?}"
    );
    assert!(
        value(details, "Latest turn evidence")
            .is_some_and(|value| !value.is_empty() && value != "No turn evidence on this page"),
        "{details:?}"
    );
    assert!(
        value(details, "Latest action evidence").is_some_and(|value| !value.is_empty()),
        "{details:?}"
    );
    assert!(
        value(details, "Recorded turns on page").is_some_and(|value| value.contains('1')),
        "{details:?}"
    );
    assert!(
        value(details, "Checks")
            .is_some_and(|value| value.contains("2 checks · 1 failed")
                && value.contains("cargo clippy failed")),
        "{details:?}"
    );
    assert!(
        value(details, "File edits").is_some_and(
            |value| value.contains("1 edit record") && value.contains("+2 ~1 -0 moved 0")
        ),
        "{details:?}"
    );
    assert!(
        value(details, "Usage coverage").is_some_and(|value| value.contains("total 30")
            && value.contains("cache read unreported")
            && value.contains("unreported fields stay unknown")),
        "{details:?}"
    );
    assert!(
        value(details, "Diagnostics")
            .is_some_and(|value| value.starts_with("3 recorded failure signals")),
        "{details:?}"
    );
    assert!(
        details
            .iter()
            .any(|row| row.label == "Declared child worker"),
        "{details:?}"
    );

    let overview_labels: Vec<&str> = overview.iter().map(|row| row.label.as_str()).collect();
    for forbidden in [
        "Source",
        "Session",
        "Worker",
        "Task title",
        "Provider",
        "Project",
        "Project source",
        "Native context",
        "Parent session",
        "Relationship",
        "Recorded state",
        "Recorded reason",
        "Last recorded update",
        "Latest observation",
        "Latest turn evidence",
        "Review evidence",
        "Review state",
        "Snapshot",
        "History identity",
        "Pending requests",
        "Collection",
        "Capture policy",
        "Usage coverage",
        "Diagnostics",
        "Recorded turns on page",
        "File edits",
        "Declared child workers on page",
        "Declared child worker",
    ] {
        assert!(
            !overview_labels.contains(&forbidden),
            "overview should keep {forbidden} in Details: {overview:?}"
        );
    }
    assert!(
        !value(overview, "Checks").is_some_and(|value| value.contains("2 checks")),
        "raw check counts belong to Details: {overview:?}"
    );
    assert!(
        overview
            .iter()
            .chain(details.iter())
            .all(|row| !row.value.contains("SECRET_NATIVE_PERMISSION_G04")),
        "private native context stays gated: {details:?}"
    );
}

#[test]
fn v2_g04_stale() {
    let mut session = session_record();
    session.state = Some("completed".into());
    let rows = vec![
        check(1, "lint", "passed", Some(TURN)),
        edit(2, 1, 0, Some(TURN)),
        lifecycle(3, "completed", None, Some(TURN)),
    ];
    let (snapshot, panes) = panes_for(&session, rows, false);
    let overview = overview_rows(&snapshot, &panes);
    let checks = value(overview, "Checks").expect("checks row");
    assert!(checks.contains("Stale"), "{checks}");
    assert!(checks.contains("later"), "{checks}");
    assert!(checks.contains("not current verification"), "{checks}");
    assert!(
        !checks.to_ascii_lowercase().contains("passed"),
        "stale check must not be reported as passed/current: {checks}"
    );
    assert!(
        value(overview, "Reported edits").is_some_and(|value| value.contains("reported edit")),
        "{overview:?}"
    );

    let fresh_rows = vec![
        check(1, "lint", "passed", Some(TURN)),
        edit(2, 1, 0, Some(TURN)),
        check(3, "lint", "passed", Some(TURN)),
        lifecycle(4, "completed", None, Some(TURN)),
    ];
    let (fresh_snapshot, fresh_panes) = panes_for(&session, fresh_rows, false);
    let fresh_checks =
        value(overview_rows(&fresh_snapshot, &fresh_panes), "Checks").expect("fresh checks");
    assert!(fresh_checks.starts_with("Passed"), "{fresh_checks}");
    assert!(!fresh_checks.contains("Stale"), "{fresh_checks}");

    let failed_rows = vec![
        check(1, "lint", "failed", Some(TURN)),
        edit(2, 1, 0, Some(TURN)),
        lifecycle(3, "completed", None, Some(TURN)),
    ];
    let (failed_snapshot, failed_panes) = panes_for(&session, failed_rows, false);
    let failed_checks =
        value(overview_rows(&failed_snapshot, &failed_panes), "Checks").expect("failed checks");
    assert!(failed_checks.starts_with("Failed"), "{failed_checks}");
    assert!(!failed_checks.contains("Stale"), "{failed_checks}");
}

#[test]
fn v2_g04_failure() {
    let mut session = session_record();
    session.state = Some("completed".into());
    let rows = vec![
        check(1, "lint", "failed", Some(TURN)),
        lifecycle(2, "completed", None, Some(TURN)),
    ];
    let (snapshot, panes) = panes_for(&session, rows, false);
    let overview = overview_rows(&snapshot, &panes);
    let failure_index = overview
        .iter()
        .position(|row| row.label == "Failure")
        .unwrap_or_else(|| panic!("failure row must be on the first screen: {overview:?}"));
    assert_eq!(failure_index, 0, "{overview:?}");
    let failure = &overview[failure_index];
    assert!(
        failure.value.to_ascii_lowercase().contains("failed"),
        "{failure:?}"
    );
    assert!(failure.value.contains("lint"), "{failure:?}");
    let checks = value(overview, "Checks").expect("checks row");
    assert!(checks.starts_with("Failed"), "{checks}");
    assert!(checks.contains("lint"), "{checks}");
    let outcome = value(overview, "Outcome").expect("outcome row");
    assert!(
        outcome.contains("completed"),
        "agent completion stays separate from failed verification: {outcome}"
    );
    assert!(
        overview
            .iter()
            .all(|row| { !row.value.contains("No failures") && !row.value.contains("All clear") })
    );

    let passed_rows = vec![
        check(1, "lint", "passed", Some(TURN)),
        lifecycle(2, "completed", None, Some(TURN)),
    ];
    let (passed_snapshot, passed_panes) = panes_for(&session, passed_rows, false);
    let passed_overview = overview_rows(&passed_snapshot, &passed_panes);
    assert!(
        !passed_overview.iter().any(|row| row.label == "Failure"),
        "{passed_overview:?}"
    );
    assert!(
        value(passed_overview, "Checks").is_some_and(|value| value.starts_with("Passed")),
        "{passed_overview:?}"
    );

    let failed_turn_rows = vec![lifecycle(1, "failed", Some("tool_error"), Some(TURN))];
    let (turn_snapshot, turn_panes) = panes_for(&session, failed_turn_rows, false);
    let turn_failure =
        value(overview_rows(&turn_snapshot, &turn_panes), "Failure").expect("failed turn row");
    assert!(turn_failure.contains("Agent turn failed"), "{turn_failure}");
    assert!(turn_failure.contains("tool_error"), "{turn_failure}");

    let diagnostic_rows = vec![
        observation(
            1,
            ObservationKind::Diagnostic {
                code: "tool_error".into(),
                severity: "error".into(),
            },
            Some(TURN),
        ),
        lifecycle(2, "completed", None, Some(TURN)),
    ];
    let (diagnostic_snapshot, diagnostic_panes) = panes_for(&session, diagnostic_rows, false);
    let diagnostic = value(
        overview_rows(&diagnostic_snapshot, &diagnostic_panes),
        "Failure",
    )
    .expect("diagnostic error row");
    assert!(diagnostic.contains("Diagnostic error"), "{diagnostic}");
    assert!(diagnostic.contains("tool_error"), "{diagnostic}");
    assert!(
        value(
            overview_rows(&diagnostic_snapshot, &diagnostic_panes),
            "Outcome"
        )
        .is_some_and(|outcome| outcome.contains("no recorded check establishes verification")),
        "completion without checks must not read as verification"
    );
}
