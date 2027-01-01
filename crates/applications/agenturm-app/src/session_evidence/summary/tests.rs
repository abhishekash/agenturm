use super::*;
use crate::AgenturmApp;
use agenturm_kernel::native_review::NativeRequestKind;
use agenturm_kernel::{
    ExtensionId, FileChange, FileEdit, Harness, Observation, ObservationIdentity, ObservationKind,
    RawObservation, ReadSnapshot, RelationshipKind,
};
use agenturm_ui::{
    HomeEvidence, NativeSessionContext, RecordedSession, RequestEntry, RequestProof, ReviewVersion,
    WorkAnchor,
};

const SOURCE: &str = "harness.synthetic-e01";
const SESSION: &str = "same-session";
const TURN: &str = "same-turn";
const WORKER: &str = "same-worker";

fn source(value: &str) -> ExtensionId {
    ExtensionId::parse(value).unwrap()
}

fn session(source_name: &str) -> RecordedSession {
    RecordedSession {
        harness_id: source_name.into(),
        provider_display_name: None,
        session_id: SESSION.into(),
        worker_id: None,
        task_title: None,
        native_context: None,
        project_path: None,
        project_origin: None,
        updated_at_unix_ns: 10,
        snapshot_id: ReadSnapshot::from(1),
        state: None,
        reason: None,
        turn_id: Some(TURN.into()),
        worker_failures: Vec::new(),
        worker_failures_truncated: false,
        parent_session_id: None,
        relationship_kind: None,
        review_version: ReviewVersion {
            receipt_sequence: 7,
            retained_observations: 3,
        },
        reviewed: false,
        review_status_known: false,
        pending_status_known: true,
        history_identity: None,
        pending_requests: Vec::new(),
        home_evidence: HomeEvidence::default(),
    }
}

fn observation(source_name: &str, event_id: &str, at: u64, kind: ObservationKind) -> Observation {
    let mut identity = ObservationIdentity::session(SESSION);
    identity.worker_id = Some(WORKER.into());
    identity.turn_id = Some(TURN.into());
    if matches!(
        kind,
        ObservationKind::FileEdit(_) | ObservationKind::FileChange(_)
    ) {
        identity.operation_id = Some("same-operation".into());
    }
    Observation {
        harness_id: source(source_name),
        event_id: event_id.into(),
        revision: 0,
        identity,
        observed_at_unix_ns: at,
        kind,
    }
}

fn evidence(rows: &[Observation]) -> Vec<&Observation> {
    rows.iter().collect()
}

fn request(source_name: &str, event_id: &str, kind: Option<NativeRequestKind>) -> RequestEntry {
    RequestEntry {
        owner: WorkAnchor {
            source: source_name.into(),
            session: SESSION.into(),
            worker: Some(WORKER.into()),
            turn: Some(TURN.into()),
        },
        event_id: event_id.into(),
        revision: 2,
        timestamp: 20,
        reason: "approval".into(),
        kind,
        command: None,
        seen: false,
        proof: RequestProof {
            snapshot_id: ReadSnapshot::from(1),
            history_identity: None,
        },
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

fn raw(event_id: &str, at: u64, kind: ObservationKind) -> RawObservation {
    let mut identity = ObservationIdentity::session(SESSION);
    identity.worker_id = Some(WORKER.into());
    identity.turn_id = Some(TURN.into());
    if matches!(
        kind,
        ObservationKind::FileEdit(_) | ObservationKind::FileChange(_)
    ) {
        identity.operation_id = Some("same-operation".into());
    }
    RawObservation {
        event_id: event_id.into(),
        revision: 0,
        identity,
        observed_at_unix_ns: at,
        kind,
    }
}

#[test]
fn host_samples_contribute_no_action_outcome_evidence_or_serialized_fields() {
    use agenturm_kernel::{HostProcess, HostRuntime, HostSample, ObservationIdentity};
    const BOOT_ID: &str = "12345678-1234-1234-1234-123456789abc";
    const HOSTNAME: &str = "privacy-host";
    const CWD_BASENAME: &str = "privacy-project";
    let sample = HostSample {
        boot_id: BOOT_ID.into(),
        hostname: Some(HOSTNAME.into()),
        platform: None,
        clock_ticks_per_second: None,
        cpu: None,
        load_1m_milli: None,
        load_5m_milli: None,
        load_15m_milli: None,
        memory_total_bytes: None,
        memory_available_bytes: None,
        disk_free_bytes: None,
        disk_total_bytes: None,
        processes: vec![HostProcess {
            pid: 42,
            parent_pid: Some(1),
            start_ticks: 10,
            runtime: HostRuntime::Codex,
            state: None,
            resident_bytes: Some(4096),
            user_ticks: None,
            system_ticks: None,
            working_directory_name: Some(CWD_BASENAME.into()),
        }],
        processes_partial: false,
    };
    assert!(sample.is_valid());
    let host_session = session("host.privacy");
    let mut row = observation(
        "host.privacy",
        "host-sample-1",
        20,
        ObservationKind::HostSample(sample),
    );
    row.identity = ObservationIdentity::source();

    let summary = project_session_summary(&host_session, &evidence(&[row]), None, false);
    assert_eq!(summary.latest_action, SummaryValue::Unknown);
    assert_eq!(summary.outcome, SummaryValue::Unknown);
    assert!(summary.evidence_refs.is_empty());
    let serialized = serde_json::to_string(&summary).unwrap();
    for sensitive in [BOOT_ID, HOSTNAME, CWD_BASENAME, "host-sample-1"] {
        assert!(
            !serialized.contains(sensitive),
            "work summary leaked {sensitive}"
        );
    }
}

#[test]
fn v2_e01_unknown_missing_totals_checks_and_times_stay_unknown() {
    let mut session = session(SOURCE);
    session.pending_status_known = false;
    session.updated_at_unix_ns = 0;
    let rows = vec![
        observation(
            SOURCE,
            "lifecycle-event",
            0,
            ObservationKind::Lifecycle {
                state: "completed".into(),
                reason_code: None,
            },
        ),
        observation(
            SOURCE,
            "usage-event",
            0,
            ObservationKind::Usage {
                input_tokens: None,
                output_tokens: None,
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: None,
            },
        ),
    ];
    let summary = project_session_summary(&session, &evidence(&rows), None, false);

    // Missing checks are unknown, not an all-clear or an absent check.
    assert_eq!(summary.verification, SummaryValue::Unknown);
    // Missing totals stay unknown, and missing report rows are counted.
    let SummaryValue::Known(usage) = &summary.usage else {
        panic!("usage record must produce a usage summary");
    };
    assert_eq!(usage.token_records, 1);
    assert_eq!(usage.total_tokens.reported, 0);
    assert_eq!(usage.total_tokens.total, 1);
    assert_eq!(usage.total_tokens.value, SummaryValue::Unknown);
    assert_eq!(usage.input_tokens.value, SummaryValue::Unknown);
    // Recorded zero timestamps are unknown times on every fact.
    let SummaryValue::Known(action) = &summary.latest_action else {
        panic!("recorded lifecycle is a meaningful action");
    };
    assert_eq!(action.fact.observed_at_unix_ns, None);
    let SummaryValue::Known(outcome) = &summary.outcome else {
        panic!("recorded lifecycle is an outcome");
    };
    assert_eq!(outcome.state, OutcomeState::Completed);
    assert_eq!(outcome.fact.observed_at_unix_ns, None);
    assert_eq!(summary.source_session.updated_at_unix_ns, None);
    assert_eq!(summary.scope.snapshot_id, Some(ReadSnapshot::from(1)));
    assert_eq!(summary.task, SummaryValue::Unknown);
    assert_eq!(summary.source_session.recorded_state, SummaryValue::Unknown);
    assert_eq!(summary.source_session.relationship, SummaryValue::Absent);
    assert_eq!(summary.pending_request, SummaryValue::Unknown);
    assert_eq!(summary.reported_changes, SummaryValue::Absent);

    // Negative controls: known values are not forced into unknown.
    let mut known = session.clone();
    known.state = Some("completed".into());
    known.reason = Some("safe_reason".into());
    known.updated_at_unix_ns = 50;
    known.parent_session_id = Some("parent-session".into());
    known.relationship_kind = Some(RelationshipKind::Delegated);
    known.pending_status_known = true;
    let known_rows = vec![
        observation(
            SOURCE,
            "known-check",
            10,
            ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        ),
        observation(
            SOURCE,
            "known-usage",
            11,
            ObservationKind::Usage {
                input_tokens: Some(4),
                output_tokens: Some(2),
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: Some(6),
            },
        ),
    ];
    let known = project_session_summary(&known, &evidence(&known_rows), None, false);
    let SummaryValue::Known(verification) = &known.verification else {
        panic!("recorded passing check is known");
    };
    assert_eq!(verification.status, VerificationStatus::Passed);
    assert_eq!(verification.checks_total, SummaryValue::Known(1));
    assert_eq!(known.source_session.updated_at_unix_ns, Some(50));
    assert_eq!(known.pending_request, SummaryValue::Absent);
    let SummaryValue::Known(usage) = &known.usage else {
        panic!("known usage");
    };
    assert_eq!(usage.total_tokens.value, SummaryValue::Known(6));
    assert_eq!(usage.input_tokens.value, SummaryValue::Known(4));
    assert_eq!(usage.cache_read_tokens.value, SummaryValue::Unknown);
    assert_eq!(usage.cache_read_tokens.reported, 0);

    // Additive contract fields default without erasing the required scope.
    let minimal: WorkSummary = serde_json::from_value(serde_json::json!({
        "scope": {
            "source_session": {
                "source_id": SOURCE,
                "session_id": SESSION
            }
        },
        "source_session": {
            "recorded_state": {"state": "unknown"},
            "relationship": {"state": "absent"}
        },
        "evidence_coverage": {
            "state": "complete",
            "page_truncated": false,
            "collection_truncated": false
        }
    }))
    .unwrap();
    assert_eq!(minimal.contract_version, WORK_SUMMARY_CONTRACT_VERSION);
    assert_eq!(minimal.task, SummaryValue::Unknown);
    assert_eq!(minimal.pending_request, SummaryValue::Unknown);
    assert_eq!(minimal.usage, SummaryValue::Unknown);
    assert!(minimal.evidence_refs.is_empty());
    assert_eq!(minimal.scope.source_session.source_id.as_str(), SOURCE);

    // Every missing/withheld/partial/not-applicable state stays distinct on
    // the wire as well as in memory.
    for (value, expected) in [
        (SummaryValue::<u64>::Unknown, "unknown"),
        (SummaryValue::<u64>::Absent, "absent"),
        (SummaryValue::<u64>::Withheld, "withheld"),
        (SummaryValue::<u64>::NotApplicable, "not_applicable"),
        (SummaryValue::<u64>::Partial(7), "partial"),
    ] {
        let encoded = serde_json::to_value(&value).unwrap();
        assert_eq!(encoded["state"], expected);
        if expected == "partial" {
            assert_eq!(encoded["value"], 7);
        } else {
            assert!(encoded.get("value").is_none());
        }
    }
}

#[test]
fn v2_e01_restricted_no_private_prompt_or_command_appears_in_summary() {
    let mut session = session(SOURCE);
    session.native_context = Some(Box::new(NativeSessionContext {
        recent_permission: Some("SECRET_NATIVE_PERMISSION_PROMPT".into()),
        agent_name: Some("SECRET_AGENT_NAME".into()),
        agent_role: Some("SECRET_AGENT_ROLE".into()),
        agent_path: Some("SECRET_AGENT_PATH".into()),
        model_provider: Some("SECRET_MODEL_PROVIDER".into()),
        last_activity: Some("SECRET_LAST_ACTIVITY".into()),
    }));
    let mut pending = request(SOURCE, "request-event", Some(NativeRequestKind::Approval));
    pending.reason = "SECRET_REQUEST_REASON".into();
    pending.command = Some("cargo test --secret-command-token".into());
    session.pending_requests.push(pending);
    let rows = vec![
        observation(
            SOURCE,
            "check-event",
            12,
            ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        ),
        observation(
            SOURCE,
            "tool-event",
            13,
            ObservationKind::Tool {
                category: "shell".into(),
                result: "succeeded".into(),
                operation: None,
            },
        ),
    ];
    let task = TaskContext {
        task_id: 7,
        revision: 2,
        title: Some("Fix login validation".into()),
        completed: false,
        archived: false,
        updated_at_unix_ns: Some(9),
        anchor: Some(SummaryAnchor {
            source_session: SourceSessionKey {
                source_id: source(SOURCE),
                session_id: SESSION.into(),
            },
            turn_worker: Some(TurnWorkerKey {
                worker_id: Some(WORKER.into()),
                turn_id: Some(TURN.into()),
            }),
        }),
    };
    let summary = project_session_summary(&session, &evidence(&rows), Some(&task), false);
    let json = serde_json::to_string(&summary).unwrap();

    for secret in [
        "SECRET_NATIVE_PERMISSION_PROMPT",
        "SECRET_AGENT_NAME",
        "SECRET_AGENT_ROLE",
        "SECRET_AGENT_PATH",
        "SECRET_MODEL_PROVIDER",
        "SECRET_LAST_ACTIVITY",
        "SECRET_REQUEST_REASON",
        "secret-command-token",
    ] {
        assert!(!json.contains(secret), "summary leaked {secret}: {json}");
    }
    // Positive controls keep the assertion non-vacuous: safe metadata and
    // the neutral pending request fact survive without its command field.
    let SummaryValue::Known(summary_task) = &summary.task else {
        panic!("operator task must be preserved");
    };
    assert_eq!(summary_task.title.as_deref(), Some("Fix login validation"));
    assert_eq!(
        summary_task
            .reference
            .as_ref()
            .map(|r| (r.task_id, r.revision)),
        Some((7, 2))
    );
    let SummaryValue::Known(pending) = &summary.pending_request else {
        panic!("recorded pending request must be summarized");
    };
    assert_eq!(pending.kind, Some(NativeRequestKind::Approval));
    assert_eq!(pending.reason, PendingRequestReason::Approval);
    assert_eq!(pending.fact.event_id, "request-event");
    assert_eq!(pending.fact.revision, 2);
    assert_eq!(pending.fact.observed_at_unix_ns, Some(20));
    assert!(!json.contains("\"command\":"));
    let pending_json = serde_json::to_value(&summary.pending_request).unwrap();
    let pending_value = pending_json.get("value").unwrap_or(&pending_json);
    assert!(pending_value.get("command").is_none());
    let SummaryValue::Known(action) = &summary.latest_action else {
        panic!("safe tool action must be summarized");
    };
    assert_eq!(action.kind, WorkActionKind::Command);
    assert_eq!(action.result, ActionResult::Succeeded);
    let SummaryValue::Known(verification) = &summary.verification else {
        panic!("safe check must be summarized");
    };
    assert_eq!(verification.status, VerificationStatus::Passed);
}

#[test]
fn v2_e01_scope_duplicate_ids_across_sources_never_merge() {
    let first_id = "harness.alpha-synthetic-e01";
    let second_id = "harness.beta-synthetic-e01";
    let first_rows = vec![
        raw(
            "shared-check",
            10,
            ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        ),
        raw(
            "shared-edit",
            11,
            ObservationKind::FileEdit(FileEdit {
                added: 1,
                ..FileEdit::default()
            }),
        ),
        raw(
            "shared-end",
            12,
            ObservationKind::Lifecycle {
                state: "completed".into(),
                reason_code: None,
            },
        ),
    ];
    let second_rows = vec![
        raw(
            "shared-check",
            10,
            ObservationKind::Check {
                category: "test".into(),
                result: "failed".into(),
            },
        ),
        raw(
            "shared-edit",
            11,
            ObservationKind::FileEdit(FileEdit {
                updated: 2,
                ..FileEdit::default()
            }),
        ),
        raw(
            "shared-end",
            12,
            ObservationKind::Lifecycle {
                state: "failed".into(),
                reason_code: None,
            },
        ),
    ];
    let mut app = AgenturmApp::empty_composition();
    app.register_harness(source(first_id), SyntheticHarness { rows: first_rows })
        .unwrap();
    app.register_harness(source(second_id), SyntheticHarness { rows: second_rows })
        .unwrap();
    let snapshot = app.refresh();
    assert_eq!(snapshot.failures, vec![]);
    assert_eq!(snapshot.observations.len(), 6);
    let all_evidence: Vec<&Observation> = snapshot.observations.iter().collect();

    let mut first_session = session(first_id);
    first_session.worker_id = Some(WORKER.into());
    let mut second_session = session(second_id);
    second_session.worker_id = Some(WORKER.into());
    let first = project_session_summary(&first_session, &all_evidence, None, false);
    let second = project_session_summary(&second_session, &all_evidence, None, false);

    assert_eq!(first.scope.source_session.source_id.as_str(), first_id);
    assert_eq!(second.scope.source_session.source_id.as_str(), second_id);
    assert_eq!(first.scope.source_session.session_id, SESSION);
    assert_eq!(second.scope.source_session.session_id, SESSION);

    let SummaryValue::Known(first_verification) = &first.verification else {
        panic!("first source verification");
    };
    let SummaryValue::Known(second_verification) = &second.verification else {
        panic!("second source verification");
    };
    // The first source check at t10 precedes its edit at t11, so completion
    // and the reported pass remain separate from stale verification.
    assert_eq!(first_verification.status, VerificationStatus::Stale);
    assert_eq!(second_verification.status, VerificationStatus::Failed);

    let SummaryValue::Known(first_changes) = &first.reported_changes else {
        panic!("first source changes");
    };
    let SummaryValue::Known(second_changes) = &second.reported_changes else {
        panic!("second source changes");
    };
    assert_eq!(first_changes.added, SummaryValue::Known(1));
    assert_eq!(first_changes.updated, SummaryValue::Known(0));
    assert_eq!(second_changes.added, SummaryValue::Known(0));
    assert_eq!(second_changes.updated, SummaryValue::Known(2));

    let SummaryValue::Known(first_outcome) = &first.outcome else {
        panic!("first source outcome");
    };
    let SummaryValue::Known(second_outcome) = &second.outcome else {
        panic!("second source outcome");
    };
    assert_eq!(first_outcome.state, OutcomeState::Completed);
    assert_eq!(second_outcome.state, OutcomeState::Failed);
    assert_eq!(first_outcome.fact.event_id, "shared-end");
    assert_eq!(second_outcome.fact.event_id, "shared-end");
    assert_ne!(first_outcome.fact, second_outcome.fact);

    for fact in &first.evidence_refs {
        assert_eq!(fact.source_id.as_str(), first_id);
        assert_ne!(fact.source_id.as_str(), second_id);
    }
    for fact in &second.evidence_refs {
        assert_eq!(fact.source_id.as_str(), second_id);
        assert_ne!(fact.source_id.as_str(), first_id);
    }
    assert!(!first.evidence_refs.is_empty());
    assert!(!second.evidence_refs.is_empty());
}

#[test]
fn v2_e01_synthetic_configured_provider_uses_normal_registration_without_provider_branch() {
    let unfamiliar = "harness.zeta-unfamiliar-e01";
    let mut app = AgenturmApp::empty_composition();
    assert!(app.refresh().observations.is_empty());
    app.register_harness(
        source(unfamiliar),
        SyntheticHarness {
            rows: vec![
                raw(
                    "synthetic-check",
                    20,
                    ObservationKind::Check {
                        category: "lint".into(),
                        result: "passed".into(),
                    },
                ),
                raw(
                    "synthetic-change",
                    21,
                    ObservationKind::FileChange(FileChange {
                        files: 2,
                        digest: "a".repeat(64),
                    }),
                ),
                raw(
                    "synthetic-end",
                    22,
                    ObservationKind::Lifecycle {
                        state: "completed".into(),
                        reason_code: None,
                    },
                ),
            ],
        },
    )
    .expect("unfamiliar synthetic provider registers through the ordinary path");
    // Duplicate registration still fails through the same registry contract.
    assert!(
        app.register_harness(source(unfamiliar), SyntheticHarness { rows: Vec::new() })
            .is_err()
    );
    let snapshot = app.refresh();
    assert!(snapshot.failures.is_empty());
    assert_eq!(snapshot.observations.len(), 3);
    assert!(
        snapshot
            .observations
            .iter()
            .all(|row| row.harness_id.as_str() == unfamiliar)
    );

    let mut synthetic = session(unfamiliar);
    synthetic.worker_id = Some(WORKER.into());
    let summary =
        project_session_summary(&synthetic, &evidence(&snapshot.observations), None, false);
    assert_eq!(summary.scope.source_session.source_id.as_str(), unfamiliar);
    let SummaryValue::Known(action) = &summary.latest_action else {
        panic!("synthetic action must be summarized");
    };
    assert_eq!(action.fact.source_id.as_str(), unfamiliar);
    let SummaryValue::Known(verification) = &summary.verification else {
        panic!("synthetic check must be summarized");
    };
    // The synthetic check precedes the synthetic change, so the check is not
    // current verification for that later change.
    assert_eq!(verification.status, VerificationStatus::Stale);
    let SummaryValue::Known(changes) = &summary.reported_changes else {
        panic!("synthetic reported change must be summarized");
    };
    assert_eq!(changes.reported_targets, SummaryValue::Known(2));
    assert_eq!(changes.added, SummaryValue::Unknown);
    let SummaryValue::Known(outcome) = &summary.outcome else {
        panic!("synthetic outcome must be summarized");
    };
    assert_eq!(outcome.state, OutcomeState::Completed);
    let json = serde_json::to_string(&summary).unwrap();
    assert!(json.contains(unfamiliar));
    assert!(!json.contains("Codex"));
    assert!(!json.contains("Claude"));
}

#[test]
fn v2_e01_coverage_partial_evidence_labels_and_bounds_are_retained() {
    let mut session_record = session(SOURCE);
    session_record.pending_status_known = false;
    let mut rows = Vec::new();
    for index in 0..39_u64 {
        rows.push(observation(
            SOURCE,
            &format!("check-{index:02}"),
            index + 1,
            ObservationKind::Check {
                category: "test".into(),
                result: if index == 0 { "failed" } else { "passed" }.into(),
            },
        ));
    }
    rows.push(observation(
        SOURCE,
        "check-latest",
        100,
        ObservationKind::Check {
            category: "test".into(),
            result: "passed".into(),
        },
    ));
    rows.push(observation(
        SOURCE,
        "edit-event",
        50,
        ObservationKind::FileEdit(FileEdit {
            added: 2,
            updated: 1,
            ..FileEdit::default()
        }),
    ));
    rows.push(observation(
        SOURCE,
        "change-event",
        60,
        ObservationKind::FileChange(FileChange {
            files: 2,
            digest: "b".repeat(64),
        }),
    ));
    rows.push(observation(
        SOURCE,
        "usage-event",
        70,
        ObservationKind::Usage {
            input_tokens: Some(10),
            output_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            total_tokens: None,
        },
    ));
    rows.push(observation(
        SOURCE,
        "end-event",
        110,
        ObservationKind::Lifecycle {
            state: "completed".into(),
            reason_code: None,
        },
    ));
    let task = TaskContext {
        task_id: 9,
        revision: 1,
        title: Some("x".repeat(1_000)),
        completed: false,
        archived: false,
        updated_at_unix_ns: None,
        anchor: None,
    };
    let summary = project_session_summary(&session_record, &evidence(&rows), Some(&task), true);

    assert_eq!(summary.evidence_coverage.state, CoverageState::Partial);
    assert!(summary.evidence_coverage.page_truncated);
    assert!(summary.evidence_coverage.collection_truncated);
    assert!(
        summary
            .evidence_coverage
            .has_reason(CoverageReason::EarlierObservationsOmitted)
    );
    assert!(
        summary
            .evidence_coverage
            .has_reason(CoverageReason::CollectionLimitReached)
    );
    assert!(
        summary
            .evidence_coverage
            .has_reason(CoverageReason::PendingStatusUnknown)
    );
    assert_eq!(summary.evidence_coverage.retained_observations, Some(3));
    assert_eq!(summary.evidence_coverage.receipt_sequence, Some(7));
    assert_eq!(
        summary.evidence_coverage.snapshot_id,
        Some(ReadSnapshot::from(1))
    );

    let SummaryValue::Known(task) = &summary.task else {
        panic!("bounded task remains known");
    };
    let title = task.title.as_deref().unwrap();
    assert!(title.len() <= MAX_WORK_TASK_TITLE_BYTES, "{title:?}");
    assert!(title.starts_with("xxxx"));

    let SummaryValue::Partial(changes) = &summary.reported_changes else {
        panic!("partial changes keep their partial label");
    };
    assert_eq!(changes.records_total, SummaryValue::Unknown);
    assert_eq!(changes.added, SummaryValue::Partial(2));
    assert_eq!(changes.updated, SummaryValue::Partial(1));
    assert_eq!(changes.reported_targets, SummaryValue::Partial(2));
    assert_eq!(changes.records.len(), 2);

    let SummaryValue::Partial(verification) = &summary.verification else {
        panic!("partial verification keeps its partial label");
    };
    assert_eq!(verification.status, VerificationStatus::Passed);
    assert_eq!(verification.checks_total, SummaryValue::Unknown);
    assert_eq!(verification.failed_checks, SummaryValue::Unknown);
    assert_eq!(verification.checks.len(), MAX_WORK_SUMMARY_CHECKS);
    assert!(verification.checks_truncated);

    let SummaryValue::Partial(usage) = &summary.usage else {
        panic!("partial usage keeps its partial label");
    };
    assert_eq!(usage.input_tokens.value, SummaryValue::Partial(10));
    assert_eq!(usage.output_tokens.value, SummaryValue::Unknown);
    assert_eq!(usage.total_tokens.value, SummaryValue::Unknown);

    let SummaryValue::Known(turn_worker) = &summary.turn_worker else {
        panic!("recorded turn evidence is known");
    };
    assert_eq!(turn_worker.recorded_turns, SummaryValue::Partial(1));

    // Negative control: a complete loaded page has complete coverage and
    // exact totals, so partial labels are not applied unconditionally.
    let mut complete_session = session(SOURCE);
    complete_session.pending_status_known = true;
    let complete_rows = vec![
        observation(
            SOURCE,
            "complete-check",
            30,
            ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        ),
        observation(
            SOURCE,
            "complete-edit",
            20,
            ObservationKind::FileEdit(FileEdit {
                added: 1,
                ..FileEdit::default()
            }),
        ),
    ];
    let complete =
        project_session_summary(&complete_session, &evidence(&complete_rows), None, false);
    assert_eq!(complete.evidence_coverage.state, CoverageState::Complete);
    assert!(!complete.evidence_coverage.collection_truncated);
    let SummaryValue::Known(verification) = &complete.verification else {
        panic!("complete verification");
    };
    assert_eq!(verification.checks_total, SummaryValue::Known(1));
    assert_eq!(verification.failed_checks, SummaryValue::Known(0));
    let SummaryValue::Known(changes) = &complete.reported_changes else {
        panic!("complete changes");
    };
    assert_eq!(changes.records_total, SummaryValue::Known(1));
    assert_eq!(changes.added, SummaryValue::Known(1));
}
