#![cfg(any(target_os = "linux", target_os = "macos"))]

#[allow(dead_code)]
#[path = "support/macos_fixtures.rs"]
mod macos_fixtures;
#[allow(dead_code)]
#[path = "support/prompt_fixtures.rs"]
mod prompt_fixtures;
#[allow(dead_code)]
#[path = "support/prompt_pty.rs"]
mod prompt_pty;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[test]
fn failure_investigation_includes_only_reported_log_errors_with_exact_scope() {
    use agenturm_kernel::telemetry_summary::{OtlpActivityLog, OtlpErrorLog};
    use agenturm_kernel::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationStore,
    };
    use agenturm_store::Store;

    let scratch = Scratch::new();
    let db = scratch.0.join("logs.sqlite");
    let db_arg = db.to_str().unwrap();
    let mut store = Store::open(&db).unwrap();
    let source = ExtensionId::parse("otlp.logs").unwrap();
    let row = |identity, event_id, time, kind| Observation {
        harness_id: source.clone(),
        event_id,
        revision: 0,
        identity,
        observed_at_unix_ns: time,
        kind,
    };
    let error = |severity_number, time| {
        ObservationKind::OtlpErrorLog(OtlpErrorLog {
            severity_number,
            source_time_unix_ns: Some(time),
            observed_time_unix_ns: None,
            trace_id: Some("aa".repeat(16)),
            span_id: Some("bb".repeat(8)),
            target_source_id: None,
        })
    };
    let activity = |reported_error| {
        ObservationKind::OtlpActivityLog(OtlpActivityLog {
            reported_error,
            target_source_id: None,
            usage: None,
            cost: None,
        })
    };
    ObservationStore::commit(
        &mut store,
        source.as_str(),
        None,
        "one",
        &[
            row(
                ObservationIdentity::source(),
                format!("otlp-error-log:{}", "1".repeat(64)),
                10,
                error(24, 10),
            ),
            row(
                ObservationIdentity::session("recorded-session"),
                format!("otlp-error-log:{}", "2".repeat(64)),
                20,
                error(17, 20),
            ),
            row(
                ObservationIdentity::session("recorded-session"),
                format!("otlp-log:{}", "3".repeat(64)),
                30,
                activity(true),
            ),
            row(
                ObservationIdentity::session("recorded-session"),
                format!("otlp-log:{}", "4".repeat(64)),
                40,
                activity(false),
            ),
        ],
    )
    .unwrap();
    let search = |flags: &[&str]| {
        let mut args = vec!["investigate", "failures", "--db", db_arg];
        args.extend_from_slice(flags);
        run(&args)
    };
    let all = records(search(&["--kind", "log"]));
    assert_eq!(all.len(), 4);
    assert_eq!(all[0]["reported_result"], "error");
    assert_eq!(all[1]["severity_number"], 17);
    assert_eq!(all[1]["trace_id"], "aa".repeat(16));
    assert_eq!(all[2]["reported_result"], "fatal");
    assert_eq!(all[2]["identity"]["scope"], "source");
    assert_eq!(all[3]["matched"], 3);
    for item in &all[..3] {
        assert_eq!(item["kind"], "log");
        assert!(item.get("source_reference").is_none());
        assert!(item.get("body").is_none());
        assert!(item.get("severity_text").is_none());
    }
    let scoped = records(search(&["--session-id", "recorded-session"]));
    assert_eq!(scoped.last().unwrap()["matched"], 2);
    let other = records(search(&["--kind", "trace"]));
    assert_eq!(other.len(), 1);
    assert_eq!(other[0]["matched"], 0);
    let first = records(search(&["--limit", "1"]));
    assert_eq!(first.len(), 2);
    assert_eq!(first[0]["position"]["observed_at_unix_ns"], 30);
    assert_eq!(first[1]["matched"], 1);
    assert_eq!(first[1]["scope_exhausted"], false);
    let cursor = first[1]["next_cursor"].as_str().unwrap();
    denied(
        search(&["--kind", "log", "--cursor", cursor]),
        "another query",
    );
    let next = records(search(&["--limit", "1", "--cursor", cursor]));
    assert_eq!(next[0]["kind"], "log");
    assert_eq!(next[0]["position"]["observed_at_unix_ns"], 20);
    assert_eq!(next[1]["matched"], 1);
}

#[test]
fn failure_candidates_page_retained_metadata_at_one_snapshot() {
    use agenturm_kernel::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationStore,
        TraceSpan, TraceStatus,
    };
    use agenturm_store::Store;

    let scratch = Scratch::new();
    let db = scratch.0.join("history.sqlite");
    let db_arg = db.to_str().unwrap();
    let mut store = Store::open(&db).unwrap();
    let session_id = "s".repeat(512);
    let lifecycle = |state: &str| ObservationKind::Lifecycle {
        state: state.into(),
        reason_code: None,
    };
    let row = |source: &str, event: &str, timestamp, kind| Observation {
        harness_id: ExtensionId::parse(source).unwrap(),
        event_id: event.into(),
        revision: 0,
        identity: ObservationIdentity::session(session_id.as_str()),
        observed_at_unix_ns: timestamp,
        kind,
    };
    let trace = |status, span_byte: &str| {
        let span_id = span_byte.repeat(8);
        let trace_id = "aa".repeat(16);
        row(
            "otlp.fixture",
            &format!("otlp:{trace_id}:{span_id}"),
            4,
            ObservationKind::TraceSpan(TraceSpan {
                trace_id,
                span_id,
                parent_span_id: None,
                target_source_id: None,
                target_operation_id: None,
                started_at_unix_ns: 3,
                status,
            }),
        )
    };
    ObservationStore::commit(
        &mut store,
        "harness.fixture",
        None,
        "cursor-one",
        &[
            row("harness.fixture", "failed", 2, lifecycle("failed")),
            row(
                "harness.fixture",
                "interrupted",
                8,
                lifecycle("interrupted"),
            ),
            row(
                "harness.fixture",
                "passed-check",
                7,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            ),
        ],
    )
    .unwrap();
    ObservationStore::commit(
        &mut store,
        "otlp.fixture",
        None,
        "cursor-two",
        &[
            trace(TraceStatus::Error, "bb"),
            trace(TraceStatus::Unset, "cc"),
        ],
    )
    .unwrap();
    let search = |flags: &[&str]| {
        let mut args = vec!["investigate", "failures", "--db", db_arg];
        args.extend_from_slice(flags);
        run(&args)
    };
    let first = records(search(&["--limit", "2"]));
    assert_eq!(first.len(), 3, "non-failures no longer consume slots");
    assert_eq!(first[0]["kind"], "lifecycle");
    assert_eq!(first[0]["reported_result"], "interrupted");
    assert_eq!(first[1]["kind"], "trace");
    assert_eq!(first[1]["reported_result"], "error");
    assert_eq!(first[1]["span_id"], "bb".repeat(8));
    assert!(first[1].get("source_reference").is_none());
    assert_eq!(first[2]["observations_examined"], 2);
    assert_eq!(first[2]["matched"], 2);
    assert_eq!(first[2]["read_mode"], "projected");
    assert_eq!(first[2]["scope_exhausted"], false);
    let first_cursor = first[2]["next_cursor"].as_str().unwrap();
    let mut obsolete: Value = serde_json::from_str(first_cursor).unwrap();
    obsolete["version"] = json!(1);
    obsolete.as_object_mut().unwrap().remove("mode");
    denied(
        search(&["--cursor", &obsolete.to_string()]),
        "Restart the search without --cursor",
    );
    denied(
        search(&["--limit", "2", "--kind", "trace", "--cursor", first_cursor]),
        "another query",
    );
    ObservationStore::commit(
        &mut store,
        "harness.fixture",
        Some("cursor-one"),
        "cursor-three",
        &[row(
            "harness.fixture",
            "late-insertion",
            3,
            lifecycle("failed"),
        )],
    )
    .unwrap();
    let next = records(search(&["--limit", "2", "--cursor", first_cursor]));
    assert_eq!(next.len(), 2);
    assert_eq!(next[0]["position"]["event_id"], "failed");
    assert_eq!(next[1]["scope_exhausted"], true);
    assert_eq!(next[1]["snapshot_id"], first[2]["snapshot_id"]);
    let filtered = records(search(&[
        "--source-id",
        "harness.fixture",
        "--session-id",
        &session_id,
        "--kind",
        "lifecycle",
    ]));
    assert_eq!(filtered.len(), 4);
    assert_eq!(filtered[0]["position"]["event_id"], "interrupted");
    assert_eq!(filtered[1]["position"]["event_id"], "late-insertion");
    assert_eq!(filtered[2]["position"]["event_id"], "failed");
    assert!(
        filtered[..3]
            .iter()
            .all(|candidate| candidate["source_id"] == "harness.fixture")
    );
    denied(
        search(&["--kind", "eval"]),
        "Invalid failure candidate kind",
    );
    assert!(!scratch.0.join("history.sqlite.workspace.sqlite").exists());
}

#[test]
fn failure_projection_uses_pinned_current_revisions_in_legacy_and_compact_archives() {
    use agenturm_kernel::retained_history::{FailureKind, FindingProjection};
    use agenturm_kernel::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationQuery,
        ObservationStore,
    };
    use agenturm_store::{CompactStore, ObservationBatch, Store};

    let scratch = Scratch::new();
    for (name, compact) in [("legacy.sqlite", false), ("compact.sqlite", true)] {
        let db = scratch.0.join(name);
        let mut legacy_writer = (!compact).then(|| Store::open_collector(&db).unwrap());
        let mut compact_writer = compact.then(|| CompactStore::create_fresh_v4(&db).unwrap());
        let source = ExtensionId::parse("harness.fixture").unwrap();
        let event = |id: &str, timestamp, worker: &str, result: &str| {
            let mut identity = ObservationIdentity::session("session");
            identity.turn_id = Some("shared-turn".into());
            identity.worker_id = Some(worker.into());
            identity.operation_id = Some(id.into());
            Observation {
                harness_id: source.clone(),
                event_id: id.into(),
                revision: 0,
                identity,
                observed_at_unix_ns: timestamp,
                kind: ObservationKind::Tool {
                    category: "shell".into(),
                    result: result.into(),
                    operation: None,
                },
            }
        };
        let mut commit = |previous, next, observations: &[Observation]| {
            if let Some(writer) = &mut compact_writer {
                let batch = ObservationBatch::from_observations(
                    source.as_str(),
                    previous,
                    next,
                    observations,
                )
                .unwrap();
                writer.admit_batch(&batch).unwrap();
            } else {
                ObservationStore::commit(
                    legacy_writer.as_mut().unwrap(),
                    source.as_str(),
                    previous,
                    next,
                    observations,
                )
                .unwrap();
            }
        };
        let mut batch = vec![
            event("failure-one", 9, "worker-a", "failed"),
            event("corrected", 8, "worker-a", "failed"),
            event("failure-two", 7, "worker-a", "failed"),
            event("separate-passing-retry", 10, "worker-a", "succeeded"),
            event("moved", 6, "worker-a", "failed"),
            event("sibling", 11, "worker-b", "failed"),
        ];
        batch.extend(
            (0..510).map(|i| event(&format!("routine-{i:03}"), 100 + i, "worker-a", "succeeded")),
        );
        commit(None, "initial", &batch);
        let reader = Store::open_read_only(&db).unwrap();
        let query = ObservationQuery {
            harness_id: Some(source.as_str().into()),
            session_id: Some("session".into()),
            ..ObservationQuery::latest(1)
        };
        let projection = FindingProjection::Failures(Some(FailureKind::Tool));
        let read = |query: &ObservationQuery, worker: &str| {
            reader.query_retained_findings(
                query,
                projection,
                Some("shared-turn"),
                Some(Some(worker)),
            )
        };
        assert!(
            reader
                .query_retained_findings(&query, projection, None, Some(Some("worker-a")))
                .is_err()
        );
        let first = read(&query, "worker-a").unwrap();
        assert_eq!(first.observations[0].event_id, "failure-one", "{name}");
        let pinned = ObservationQuery {
            before: first.older_position(),
            snapshot_id: Some(first.snapshot_id),
            ..query.clone()
        };
        assert!(pinned.before.is_some());
        assert!(read(&pinned, "worker-b").is_err());
        assert!(
            reader
                .query_retained_findings(
                    &pinned,
                    FindingProjection::Failures(Some(FailureKind::Check)),
                    Some("shared-turn"),
                    Some(Some("worker-a")),
                )
                .is_err()
        );

        let revision = |event_id, time, worker, result| Observation {
            revision: 1,
            ..event(event_id, time, worker, result)
        };
        commit(
            Some("initial"),
            "corrected",
            &[
                revision("corrected", 900, "worker-a", "succeeded"),
                revision("moved", 800, "worker-b", "failed"),
                event("appended-behind-cursor", 5, "worker-a", "failed"),
            ],
        );
        let ids = |page: agenturm_kernel::ObservationPage| {
            page.observations
                .into_iter()
                .map(|row| row.event_id)
                .collect::<Vec<_>>()
        };
        let continuing = ObservationQuery {
            limit: 5,
            ..pinned.clone()
        };
        assert_eq!(
            ids(read(&continuing, "worker-a").unwrap()),
            ["moved", "failure-two", "corrected"],
            "{name}"
        );
        let latest = ObservationQuery { limit: 5, ..query };
        assert_eq!(
            ids(read(&latest, "worker-a").unwrap()),
            ["appended-behind-cursor", "failure-two", "failure-one"],
            "{name}"
        );
        assert_eq!(
            ids(read(&latest, "worker-b").unwrap()),
            ["sibling", "moved"],
            "{name}"
        );

        let output = records(run(&[
            "investigate",
            "failures",
            "--db",
            db.to_str().unwrap(),
            "--limit",
            "2",
        ]));
        assert_eq!(output[0]["position"]["event_id"], "moved");
        assert_eq!(output[1]["position"]["event_id"], "sibling");
        assert_eq!(output[2]["read_mode"], "projected");
        let token = output[2]["next_cursor"].as_str().unwrap();
        let second = records(run(&[
            "investigate",
            "failures",
            "--db",
            db.to_str().unwrap(),
            "--cursor",
            token,
        ]));
        assert_eq!(second.len(), 4);
        assert_eq!(second[0]["position"]["event_id"], "failure-one");
        assert_eq!(second[1]["position"]["event_id"], "failure-two");
        assert_eq!(second[2]["position"]["event_id"], "appended-behind-cursor");
        assert_eq!(second[3]["scope_exhausted"], true);
        assert_eq!(second[3]["snapshot_id"], output[2]["snapshot_id"]);

        if let Some(writer) = &mut legacy_writer {
            writer.prune_observations_before(6).unwrap();
            assert!(matches!(
                read(&pinned, "worker-a"),
                Err(agenturm_store::StoreError::ExpiredHistorySnapshot { .. })
            ));
        }
    }
}

#[test]
fn failure_projection_fences_late_retirements_and_pages_host_diagnostics() {
    use agenturm_kernel::retained_history::FindingProjection;
    use agenturm_kernel::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationQuery,
        ObservationStore,
    };
    use agenturm_store::{CompactStore, ObservationBatch, RollupCalendar, Store, StoreError};

    let scratch = Scratch::new();
    for version in [0, 3, 4] {
        let db = scratch.0.join(format!("history-{version}.sqlite"));
        let mut legacy = (version == 0).then(|| Store::open_collector(&db).unwrap());
        let mut compact = match version {
            3 => Some(CompactStore::create_fresh_v3(&db).unwrap()),
            4 => Some(CompactStore::create_fresh_v4(&db).unwrap()),
            _ => None,
        };
        if let Some(writer) = &mut compact {
            writer
                .enable_unadvertised_rollup_lifecycle_for_test()
                .unwrap();
            writer
                .configure_rollup_calendar(&RollupCalendar::utc())
                .unwrap();
            writer.prune_observations_before(50).unwrap();
        } else {
            legacy
                .as_mut()
                .unwrap()
                .prune_observations_before(50)
                .unwrap();
        }
        let mut commit = |source: &str, previous, next, observations: &[Observation]| {
            if let Some(writer) = &mut compact {
                writer
                    .admit_batch(
                        &ObservationBatch::from_observations(source, previous, next, observations)
                            .unwrap(),
                    )
                    .unwrap();
            } else {
                ObservationStore::commit(
                    legacy.as_mut().unwrap(),
                    source,
                    previous,
                    next,
                    observations,
                )
                .unwrap();
            }
        };
        let host_source = "host.fixture";
        let diagnostic = |id: &str, time| Observation {
            harness_id: ExtensionId::parse(host_source).unwrap(),
            event_id: id.into(),
            revision: 0,
            identity: ObservationIdentity::source(),
            observed_at_unix_ns: time,
            kind: ObservationKind::Diagnostic {
                code: "possible_source_gap".into(),
                severity: "warning".into(),
            },
        };
        commit(
            host_source,
            None,
            "host",
            &[diagnostic("host-newest", 80), diagnostic("host-next", 75)],
        );
        let source = "harness.fixture";
        let event = |id: &str, revision, time, result: &str| Observation {
            harness_id: ExtensionId::parse(source).unwrap(),
            event_id: id.into(),
            revision,
            identity: ObservationIdentity::session("session"),
            observed_at_unix_ns: time,
            kind: ObservationKind::Check {
                category: "test".into(),
                result: result.into(),
            },
        };
        commit(
            source,
            None,
            "original",
            &[
                event("anchor", 0, 70, "failed"),
                event("next", 0, 60, "failed"),
                event("survivor", 0, 55, "failed"),
            ],
        );
        let reader = Store::open_read_only(&db).unwrap();
        let find = |query: &ObservationQuery, projection| {
            reader.query_retained_findings(query, projection, None, None)
        };
        let continuation = |page: &agenturm_kernel::ObservationPage| ObservationQuery {
            snapshot_id: Some(page.snapshot_id),
            before: Some(page.older_position().unwrap()),
            ..ObservationQuery::latest(1)
        };
        let findings = FindingProjection::Findings {
            include_reviews: false,
        };
        let host_page = find(&ObservationQuery::latest(1), findings).unwrap();
        assert_eq!(host_page.observations[0].event_id, "host-newest");
        let host_next = find(&continuation(&host_page), findings).unwrap();
        assert_eq!(host_next.observations[0].event_id, "host-next");

        let failures = FindingProjection::Failures(None);
        let first = find(&ObservationQuery::latest(1), failures).unwrap();
        let pinned = continuation(&first);
        assert_eq!(pinned.before.as_ref().unwrap().event_id, "anchor");
        assert_eq!(
            find(&pinned, failures).unwrap().observations[0].event_id,
            "next"
        );
        commit(
            source,
            Some("original"),
            "retired-unrelated",
            &[event("unrelated", 1, 49, "passed")],
        );
        assert_eq!(
            find(&pinned, failures).unwrap().observations[0].event_id,
            "next"
        );
        commit(
            source,
            Some("retired-unrelated"),
            "retired-next",
            &[event("next", 1, 49, "passed")],
        );
        if version == 4 {
            assert_eq!(
                find(&pinned, failures).unwrap().observations[0].event_id,
                "next"
            );
        } else {
            assert!(matches!(
                find(&pinned, failures),
                Err(StoreError::ExpiredHistorySnapshot { .. })
            ));
        }
        let new_first = find(&ObservationQuery::latest(1), failures).unwrap();
        let new_pinned = continuation(&new_first);
        assert_eq!(
            find(&new_pinned, failures).unwrap().observations[0].event_id,
            "survivor"
        );
        commit(
            source,
            Some("retired-next"),
            "retired-anchor",
            &[
                event("anchor", 1, 48, "passed"),
                event("next", 2, 47, "passed"),
            ],
        );
        if version == 4 {
            // Both the original anchor and the old next row stay visible at
            // the first watermark. The intermediate watermark still hides
            // the first tombstone after a later one replaces its digest.
            assert_eq!(
                find(&pinned, failures).unwrap().observations[0].event_id,
                "next"
            );
            assert_eq!(
                find(&new_pinned, failures).unwrap().observations[0].event_id,
                "survivor"
            );
        } else {
            for query in [&pinned, &new_pinned] {
                assert!(matches!(
                    find(query, failures),
                    Err(StoreError::ExpiredHistorySnapshot { .. })
                ));
            }
        }
        let latest = find(&ObservationQuery::latest(1), failures).unwrap();
        assert_eq!(latest.observations[0].event_id, "survivor");
        assert!(!latest.has_more);
    }
}

#[test]
fn pi_failure_and_codex_abort_are_both_investigable_with_exact_identity() {
    use agenturm_kernel::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationStore,
    };
    use agenturm_store::Store;

    let scratch = Scratch::new();
    let db = scratch.0.join("history.sqlite");
    let mut store = Store::open(&db).unwrap();
    for (source, event, session, worker, turn, state, reason) in [
        (
            "harness.pi",
            "pi-stop-error",
            "pi-session",
            "pi-worker",
            "pi-turn",
            "failed",
            "pi_stop_error",
        ),
        (
            "harness.codex",
            "codex-abort",
            "codex-session",
            "codex-worker",
            "codex-turn",
            "interrupted",
            "codex_turn_aborted",
        ),
    ] {
        let source_id = ExtensionId::parse(source).unwrap();
        let mut identity = ObservationIdentity::session(session);
        identity.worker_id = Some(worker.into());
        identity.turn_id = Some(turn.into());
        let observation = Observation {
            harness_id: source_id.clone(),
            event_id: event.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: 10,
            kind: ObservationKind::Lifecycle {
                state: state.into(),
                reason_code: Some(reason.into()),
            },
        };
        ObservationStore::commit(&mut store, source_id.as_str(), None, "one", &[observation])
            .unwrap();
    }
    let args = [
        "investigate",
        "failures",
        "--db",
        db.to_str().unwrap(),
        "--kind",
        "lifecycle",
        "--limit",
        "10",
    ];
    let rows = records(run(&args));
    let pi = rows
        .iter()
        .find(|row| row["position"]["event_id"] == "pi-stop-error")
        .unwrap();
    assert_eq!(pi["source_id"], "harness.pi");
    assert_eq!(pi["reported_result"], "failed");
    assert_eq!(pi["identity"]["worker_id"], "pi-worker");
    assert_eq!(pi["identity"]["turn_id"], "pi-turn");
    let codex = rows
        .iter()
        .find(|row| row["position"]["event_id"] == "codex-abort")
        .unwrap();
    assert_eq!(codex["source_id"], "harness.codex");
    assert_eq!(codex["reported_result"], "interrupted");
    assert_eq!(codex["identity"]["worker_id"], "codex-worker");
    assert_eq!(codex["identity"]["turn_id"], "codex-turn");
}

#[test]
fn failure_candidates_stay_source_scoped_for_duplicate_ids_and_reported_evidence_only() {
    use agenturm_kernel::telemetry_summary::OtlpErrorLog;
    use agenturm_kernel::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationStore,
    };
    use agenturm_store::Store;

    let scratch = Scratch::new();
    let db = scratch.0.join("cross-source.sqlite");
    let db_arg = db.to_str().unwrap();
    let mut store = Store::open(&db).unwrap();
    let identity = |session: &str, worker: &str, turn: &str| {
        let mut identity = ObservationIdentity::session(session);
        identity.worker_id = Some(worker.into());
        identity.turn_id = Some(turn.into());
        identity
    };
    let lifecycle = |source: &str, state: &str, reason: &str| Observation {
        harness_id: ExtensionId::parse(source).unwrap(),
        event_id: "shared-event".into(),
        revision: 0,
        identity: identity("shared-session", "shared-worker", "shared-turn"),
        observed_at_unix_ns: 10,
        kind: ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: Some(reason.into()),
        },
    };
    for (source, state, reason) in [
        ("harness.pi", "failed", "pi_stop_error"),
        ("harness.codex", "interrupted", "codex_turn_aborted"),
    ] {
        ObservationStore::commit(
            &mut store,
            source,
            None,
            "one",
            &[lifecycle(source, state, reason)],
        )
        .unwrap();
    }
    // An unrelated log error and non-failure lifecycle records are retained
    // but must never be attributed to another source/session or inferred as
    // a failure of the shared identity.
    ObservationStore::commit(
        &mut store,
        "otlp.logs",
        None,
        "two",
        &[Observation {
            harness_id: ExtensionId::parse("otlp.logs").unwrap(),
            event_id: format!("otlp-error-log:{}", "9".repeat(64)),
            revision: 0,
            identity: ObservationIdentity::session("unrelated-session"),
            observed_at_unix_ns: 11,
            kind: ObservationKind::OtlpErrorLog(OtlpErrorLog {
                severity_number: 24,
                source_time_unix_ns: Some(11),
                observed_time_unix_ns: None,
                trace_id: Some("aa".repeat(16)),
                span_id: Some("bb".repeat(8)),
                target_source_id: None,
            }),
        }],
    )
    .unwrap();
    ObservationStore::commit(
        &mut store,
        "harness.codex",
        Some("one"),
        "three",
        &[Observation {
            harness_id: ExtensionId::parse("harness.codex").unwrap(),
            event_id: "running-session".into(),
            revision: 0,
            identity: identity("shared-session", "shared-worker", "shared-turn"),
            observed_at_unix_ns: 12,
            kind: ObservationKind::Lifecycle {
                state: "running".into(),
                reason_code: None,
            },
        }],
    )
    .unwrap();
    let search = |flags: &[&str]| {
        let mut args = vec!["investigate", "failures", "--db", db_arg];
        args.extend_from_slice(flags);
        records(run(&args))
    };
    let all = records(run(&[
        "investigate",
        "failures",
        "--db",
        db_arg,
        "--kind",
        "lifecycle",
    ]));
    let candidates: Vec<_> = all
        .iter()
        .filter(|row| row["type"] == "failure_candidate")
        .collect();
    assert_eq!(candidates.len(), 2);
    let mut sources: Vec<_> = candidates
        .iter()
        .map(|row| {
            (
                row["source_id"].as_str().unwrap(),
                row["reported_result"].as_str().unwrap(),
            )
        })
        .collect();
    sources.sort_unstable();
    assert_eq!(
        sources,
        [("harness.codex", "interrupted"), ("harness.pi", "failed"),]
    );
    for candidate in &candidates {
        assert_eq!(candidate["identity"]["session_id"], "shared-session");
        assert_eq!(candidate["identity"]["worker_id"], "shared-worker");
        assert_eq!(candidate["identity"]["turn_id"], "shared-turn");
        assert_eq!(candidate["position"]["event_id"], "shared-event");
    }
    let codex = records(run(&[
        "investigate",
        "failures",
        "--db",
        db_arg,
        "--source-id",
        "harness.codex",
        "--kind",
        "lifecycle",
    ]));
    assert_eq!(codex.len(), 2);
    assert_eq!(codex[0]["source_id"], "harness.codex");
    assert_eq!(codex[0]["position"]["event_id"], "shared-event");
    assert_eq!(codex[1]["matched"], 1);
    let logs = search(&["--kind", "log", "--session-id", "shared-session"]);
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0]["matched"], 0);
    assert_eq!(logs[0]["scope_exhausted"], true);
    assert_eq!(logs[0]["retained_reported_evidence_only"], true);
    assert_eq!(logs[0]["format"], "agenturm-investigation-failures/1");
    let first = records(run(&[
        "investigate",
        "failures",
        "--db",
        db_arg,
        "--kind",
        "lifecycle",
        "--limit",
        "1",
    ]));
    let cursor = first[1]["next_cursor"].as_str().unwrap();
    denied(
        run(&[
            "investigate",
            "failures",
            "--db",
            db_arg,
            "--source-id",
            "harness.pi",
            "--kind",
            "lifecycle",
            "--limit",
            "1",
            "--cursor",
            cursor,
        ]),
        "cursor",
    );
}

// Reap through bounded `try_wait`/`kill` loops: blocking `Child::wait()` after
// a blocked PTY write can hang in Darwin's process-exit path.
#[allow(clippy::zombie_processes)]
fn cockpit_reads_revoked_prompt_without_an_extra_key(db: &str, config: &str) {
    use std::io::{self, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::process::CommandExt;

    let mut size = libc::winsize {
        ws_row: 24,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let (mut parent, mut child) = (-1, -1);
    let size_ptr: *mut libc::winsize = &mut size;
    // SAFETY: valid output pointers for the descriptors and mutable termios/size storage.
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut parent,
                &mut child,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                size_ptr,
            )
        },
        0
    );
    // SAFETY: openpty transferred ownership of both descriptors.
    let (mut parent, child) =
        unsafe { (fs::File::from_raw_fd(parent), fs::File::from_raw_fd(child)) };
    // SAFETY: these are live descriptors owned by the test.
    for fd in [parent.as_raw_fd(), child.as_raw_fd()] {
        assert_eq!(
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
            0
        );
    }
    let mut cockpit = Command::new(env!("CARGO_BIN_EXE_agenturm"));
    cockpit
        .args(["cockpit", "--db", db])
        .env("AGENTURM_CONTENT_CONFIG", config)
        .env("AGENTURM_CLASSIC_HOME", "1")
        .env("TERM", "xterm-256color")
        .stdin(child.try_clone().unwrap())
        .stdout(child.try_clone().unwrap())
        .stderr(child);
    // SAFETY: the post-fork callback calls only async-signal-safe libc APIs.
    unsafe {
        cockpit.pre_exec(|| {
            if libc::setsid() == -1
                || libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as libc::c_ulong, 0) == -1
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let flags = unsafe { libc::fcntl(parent.as_raw_fd(), libc::F_GETFL) };
    assert!(
        flags >= 0,
        "read PTY master flags: {}",
        io::Error::last_os_error()
    );
    assert_eq!(
        unsafe { libc::fcntl(parent.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK,) },
        0,
        "make PTY master nonblocking: {}",
        io::Error::last_os_error()
    );
    let mut cockpit = cockpit.spawn().unwrap();
    let mut output = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut pressed = false;
    let mut quit = false;
    let mut read_failed = None;
    let mut status = None;
    let write_key = |parent: &mut fs::File, key: &[u8]| -> io::Result<()> {
        let write_deadline = Instant::now() + Duration::from_secs(2);
        let mut written = 0;
        while written < key.len() {
            match parent.write(&key[written..]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "PTY accepted no input",
                    ));
                }
                Ok(count) => written += count,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if Instant::now() >= write_deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "PTY input remained blocked",
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    };
    // Drain output continuously until the cockpit exits: stopping at the
    // prompt frame can fill the PTY master and block the child's final draw or
    // terminal restoration, leaving a blocking `wait()` stuck on macOS.
    while Instant::now() < deadline {
        loop {
            let mut buffer = [0; 4096];
            match parent.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    output.extend_from_slice(&buffer[..count]);
                    let text = String::from_utf8_lossy(&output);
                    if !pressed && text.contains("Pi session") {
                        if let Err(error) = write_key(&mut parent, b"P") {
                            read_failed = Some(error);
                            break;
                        }
                        pressed = true;
                    }
                    if !quit && text.contains("second private prompt") {
                        if let Err(error) = write_key(&mut parent, b"q") {
                            read_failed = Some(error);
                            break;
                        }
                        quit = true;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.raw_os_error() == Some(libc::EIO) => break,
                Err(error) => {
                    read_failed = Some(error);
                    break;
                }
            }
        }
        if read_failed.is_some() {
            break;
        }
        match cockpit.try_wait() {
            Ok(Some(exit)) => {
                status = Some(exit);
                break;
            }
            Ok(None) => {}
            Err(error) => {
                read_failed = Some(error);
                break;
            }
        }
        let mut poll = libc::pollfd {
            fd: parent.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: a single initialized pollfd is passed for the live terminal.
        let timeout = if quit { 20 } else { 100 };
        if unsafe { libc::poll(&mut poll, 1, timeout) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                read_failed = Some(error);
                break;
            }
        }
    }
    if status.is_none() {
        let _ = cockpit.kill();
        let kill_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < kill_deadline {
            let mut buffer = [0; 4096];
            loop {
                match parent.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => output.extend_from_slice(&buffer[..count]),
                    Err(_) => break,
                }
            }
            match cockpit.try_wait() {
                Ok(Some(exit)) => {
                    status = Some(exit);
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(error) => {
                    read_failed.get_or_insert(error);
                    break;
                }
            }
        }
    }
    let read_ok = read_failed.is_none() && pressed && quit;
    assert!(
        status.is_some_and(|exit| exit.success()) && read_ok,
        "P did not immediately display the prompt after revocation: pressed={pressed}, quit={quit}, read_failed={read_failed:?}, status={status:?}; {}",
        String::from_utf8_lossy(&output)
    );
}

#[test]
fn prompts_are_grant_free_and_require_exact_committed_pi_bytes() {
    let (Some(plugin_host), Some(adapter)) = (
        std::env::var_os("AGENTURM_RUNTIME_PLUGIN_HOST"),
        std::env::var_os("AGENTURM_RUNTIME_PI_ADAPTER"),
    ) else {
        eprintln!("skipping Pi content process test: set plugin host and Pi adapter paths");
        return;
    };
    let scratch = Scratch::new();
    let adapter = pin_fixture_adapter(&scratch, &adapter);
    let source = scratch.0.join("session.jsonl");
    let config = scratch.0.join("config.json");
    let database = scratch.0.join("history.sqlite");
    let catalog = scratch.0.join("catalog.json");
    let initial = concat!(
        r#"{"type":"session","id":"pi-fixture"}"#,
        "\n",
        r#"{"type":"message","id":"turn-1","timestamp":"2026-11-20T12:00:00Z","message":{"role":"user","content":[{"type":"text","text":"review message"},{"type":"image","data":"PRIVATE_IMAGE_BYTES"}]}}"#,
        "\n",
        r#"{"type":"message","id":"turn-2","timestamp":"2026-11-20T12:00:01Z","message":{"role":"user","content":"API_KEY=fixture-private-value"}}"#,
        "\n",
        r#"{"type":"message","id":"turn-safe","timestamp":"2026-11-20T12:00:01.500Z","message":{"role":"user","content":"second private prompt"}}"#,
        "\n",
    );
    fs::write(&source, initial).unwrap();
    let artifact_sha256 = format!("{:x}", Sha256::digest(fs::read(&adapter).unwrap()));
    fs::write(
        &catalog,
        serde_json::to_vec(&json!({
            "version": 1,
            "plugins": [{
                "plugin_id": "example.rust-pi-harness",
                "adapter": adapter,
                "sha256": artifact_sha256,
                "protocol": 1,
                "features": ["source-adapter/1", "configured-root/1"],
                "observation_format": "agenturm-observations/1",
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "version": 2,
            "plugin_host": PathBuf::from(plugin_host),
            "plugin_catalog": catalog,
            "sources": [{
                "plugin_id": "example.rust-pi-harness",
                "source_root": source,
                "source_id": "harness.pi",
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    let (config_arg, db_arg) = (config.to_str().unwrap(), database.to_str().unwrap());
    let collect = || run(&["collect", "--config", config_arg, "--db", db_arg]);
    let binding: Value = serde_json::from_str(&checked(run(&[
        "content",
        "binding",
        "--config",
        config_arg,
        "--source-id",
        "harness.pi",
    ])))
    .unwrap();
    assert_eq!(binding["source_id"], "harness.pi");
    assert_eq!(binding["kind"], "pi.user_text");
    assert_eq!(binding["source_fingerprint"].as_array().unwrap().len(), 32);
    assert!(
        !database.exists(),
        "binding derivation must not open history"
    );
    assert!(checked(collect()).contains("ACK sent=true"));
    let query = checked(run(&["query", "--db", db_arg]));
    for private in [
        "review message",
        "PRIVATE_IMAGE_BYTES",
        "fixture-private-value",
        "second private prompt",
    ] {
        assert!(!query.contains(private));
    }
    let history: Value = serde_json::from_str(&query).unwrap();
    let event = |turn: &str| {
        history["observations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| {
                row["identity"]["turn_id"] == turn && row["observation"]["kind"] == "message"
            })
            .unwrap()["event_id"]
            .as_str()
            .unwrap()
    };
    let content = |action: &str, args: &[&str]| {
        let mut command = vec![
            "content",
            action,
            "--db",
            db_arg,
            "--source-id",
            "harness.pi",
        ];
        command.extend_from_slice(args);
        run(&command)
    };
    let list = |session_id: &str| {
        content(
            "list",
            &["--config", config_arg, "--session-id", session_id],
        )
    };
    let preview = |event_id: &str| {
        content(
            "preview",
            &[
                "--config",
                config_arg,
                "--event-id",
                event_id,
                "--revision",
                "0",
            ],
        )
    };
    let investigate = |phrase: &str, cursor: Option<&str>| {
        let mut args = vec![
            "investigate",
            "instruction",
            phrase,
            "--db",
            db_arg,
            "--config",
            config_arg,
            "--source-id",
            "harness.pi",
            "--session-id",
            "pi-fixture",
            "--limit",
            "1",
        ];
        if let Some(cursor) = cursor {
            args.extend(["--cursor", cursor]);
        }
        run(&args)
    };
    let inspect_source = |event_id: &str, reference: &str| {
        run(&[
            "investigate",
            "source",
            event_id,
            "--reference",
            reference,
            "--db",
            db_arg,
            "--config",
            config_arg,
        ])
    };
    let exact_match = || {
        let result = records(run(&[
            "investigate",
            "instruction",
            "review message",
            "--db",
            db_arg,
            "--config",
            config_arg,
            "--source-id",
            "harness.pi",
            "--session-id",
            "pi-fixture",
            "--turn-id",
            "turn-1",
        ]));
        assert_eq!(result[0]["type"], "match");
        result[0]["source_reference"].as_str().unwrap().to_owned()
    };

    checked(content("grant", &["--config", config_arg]));
    checked(content("revoke", &[]));
    cockpit_reads_revoked_prompt_without_an_extra_key(db_arg, config_arg);
    let local_prompts: Value = serde_json::from_str(&checked(list("pi-fixture"))).unwrap();
    assert_eq!(local_prompts.as_array().unwrap().len(), 3);
    assert_eq!(checked(preview(event("turn-1"))), "\"review message\"\n");

    let first_page = records(investigate("REVIEW message", None));
    let first_cursor = first_page[0]["next_cursor"].as_str().unwrap();
    denied(
        investigate("different phrase", Some(first_cursor)),
        "another query",
    );
    let mut changed: Value = serde_json::from_str(first_cursor).unwrap();
    changed["before"]["snapshot_id"] = json!(u64::MAX);
    denied(
        investigate("REVIEW message", Some(&changed.to_string())),
        "another query",
    );
    let snapshot = first_page[0]["snapshot_id"].clone();
    let mut matches = Vec::new();
    let mut next = Some(first_cursor.to_owned());
    for _ in 0..8 {
        let Some(cursor) = next.take() else { break };
        let mut page = records(investigate("REVIEW message", Some(&cursor)));
        let coverage = page.pop().unwrap();
        assert_eq!(coverage["snapshot_id"], snapshot);
        next = coverage["next_cursor"].as_str().map(str::to_owned);
        assert_eq!(coverage["scope_exhausted"], next.is_none());
        matches.extend(page);
    }
    assert!(next.is_none());
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["event_id"], event("turn-1"));
    assert_eq!(matches[0]["excerpt"], "review message");
    let reference = matches[0]["source_reference"].as_str().unwrap();
    assert!(!reference.contains("review message"));
    assert_eq!(
        records(inspect_source(event("turn-1"), reference))[0]["evidence"],
        json!({"text": "review message"})
    );
    denied(
        inspect_source(event("turn-safe"), reference),
        "selected occurrence",
    );
    let references = checked(list("pi-fixture"));
    let identity = agenturm_store::Store::open_read_only(&database)
        .unwrap()
        .history_identity()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&references).unwrap(),
        json!([
            {
                "event_id": event("turn-1"),
                "revision": 0,
                "turn_id": "turn-1",
                "observed_at_unix_ns": 1795176000000000000u64,
                "snapshot_id": snapshot,
                "history_identity": identity,
            },
            {
                "event_id": event("turn-2"),
                "revision": 0,
                "turn_id": "turn-2",
                "observed_at_unix_ns": 1795176001000000000u64,
                "snapshot_id": snapshot,
                "history_identity": identity,
            },
            {
                "event_id": event("turn-safe"),
                "revision": 0,
                "turn_id": "turn-safe",
                "observed_at_unix_ns": 1795176001500000000u64,
                "snapshot_id": snapshot,
                "history_identity": identity,
            },
        ])
    );
    assert_eq!(checked(list("another-session")), "[]\n");
    denied(
        content(
            "preview",
            &[
                "--config",
                config_arg,
                "--event-id",
                event("turn-1"),
                "--revision",
                "0",
                "--session-id",
                "another-session",
            ],
        ),
        "selected revision is unavailable",
    );
    assert_eq!(checked(preview(event("turn-1"))), "\"review message\"\n");
    assert_eq!(
        checked(content(
            "preview",
            &[
                "--config",
                config_arg,
                "--event-id",
                event("turn-safe"),
                "--revision",
                "0",
                "--session-id",
                "pi-fixture",
            ],
        )),
        "\"second private prompt\"\n"
    );
    assert_eq!(
        checked(preview(event("turn-2"))),
        "\"API_KEY=fixture-private-value\"\n"
    );
    denied(preview("pi:forged"), "selected revision is unavailable");

    fs::write(&source, initial.replace("review message", "changed source")).unwrap();
    denied(
        inspect_source(event("turn-1"), reference),
        "source evidence is unavailable",
    );
    denied(
        preview(event("turn-1")),
        "no longer matches the committed checkpoint",
    );
    denied(
        list("pi-fixture"),
        "no longer matches the committed checkpoint",
    );
    fs::write(&source, initial).unwrap();
    assert_eq!(checked(preview(event("turn-1"))), "\"review message\"\n");

    let holder = agenturm_store::Store::open(&database).unwrap();
    denied(list("pi-fixture"), "writer lease unavailable");
    denied(preview(event("turn-1")), "writer lease unavailable");
    drop(holder);
    checked(content("revoke", &[]));
    assert_eq!(checked(preview(event("turn-1"))), "\"review message\"\n");
    assert_eq!(
        serde_json::from_str::<Value>(&checked(list("pi-fixture")))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        records(inspect_source(event("turn-1"), reference))[0]["evidence"],
        json!({"text": "review message"})
    );
    let renewed_reference = exact_match();

    fs::write(
        &source,
        format!(
            "{initial}{}\n",
            r#"{"type":"message","id":"turn-3","timestamp":"2026-11-20T12:00:02Z","message":{"role":"user","content":"later message"}}"#
        ),
    )
    .unwrap();
    assert_eq!(checked(preview(event("turn-1"))), "\"review message\"\n");
    checked(collect());
    assert_eq!(checked(preview(event("turn-1"))), "\"review message\"\n");
    let newer: Value = serde_json::from_str(&checked(list("pi-fixture"))).unwrap();
    assert_eq!(newer.as_array().unwrap().len(), 4);
    assert_eq!(newer[0]["turn_id"], "turn-1");
    assert_eq!(newer[3]["turn_id"], "turn-3");
    assert_eq!(
        records(inspect_source(event("turn-1"), &renewed_reference))[0]["revision"],
        0
    );
    checked(run(&[
        "prune",
        "--db",
        db_arg,
        "--before-unix-ns",
        "1795176000000000001",
    ]));
    denied(
        inspect_source(event("turn-1"), &renewed_reference),
        "source evidence is unavailable",
    );

    let replacement = scratch.0.join("replacement.jsonl");
    fs::copy(&source, &replacement).unwrap();
    fs::rename(replacement, &source).unwrap();
    denied(
        list("pi-fixture"),
        "no longer matches the committed checkpoint",
    );
    denied(preview(event("turn-1")), "selected revision is unavailable");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn codex_preview_reveals_only_exact_native_user_items() {
    let (Some(plugin_host), Some(adapter)) = (
        std::env::var_os("AGENTURM_RUNTIME_PLUGIN_HOST"),
        std::env::var_os("AGENTURM_RUNTIME_CODEX_ADAPTER"),
    ) else {
        eprintln!("skipping Codex content process test: set plugin host and Codex adapter paths");
        return;
    };
    let scratch = Scratch::new();
    let adapter = pin_fixture_adapter(&scratch, &adapter);
    let source = scratch.0.join("session.jsonl");
    let config = scratch.0.join("config.json");
    let database = scratch.0.join("history.sqlite");
    let catalog = scratch.0.join("catalog.json");
    let plugin_id = agenturm_runtime::CODEX_PLUGIN_ID;
    let initial = concat!(
        r#"{"type":"session_meta","payload":{"id":"codex-fixture"}}"#,
        "\n",
        r#"{"type":"response_item","timestamp":"2026-11-20T12:00:00Z","payload":{"type":"message","role":"user","turn_id":"foreign","content":[{"type":"input_text","text":"synthetic inherited context"}]}}"#,
        "\n",
        r#"{"type":"event_msg","timestamp":"2026-11-20T12:00:01Z","payload":{"type":"item_completed","thread_id":"codex-fixture","turn_id":"turn-1","item":{"type":"UserMessage","content":[{"type":"text","text":"review recorded output"},{"type":"image","data":"SYNTHETIC_IMAGE"}]}}}"#,
        "\n",
        r#"{"type":"event_msg","timestamp":"2026-11-20T12:00:02Z","payload":{"type":"item_completed","thread_id":"other-thread","turn_id":"turn-2","item":{"type":"UserMessage","content":[{"type":"text","text":"synthetic wrong thread"}]}}}"#,
        "\n",
    );
    fs::write(&source, initial).unwrap();
    fs::write(
        &catalog,
        serde_json::to_vec(&json!({
            "version": 1,
            "plugins": [{
                "plugin_id": plugin_id,
                "adapter": &adapter,
                "sha256": format!("{:x}", Sha256::digest(fs::read(&adapter).unwrap())),
                "protocol": 1,
                "features": ["source-adapter/1", "configured-root/1"],
                "observation_format": "agenturm-observations/1",
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "version": 2,
            "plugin_host": PathBuf::from(plugin_host),
            "plugin_catalog": catalog,
            "sources": [{"plugin_id": plugin_id, "source_root": source, "source_id": "harness.codex"}],
        })).unwrap(),
    ).unwrap();
    let (config_arg, db_arg) = (config.to_str().unwrap(), database.to_str().unwrap());
    checked(run(&["collect", "--config", config_arg, "--db", db_arg]));
    let content = |action: &str, args: &[&str]| {
        let mut command = vec![
            "content",
            action,
            "--db",
            db_arg,
            "--source-id",
            "harness.codex",
        ];
        command.extend_from_slice(args);
        run(&command)
    };
    let list = || {
        content(
            "list",
            &["--config", config_arg, "--session-id", "codex-fixture"],
        )
    };
    checked(content("revoke", &[]));
    let references = checked(list());
    let references = serde_json::from_str::<Value>(&references).unwrap();
    let rows = references.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let event_id = rows.iter().find(|row| row["turn_id"] == "turn-1").unwrap()["event_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let inherited_context_event_id =
        rows.iter().find(|row| row["turn_id"] == "foreign").unwrap()["event_id"]
            .as_str()
            .unwrap()
            .to_owned();
    let preview = |event_id: &str| {
        content(
            "preview",
            &[
                "--config",
                config_arg,
                "--event-id",
                event_id,
                "--revision",
                "0",
            ],
        )
    };
    assert_eq!(checked(preview(&event_id)), "\"review recorded output\"\n");
    assert_eq!(
        checked(preview(&inherited_context_event_id)),
        "\"synthetic inherited context\"\n"
    );
    let query = checked(run(&["query", "--db", db_arg]));
    assert!(!query.contains("review recorded output"));
    assert!(!query.contains("synthetic inherited context"));

    let calls = concat!(
        r#"{"type":"event_msg","timestamp":"2026-11-20T12:00:03Z","payload":{"type":"item_completed","thread_id":"codex-fixture","turn_id":"turn-1","item":{"type":"McpToolCall","id":"operation-a","server":"fixture","tool":"alpha","status":"completed","arguments":{"query":"fixture first argument"},"result":{"content":"fixture first result"}}}}"#,
        "\n",
        r#"{"type":"event_msg","timestamp":"2026-11-20T12:00:04Z","payload":{"type":"item_completed","thread_id":"codex-fixture","turn_id":"turn-1","item":{"type":"McpToolCall","id":"operation-b","server":"fixture","tool":"beta","status":"completed","arguments":{"query":"fixture second argument"}}}}"#,
        "\n",
        r#"{"type":"event_msg","timestamp":"2026-11-20T12:00:05Z","payload":{"type":"item_completed","thread_id":"codex-fixture","turn_id":"turn-1","item":{"type":"McpToolCall","id":"operation-c","server":"fixture","tool":"gamma","status":"completed"}}}"#,
        "\n",
        r#"{"type":"event_msg","timestamp":"2026-11-20T12:00:06Z","payload":{"type":"item_completed","thread_id":"codex-fixture","turn_id":"turn-1","item":{"type":"McpToolCall","id":"operation-d","server":"fixture","tool":"delta","status":"completed","arguments":null,"result":false}}}"#,
        "\n",
    );
    fs::write(&source, format!("{initial}{calls}")).unwrap();
    checked(run(&["collect", "--config", config_arg, "--db", db_arg]));
    let query = checked(run(&["query", "--db", db_arg]));
    assert!(!query.contains("fixture first argument"));
    assert!(!query.contains("fixture first result"));
    assert!(!query.contains("fixture second argument"));
    let evidence: Value = serde_json::from_str(&query).unwrap();
    let mcp_row = |tool: &str| {
        evidence["observations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| {
                row["observation"]["kind"] == "mcp_call" && row["observation"]["tool"] == tool
            })
            .unwrap()
    };
    let mcp = |tool, operation_tool, session| {
        content(
            "preview",
            &[
                "--kind",
                "codex.mcp_payload",
                "--config",
                config_arg,
                "--event-id",
                mcp_row(tool)["event_id"].as_str().unwrap(),
                "--revision",
                "0",
                "--session-id",
                session,
                "--operation-id",
                mcp_row(operation_tool)["identity"]["operation_id"]
                    .as_str()
                    .unwrap(),
            ],
        )
    };
    denied(mcp("alpha", "alpha", "codex-fixture"), "requires approval");
    checked(content(
        "grant",
        &["--kind", "codex.mcp_payload", "--config", config_arg],
    ));
    denied(mcp("alpha", "beta", "codex-fixture"), "no verified payload");
    denied(
        mcp("alpha", "alpha", "wrong-session"),
        "no verified payload",
    );
    denied(
        mcp("gamma", "gamma", "codex-fixture"),
        "no verified payload",
    );
    let revealed = checked(mcp("alpha", "alpha", "codex-fixture"));
    assert_eq!(
        serde_json::from_str::<Value>(&revealed).unwrap(),
        json!({
            "arguments": {"query": "fixture first argument"},
            "result": {"content": "fixture first result"},
        })
    );
    let partial = checked(mcp("beta", "beta", "codex-fixture"));
    assert_eq!(
        serde_json::from_str::<Value>(&partial).unwrap(),
        json!({
            "arguments": {"query": "fixture second argument"},
        })
    );
    let explicit = checked(mcp("delta", "delta", "codex-fixture"));
    assert_eq!(
        serde_json::from_str::<Value>(&explicit).unwrap(),
        json!({
            "arguments": null,
            "result": false,
        })
    );
    checked(content("revoke", &["--kind", "codex.mcp_payload"]));
    denied(mcp("alpha", "alpha", "codex-fixture"), "requires approval");
    assert_eq!(checked(preview(&event_id)), "\"review recorded output\"\n");
    checked(content("revoke", &[]));
    assert_eq!(
        serde_json::from_str::<Value>(&checked(list()))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    fs::write(
        &source,
        initial.replace("review recorded output", "edited recorded output"),
    )
    .unwrap();
    denied(
        preview(&event_id),
        "no longer matches the committed checkpoint",
    );
    denied(list(), "no longer matches the committed checkpoint");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn codex_edit_and_command_details_require_exact_occurrences_and_independent_approvals() {
    use agenturm_store::{ReviewKey, ReviewLedger, SessionQuery, Store};

    let (Some(host), Some(adapter)) = (
        std::env::var_os("AGENTURM_RUNTIME_PLUGIN_HOST"),
        std::env::var_os("AGENTURM_RUNTIME_CODEX_ADAPTER"),
    ) else {
        eprintln!("skipping Codex edit proof: set plugin host and Codex adapter paths");
        return;
    };
    let scratch = Scratch::new();
    let adapter = pin_fixture_adapter(&scratch, &adapter);
    let source = scratch.0.join("edits.jsonl");
    let config = scratch.0.join("sources.json");
    let db = scratch.0.join("history.sqlite");
    let catalog = scratch.0.join("catalog.json");
    let plugin_id = agenturm_runtime::CODEX_PLUGIN_ID;
    let first = json!({
        "fixture/path.txt": {"type":"update", "unified_diff":"@@ -1 +1 @@\n-first\n+second\n", "move_path":"fixture/new.txt"},
        "fixture/empty.txt": {"type":"add", "content":""},
    });
    let edit = |id: &str, turn: &str, second: u8, changes: Value| {
        json!({
            "type":"event_msg", "timestamp":format!("2026-11-20T12:00:0{second}Z"),
            "payload": {"type":"item_completed", "thread_id":"edit-fixture", "turn_id":turn,
                "item":{"type":"FileChange", "id":id, "status":"completed", "changes":changes,
                    "stdout":"fixture output outside edit detail"}},
        })
    };
    let command = |turn: &str, second: u8, invocation: Value| {
        json!({
            "type":"event_msg", "timestamp":format!("2026-11-20T12:00:0{second}Z"),
            "payload": {"type":"item_completed", "thread_id":"edit-fixture", "turn_id":turn,
                "item":{"type":"CommandExecution", "id":turn, "status":"completed",
                    "command":invocation, "aggregated_output":"private stdout from fixture",
                    "cwd":"/private/fixture", "environment":{"EXAMPLE":"private environment"}}}
        })
    };
    let command_failure = |turn: &str, invocation: Value, status: &str, exit: i64| {
        let mut completion = command(turn, 7, invocation);
        let item = &mut completion["payload"]["item"];
        item["status"] = json!(status);
        item["exit_code"] = json!(exit);
        completion
    };
    let rows = [
        json!({"type":"session_meta", "payload":{"id":"edit-fixture"}}),
        edit("operation-first", "turn-first", 1, first),
        edit(
            "operation-second",
            "turn-second",
            2,
            json!({
                "fixture/other-edit.txt": {"type":"add", "content":"unrelated edit"},
            }),
        ),
        command(
            "turn-command",
            4,
            json!(["/bin/bash", "-lc", "pytest suite --quiet"]),
        ),
        command("turn-command-text", 5, json!("cargo test --lib")),
        command(
            "turn-command-secret",
            6,
            json!("API_KEY=fixture-private-value pytest suite"),
        ),
        command(
            "turn-command-multiline",
            7,
            json!("pytest suite\nnext command"),
        ),
        command(
            "turn-command-large",
            8,
            json!(format!("pytest suite {}", "x".repeat(2100))),
        ),
        command(
            "turn-command-argv-credential",
            9,
            json!(["pytest", "suite", "--password", "fixture-private-value"]),
        ),
        command_failure("turn-reported-fail", json!("cargo check"), "failed", 2),
        command_failure(
            "turn-informational",
            json!(["/bin/bash", "-lc", "rg failure-sentinel fixture"]),
            "failed",
            1,
        ),
        command_failure(
            "turn-conflicting",
            json!("cargo check conflict"),
            "completed",
            2,
        ),
        json!({"type":"response_item","timestamp":"2026-11-20T12:00:10Z",
            "payload":{"type":"function_call","turn_id":"turn-fallback","call_id":"fallback",
                "name":"functions.exec","arguments":"{\"command\":\"fallback fixture command\"}"}}),
        edit(
            "operation-large",
            "turn-large",
            3,
            json!({
                "fixture/large.txt": {"type":"update", "unified_diff":"x".repeat(8_192)},
            }),
        ),
    ]
    .map(|row| format!("{row}\n"))
    .concat();
    fs::write(&source, &rows).unwrap();
    fs::write(
        catalog.as_path(),
        json!({
            "version": 1,
            "plugins":[{"plugin_id":plugin_id, "adapter":adapter,
                "sha256":format!("{:x}", Sha256::digest(fs::read(&adapter).unwrap())),
                "protocol":1,"features":["source-adapter/1","configured-root/1"],
                "observation_format":"agenturm-observations/1"}],
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        config.as_path(),
        json!({
            "version":2, "plugin_host":PathBuf::from(host), "plugin_catalog":catalog,
            "sources":[{"plugin_id":plugin_id, "source_id":"harness.codex", "source_root":source}],
        })
        .to_string(),
    )
    .unwrap();
    let (db_arg, config_arg) = (db.to_str().unwrap(), config.to_str().unwrap());
    checked(run(&["collect", "--db", db_arg, "--config", config_arg]));
    let query = checked(run(&["query", "--db", db_arg]));
    assert!(!query.contains("fixture/path.txt"));
    assert!(!query.contains("unrelated edit"));
    for private in [
        "pytest suite",
        "cargo test",
        "private stdout",
        "/private/fixture",
        "private environment",
    ] {
        assert!(!query.contains(private));
    }
    let history: Value = serde_json::from_str(&query).unwrap();
    let occurrence = |turn: &str| {
        history["observations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| {
                row["observation"]["kind"] == "file_edit" && row["identity"]["turn_id"] == turn
            })
            .unwrap()
    };
    let select = |db_path: &str, event_turn: &str, turn: &str, operation_turn: &str| {
        run(&[
            "content",
            "preview",
            "--kind",
            "codex.edit_detail",
            "--source-id",
            "harness.codex",
            "--db",
            db_path,
            "--config",
            config_arg,
            "--session-id",
            "edit-fixture",
            "--turn-id",
            turn,
            "--event-id",
            occurrence(event_turn)["event_id"].as_str().unwrap(),
            "--revision",
            "0",
            "--operation-id",
            occurrence(operation_turn)["identity"]["operation_id"]
                .as_str()
                .unwrap(),
        ])
    };
    let grant = |kind: &str| {
        checked(run(&[
            "content",
            "grant",
            "--db",
            db_arg,
            "--config",
            config_arg,
            "--source-id",
            "harness.codex",
            "--kind",
            kind,
        ]))
    };
    let preview = || select(db_arg, "turn-first", "turn-first", "turn-first");
    let command_occurrence = |turn: &str| {
        history["observations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| {
                row["observation"]["kind"] == "tool"
                    && row["observation"]["category"] == "shell"
                    && row["identity"]["turn_id"] == turn
            })
            .unwrap()
    };
    let run_command_preview =
        |db_path: &str, event_turn: &str, operation_turn: &str, turn_id: &str| {
            let event = command_occurrence(event_turn);
            let operation = command_occurrence(operation_turn);
            run(&[
                "content",
                "preview",
                "--kind",
                "codex.command_detail",
                "--source-id",
                "harness.codex",
                "--db",
                db_path,
                "--config",
                config_arg,
                "--session-id",
                "edit-fixture",
                "--turn-id",
                turn_id,
                "--event-id",
                event["event_id"].as_str().unwrap(),
                "--revision",
                "0",
                "--operation-id",
                operation["identity"]["operation_id"].as_str().unwrap(),
            ])
        };
    let select_command = |db_path: &str, event_turn: &str, operation_turn: &str| {
        run_command_preview(db_path, event_turn, operation_turn, event_turn)
    };
    let command_preview = || select_command(db_arg, "turn-command", "turn-command");
    let investigate = |path: &str| {
        run(&[
            "investigate",
            "path",
            path,
            "--db",
            db_arg,
            "--config",
            config_arg,
            "--source-id",
            "harness.codex",
            "--session-id",
            "edit-fixture",
        ])
    };
    let find_command = |query: &str, history: &str| {
        records(run(&[
            "investigate",
            "command",
            query,
            "--db",
            history,
            "--config",
            config_arg,
            "--source-id",
            "harness.codex",
            "--session-id",
            "edit-fixture",
        ]))
    };
    let command_source = |event: &str, reference: &str, history: &str| {
        run(&[
            "investigate",
            "source",
            event,
            "--reference",
            reference,
            "--db",
            history,
            "--config",
            config_arg,
        ])
    };
    let failed_command = |query: &str| {
        records(run(&[
            "investigate",
            "command",
            query,
            "--failed",
            "--db",
            db_arg,
            "--config",
            config_arg,
            "--source-id",
            "harness.codex",
            "--session-id",
            "edit-fixture",
        ]))
    };
    let page = Store::open_read_only(&db)
        .unwrap()
        .query_sessions(&SessionQuery::latest(4))
        .unwrap();
    let session = &page.sessions[0];
    let key = ReviewKey {
        harness_id: session.harness_id.clone(),
        session_id: session.session_id.clone(),
    };
    ReviewLedger::open(&db)
        .unwrap()
        .save_decision_note(
            &key,
            session.review_version,
            page.snapshot_id,
            "Preserve review decision",
        )
        .unwrap();
    grant("codex.mcp_payload");
    denied(preview(), "requires approval");
    denied(command_preview(), "requires approval");
    let denied_paths = records(investigate("fixture/new.txt"));
    assert_eq!(denied_paths.len(), 1);
    assert_eq!(denied_paths[0]["matched"], 0);
    assert!(denied_paths[0]["unavailable_candidates"].as_u64().unwrap() > 0);
    grant("codex.edit_detail");
    denied(
        select(db_arg, "turn-first", "turn-second", "turn-first"),
        "no verified detail",
    );
    denied(
        select(db_arg, "turn-first", "turn-first", "turn-second"),
        "no verified detail",
    );
    denied(
        select(db_arg, "turn-large", "turn-large", "turn-large"),
        "no verified detail",
    );
    let details: Value = serde_json::from_str(&checked(preview())).unwrap();
    assert_eq!(
        details,
        json!({"changes":[
            {"path":"fixture/empty.txt","type":"add", "content":""},
            {"path":"fixture/path.txt", "type":"update", "diff":"@@ -1 +1 @@\n-first\n+second\n", "move_path":"fixture/new.txt"},
        ]})
    );
    // Command detail has its own grant and exact occurrence proof.
    denied(command_preview(), "requires approval");
    grant("codex.command_detail");
    denied(
        select_command(db_arg, "turn-command", "turn-command-text"),
        "no verified invocation",
    );
    denied(
        run_command_preview(db_arg, "turn-command", "turn-command", "turn-command-text"),
        "no verified invocation",
    );
    let command = checked(command_preview());
    assert_eq!(
        serde_json::from_str::<Value>(&command).unwrap(),
        json!({"recorded_invocation":["/bin/bash","-lc","pytest suite --quiet"]})
    );
    assert!(!command.contains("private stdout"));
    assert!(!command.contains("fixture-private-value"));
    for turn in [
        "turn-command-secret",
        "turn-command-multiline",
        "turn-command-large",
        "turn-command-argv-credential",
    ] {
        denied(select_command(db_arg, turn, turn), "no verified invocation");
    }
    let failed = checked(select_command(
        db_arg,
        "turn-reported-fail",
        "turn-reported-fail",
    ));
    assert_eq!(
        serde_json::from_str::<Value>(&failed).unwrap(),
        json!({"recorded_invocation":"cargo check"})
    );
    fs::write(
        &source,
        rows.replace("pytest suite --quiet", "pytest suite --edited"),
    )
    .unwrap();
    denied(
        command_preview(),
        "no longer matches the committed checkpoint",
    );
    fs::write(&source, &rows).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&checked(command_preview())).unwrap(),
        json!({"recorded_invocation":["/bin/bash","-lc","pytest suite --quiet"]})
    );
    let revoke_command = || {
        checked(run(&[
            "content",
            "revoke",
            "--db",
            db_arg,
            "--source-id",
            "harness.codex",
            "--kind",
            "codex.command_detail",
        ]))
    };
    revoke_command();
    denied(command_preview(), "requires approval");
    // A fresh process re-approval re-enables the exact proven occurrence, and
    // another process revocation denies the same selection again.
    grant("codex.command_detail");
    assert_eq!(
        serde_json::from_str::<Value>(&checked(command_preview())).unwrap(),
        json!({"recorded_invocation":["/bin/bash","-lc","pytest suite --quiet"]})
    );
    revoke_command();
    denied(command_preview(), "requires approval");
    assert_eq!(
        serde_json::from_str::<Value>(&checked(preview())).unwrap(),
        details
    );
    {
        for path in ["fixture/path.txt", "fixture/new.txt"] {
            let results = records(investigate(path));
            let found = &results[0];
            assert_eq!(found["type"], "match");
            assert_eq!(found["excerpt"], path);
            assert_eq!(found["scope"]["turn_id"], "turn-first");
            assert_eq!(results[1]["matched"], 1);
            let reference = found["source_reference"].as_str().unwrap();
            assert!(!reference.contains(path));
            let source = records(run(&[
                "investigate",
                "source",
                found["event_id"].as_str().unwrap(),
                "--reference",
                reference,
                "--db",
                db_arg,
                "--config",
                config_arg,
            ]));
            assert_eq!(source[0]["evidence"], details);
        }
        let wrong_case = records(investigate("Fixture/new.txt"));
        assert_eq!(wrong_case.len(), 1);
        assert_eq!(wrong_case[0]["matched"], 0);
        let blocked_commands = find_command("pytest suite", db_arg);
        assert_eq!(blocked_commands.len(), 1);
        assert_eq!(blocked_commands[0]["matched"], 0);
        let candidates = records(run(&[
            "investigate",
            "failures",
            "--db",
            db_arg,
            "--kind",
            "tool",
        ]));
        assert_eq!(candidates.len(), 4);
        assert!(!json!(candidates).to_string().contains("failure-sentinel"));
        assert!(!json!(candidates).to_string().contains("cargo check"));
        assert!(
            candidates[..3]
                .iter()
                .all(|record| record["reported_result"] == "failed")
        );
        let metadata_reference = |turn: &str| {
            let candidate = candidates
                .iter()
                .find(|row| row["identity"]["turn_id"] == turn)
                .unwrap();
            (
                candidate["position"]["event_id"].as_str().unwrap(),
                candidate["source_reference"].as_str().unwrap(),
            )
        };
        let (failed_event, failed_reference) = metadata_reference("turn-reported-fail");
        denied(
            command_source(failed_event, failed_reference, db_arg),
            "Permission required",
        );
        assert_eq!(failed_command("cargo check")[0]["matched"], 0);
        grant("codex.command_detail");
        let confirmed = records(command_source(failed_event, failed_reference, db_arg));
        assert_eq!(confirmed[0]["confirmed_failure"], true);
        assert_eq!(
            confirmed[0]["evidence"],
            json!({"recorded_invocation": "cargo check"})
        );
        for turn in ["turn-informational", "turn-conflicting"] {
            let (candidate, reference) = metadata_reference(turn);
            denied(
                command_source(candidate, reference, db_arg),
                "source evidence is unavailable",
            );
        }
        let confirmed_matches = failed_command("cargo check");
        assert_eq!(confirmed_matches.len(), 2);
        assert_eq!(confirmed_matches[0]["confirmed_failure"], true);
        assert_eq!(confirmed_matches[0]["event_id"], failed_event);
        assert_eq!(failed_command("rg failure-sentinel")[0]["matched"], 0);
        let matches = find_command("PYTEST suite", db_arg);
        assert_eq!(matches.len(), 2);
        assert_eq!(
            matches[0]["recorded_invocation"],
            json!(["/bin/bash", "-lc", "pytest suite --quiet"])
        );
        assert_eq!(matches[0]["scope"]["turn_id"], "turn-command");
        assert!(!matches[0].to_string().contains("private stdout"));
        assert!(!matches[0].to_string().contains("fixture-private-value"));
        let event = matches[0]["event_id"].as_str().unwrap();
        let reference = matches[0]["source_reference"].as_str().unwrap();
        assert!(!reference.contains("pytest suite"));
        assert_eq!(
            records(command_source(event, reference, db_arg))[0]["evidence"],
            json!({"recorded_invocation": ["/bin/bash", "-lc", "pytest suite --quiet"]})
        );
        let text = find_command("cargo test", db_arg);
        assert_eq!(text[0]["recorded_invocation"], "cargo test --lib");
        denied(
            command_source(text[0]["event_id"].as_str().unwrap(), reference, db_arg),
            "selected occurrence",
        );
        let base: Value = serde_json::from_str(reference).unwrap();
        for (field, altered) in [
            ("operation_id", json!("another-operation")),
            ("scope", {
                let mut scope = base["scope"].clone();
                scope["turn_id"] = json!("turn-command-text");
                scope
            }),
        ] {
            let mut changed = base.clone();
            changed[field] = altered;
            denied(
                command_source(event, &changed.to_string(), db_arg),
                "source evidence is unavailable",
            );
        }
        let fallback = find_command("fallback fixture", db_arg);
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0]["matched"], 0);
        assert!(fallback[0]["unavailable_candidates"].as_u64().unwrap() >= 5);
        fs::write(
            &source,
            rows.replace("pytest suite --quiet", "pytest suite --edited"),
        )
        .unwrap();
        denied(
            command_source(event, reference, db_arg),
            "source evidence is unavailable",
        );
        fs::write(&source, &rows).unwrap();
        checked(run(&[
            "content",
            "revoke",
            "--db",
            db_arg,
            "--source-id",
            "harness.codex",
            "--kind",
            "codex.command_detail",
        ]));
        denied(
            command_source(failed_event, failed_reference, db_arg),
            "Permission required",
        );
        denied(
            command_source(event, reference, db_arg),
            "Permission required",
        );
        assert_eq!(find_command("pytest suite", db_arg)[0]["matched"], 0);
        let revoked_summary = records(run(&[
            "investigate",
            "failures",
            "--db",
            db_arg,
            "--kind",
            "tool",
        ]));
        assert!(
            revoked_summary
                .iter()
                .any(|row| row["position"]["event_id"] == failed_event
                    && row["reported_result"] == "failed")
        );
        assert!(!json!(revoked_summary).to_string().contains("cargo check"));
        assert_eq!(
            serde_json::from_str::<Value>(&checked(preview())).unwrap(),
            details
        );
        grant("codex.command_detail");
        denied(
            command_source(event, reference, db_arg),
            "source evidence is unavailable",
        );
        let bundle = scratch.0.join("bundle");
        let restored = scratch.0.join("restored");
        checked(run(&[
            "backup",
            "--db",
            db_arg,
            "--bundle",
            bundle.to_str().unwrap(),
        ]));
        checked(run(&[
            "restore",
            "--bundle",
            bundle.to_str().unwrap(),
            "--output",
            restored.to_str().unwrap(),
        ]));
        let restored_db = restored.join("history.sqlite");
        let restored_commands = find_command("pytest suite", restored_db.to_str().unwrap());
        assert_eq!(restored_commands.len(), 1);
        assert_eq!(restored_commands[0]["matched"], 0);
        denied(
            command_source(event, reference, restored_db.to_str().unwrap()),
            "another history",
        );
        denied(
            select(
                restored_db.to_str().unwrap(),
                "turn-first",
                "turn-first",
                "turn-first",
            ),
            "requires approval",
        );
        let restored_db_arg = restored_db.to_str().unwrap();
        checked(run(&[
            "content",
            "grant",
            "--db",
            restored_db_arg,
            "--config",
            config_arg,
            "--source-id",
            "harness.codex",
            "--kind",
            "codex.command_detail",
        ]));
        let current_matches = find_command("pytest suite", restored_db_arg);
        let current_reference = current_matches[0]["source_reference"].as_str().unwrap();
        assert_eq!(
            records(command_source(event, current_reference, restored_db_arg))[0]["evidence"],
            json!({"recorded_invocation": ["/bin/bash", "-lc", "pytest suite --quiet"]})
        );
        let mut stale_snapshot: Value = serde_json::from_str(current_reference).unwrap();
        assert!(
            stale_snapshot["position"]["snapshot_id"]
                .as_str()
                .unwrap()
                .starts_with("r1:")
        );
        let before_restore: Value = serde_json::from_str(reference).unwrap();
        stale_snapshot["position"]["snapshot_id"] =
            before_restore["position"]["snapshot_id"].clone();
        denied(
            command_source(event, &stale_snapshot.to_string(), restored_db_arg),
            "history snapshot belongs to a restored or replaced history",
        );
        let notes = ReviewLedger::open(restored_db)
            .unwrap()
            .decision_notes(&key)
            .unwrap();
        assert_eq!(notes[0].note, "Preserve review decision");
        assert_eq!(notes[0].version, session.review_version);
    }
    fs::write(&source, rows.replace("+second", "+edited")).unwrap();
    denied(preview(), "no longer matches the committed checkpoint");
    fs::write(&source, rows).unwrap();
    checked(run(&[
        "content",
        "revoke",
        "--db",
        db_arg,
        "--source-id",
        "harness.codex",
        "--kind",
        "codex.edit_detail",
    ]));
    denied(preview(), "requires approval");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn claude_edit_details_require_exact_occurrences_and_an_independent_approval() {
    let (Some(plugin_host), Some(adapter)) = (
        std::env::var_os("AGENTURM_RUNTIME_PLUGIN_HOST"),
        std::env::var_os("AGENTURM_RUNTIME_CLAUDE_ADAPTER"),
    ) else {
        eprintln!("skipping Claude edit proof: set plugin host and Claude adapter paths");
        return;
    };
    let scratch = Scratch::new();
    let adapter = pin_fixture_adapter(&scratch, &adapter);
    let source = scratch.0.join("claude-edits.jsonl");
    let config = scratch.0.join("sources.json");
    let db = scratch.0.join("history.sqlite");
    let catalog = scratch.0.join("catalog.json");
    let plugin_id = "example.rust-claude-harness";
    let assistant = |uuid: &str, second: u8, id: &str, name: &str, input: Value| {
        json!({
            "type":"assistant","sessionId":"claude-edit-fixture","uuid":uuid,
            "timestamp":format!("2026-11-20T12:00:0{second}Z"),
            "message":{"content":[{"type":"tool_use","id":id,"name":name,"input":input}]}
        })
    };
    let rows = [
        json!({"type":"summary","sessionId":"claude-edit-fixture"}),
        json!({"type":"user","sessionId":"claude-edit-fixture","uuid":"turn-1",
            "timestamp":"2026-11-20T12:00:00Z","message":{"content":"first synthetic handoff"}}),
        assistant(
            "write-row",
            1,
            "toolu_write",
            "Write",
            json!({"file_path":"fixture/created.txt","content":"first private content"}),
        ),
        json!({"type":"user","sessionId":"claude-edit-fixture","uuid":"turn-2",
            "timestamp":"2026-11-20T12:00:02Z","message":{"content":"second synthetic handoff"}}),
        assistant(
            "edit-row",
            3,
            "toolu_edit",
            "Edit",
            json!({"file_path":"fixture/lib.rs","old_string":"private old text","new_string":"private new text"}),
        ),
        assistant(
            "multiedit-row",
            4,
            "toolu_multi",
            "MultiEdit",
            json!({"file_path":"fixture/lib.rs","edits":[
                {"old_string":"private first old","new_string":"private first new"},
                {"old_string":"private second old","new_string":"private second new"},
            ]}),
        ),
        // A Write without a file path and a MultiEdit beyond the change
        // budget stay tool facts; neither earns an edit summary.
        assistant(
            "malformed-row",
            5,
            "toolu_bad",
            "Write",
            json!({"content":"private content without a path"}),
        ),
        assistant(
            "oversized-row",
            6,
            "toolu_many",
            "MultiEdit",
            json!({"file_path":"fixture/lib.rs",
                "edits":vec![json!({"old_string":"a","new_string":"b"}); 257]}),
        ),
        assistant(
            "big-row",
            7,
            "toolu_big",
            "Write",
            json!({"file_path":"fixture/big.txt","content":"x".repeat(3000)}),
        ),
        assistant(
            "mcp-row",
            8,
            "toolu_mcp",
            "mcp__fixture__lookup",
            json!({"query":"claude mcp private value"}),
        ),
    ]
    .map(|row| format!("{row}\n"))
    .concat();
    fs::write(&source, &rows).unwrap();
    fs::write(
        catalog.as_path(),
        json!({
            "version": 1,
            "plugins":[{
                "plugin_id":plugin_id, "adapter":adapter,
                "sha256":format!("{:x}", Sha256::digest(fs::read(&adapter).unwrap())),
                "protocol":1,"features":["source-adapter/1","configured-root/1"],
                "observation_format":"agenturm-observations/1"}],
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        config.as_path(),
        json!({
            "version":2, "plugin_host":PathBuf::from(plugin_host), "plugin_catalog":catalog,
            "sources":[{"plugin_id":plugin_id, "source_id":"harness.claude", "source_root":source}],
        })
        .to_string(),
    )
    .unwrap();
    let (db_arg, config_arg) = (db.to_str().unwrap(), config.to_str().unwrap());
    checked(run(&["collect", "--db", db_arg, "--config", config_arg]));
    let query = checked(run(&["query", "--db", db_arg]));
    for private in [
        "first private content",
        "private old text",
        "private first new",
        "fixture/created.txt",
        "fixture/lib.rs",
    ] {
        assert!(!query.contains(private));
    }
    let history: Value = serde_json::from_str(&query).unwrap();
    let operation = claude_operation_id;
    let observation = |kind: &str, id: &str| {
        history["observations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| {
                row["observation"]["kind"] == kind
                    && row["identity"]["operation_id"] == operation(id).as_str()
            })
            .cloned()
            .unwrap_or_else(|| panic!("{id} should record a {kind} observation"))
    };
    // Malformed and oversized tool_use blocks keep their tool fact only.
    assert_eq!(
        observation("tool", "toolu_bad")["observation"]["kind"],
        "tool"
    );
    assert_eq!(
        observation("tool", "toolu_many")["observation"]["kind"],
        "tool"
    );
    for id in ["toolu_bad", "toolu_many"] {
        assert!(
            !history["observations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["observation"]["kind"] == "file_edit"
                    && row["identity"]["operation_id"] == operation(id).as_str()),
            "{id} must not record an edit summary"
        );
    }
    let write = observation("file_edit", "toolu_write");
    let edit = observation("file_edit", "toolu_edit");
    let multiedit = observation("file_edit", "toolu_multi");
    let big = observation("file_edit", "toolu_big");
    let mcp = observation("mcp_call", "toolu_mcp");
    assert_eq!(write["observation"]["added"], 1);
    assert_eq!(edit["observation"]["updated"], 1);
    assert_eq!(multiedit["observation"]["updated"], 2);
    assert_eq!(write["identity"]["turn_id"], operation("turn-1").as_str());
    assert_eq!(edit["identity"]["turn_id"], operation("turn-2").as_str());

    let select = |db_path: &str, event: &Value, turn: &str, other: &Value| {
        run(&[
            "content",
            "preview",
            "--kind",
            "claude.edit_detail",
            "--source-id",
            "harness.claude",
            "--db",
            db_path,
            "--config",
            config_arg,
            "--session-id",
            "claude-edit-fixture",
            "--turn-id",
            turn,
            "--event-id",
            event["event_id"].as_str().unwrap(),
            "--revision",
            event["revision"].to_string().as_str(),
            "--operation-id",
            other["identity"]["operation_id"].as_str().unwrap(),
        ])
    };
    let grant = |kind: &str| {
        run(&[
            "content",
            "grant",
            "--db",
            db_arg,
            "--config",
            config_arg,
            "--source-id",
            "harness.claude",
            "--kind",
            kind,
        ])
    };
    let preview = |event: &Value| {
        select(
            db_arg,
            event,
            event["identity"]["turn_id"].as_str().unwrap(),
            event,
        )
    };
    let select_mcp = |event: &Value| {
        run(&[
            "content",
            "preview",
            "--kind",
            "claude.mcp_payload",
            "--source-id",
            "harness.claude",
            "--db",
            db_arg,
            "--config",
            config_arg,
            "--session-id",
            "claude-edit-fixture",
            "--turn-id",
            event["identity"]["turn_id"].as_str().unwrap(),
            "--event-id",
            event["event_id"].as_str().unwrap(),
            "--revision",
            event["revision"].to_string().as_str(),
            "--operation-id",
            event["identity"]["operation_id"].as_str().unwrap(),
        ])
    };
    denied(preview(&write), "requires approval");
    denied(select_mcp(&mcp), "requires approval");
    checked(grant("claude.edit_detail"));
    // One provider's kind flag never approves another provider's detail.
    denied(
        grant("codex.edit_detail"),
        "requires its matching pinned harness source",
    );
    for (event, expected) in [
        (
            &write,
            json!({"tool":"Write","file_path":"fixture/created.txt",
                "content":"first private content"}),
        ),
        (
            &edit,
            json!({"tool":"Edit","file_path":"fixture/lib.rs",
                "old_string":"private old text","new_string":"private new text"}),
        ),
        (
            &multiedit,
            json!({"tool":"MultiEdit","file_path":"fixture/lib.rs","edits":[
                {"old_string":"private first old","new_string":"private first new"},
                {"old_string":"private second old","new_string":"private second new"},
            ]}),
        ),
        (
            &big,
            json!({"tool":"Write","file_path":"fixture/big.txt",
                "content":"x".repeat(2048),"truncated":true}),
        ),
    ] {
        let revealed = checked(preview(event));
        assert_eq!(
            serde_json::from_str::<Value>(&revealed).unwrap(),
            expected.clone(),
            "unexpected detail for {}",
            event["event_id"]
        );
    }
    denied(
        select(db_arg, &write, operation("turn-2").as_str(), &write),
        "no verified detail",
    );
    denied(
        select(db_arg, &write, operation("turn-1").as_str(), &edit),
        "no verified detail",
    );
    // The malformed Write keeps a tool fact, but no edit detail exists for it.
    let malformed_tool = observation("tool", "toolu_bad");
    denied(
        select(
            db_arg,
            &malformed_tool,
            malformed_tool["identity"]["turn_id"].as_str().unwrap(),
            &malformed_tool,
        ),
        "no verified detail",
    );
    // Claude MCP detail requires its own approval rather than the edit grant.
    denied(select_mcp(&mcp), "requires approval");
    checked(grant("claude.mcp_payload"));
    let mut wrong = mcp.clone();
    wrong["identity"]["operation_id"] = json!("another-operation");
    denied(select_mcp(&wrong), "no verified payload");
    assert_eq!(
        serde_json::from_str::<Value>(&checked(select_mcp(&mcp))).unwrap(),
        json!({"arguments":{"query":"claude mcp private value"}})
    );
    fs::write(
        &source,
        rows.replace("first private content", "changed source content"),
    )
    .unwrap();
    denied(
        preview(&write),
        "no longer matches the committed checkpoint",
    );
    fs::write(&source, &rows).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&checked(preview(&write))).unwrap(),
        json!({"tool":"Write","file_path":"fixture/created.txt",
            "content":"first private content"})
    );
    checked(run(&[
        "content",
        "revoke",
        "--db",
        db_arg,
        "--source-id",
        "harness.claude",
        "--kind",
        "claude.edit_detail",
    ]));
    denied(preview(&write), "requires approval");
    checked(run(&[
        "content",
        "revoke",
        "--db",
        db_arg,
        "--source-id",
        "harness.claude",
        "--kind",
        "claude.mcp_payload",
    ]));
    denied(select_mcp(&mcp), "requires approval");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn claude_operation_id(id: &str) -> String {
    format!("{:x}", Sha256::digest(id.as_bytes()))[..32].to_owned()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn opencode_patch_paths_require_committed_content_and_separate_approval() {
    let (Some(plugin_host), Some(adapter)) = (
        std::env::var_os("AGENTURM_RUNTIME_PLUGIN_HOST"),
        std::env::var_os("AGENTURM_RUNTIME_OPENCODE_ADAPTER"),
    ) else {
        eprintln!("set plugin host and OpenCode adapter paths to run the process proof");
        return;
    };
    let scratch = Scratch::new();
    let adapter = pin_fixture_adapter(&scratch, &adapter);
    let source = scratch.0.join("native.db");
    let db = scratch.0.join("history.sqlite");
    let config = scratch.0.join("sources.json");
    let catalog = scratch.0.join("catalog.json");
    let native = rusqlite::Connection::open(&source).unwrap();
    native.execute_batch(
        "CREATE TABLE session_v2(id TEXT PRIMARY KEY,time_created INTEGER,time_updated INTEGER);
         CREATE TABLE session_message(id TEXT,session_id TEXT,type TEXT,seq INTEGER,time_created INTEGER,time_updated INTEGER,data TEXT);
         CREATE TABLE session_part(message_id TEXT,session_id TEXT,ordinal INTEGER,type TEXT,call_id TEXT,time_created INTEGER,time_updated INTEGER,data TEXT);
         CREATE TABLE part(id TEXT,message_id TEXT,session_id TEXT,time_created INTEGER,time_updated INTEGER,data TEXT);
         INSERT INTO session_v2 VALUES('ses_fixture',1,40);
         INSERT INTO session_message VALUES
           ('msg_open','ses_fixture','idle',1,1,1,'{\"outcome\":\"succeeded\"}'),
           ('msg_user','ses_fixture','user',2,10,10,'{\"text\":\"private synthetic prompt\"}'),
           ('msg_edit','ses_fixture','assistant',3,20,20,'{}'),
           ('msg_end','ses_fixture','idle',4,30,30,'{\"outcome\":\"succeeded\"}');
         INSERT INTO part VALUES('prt_edit','msg_edit','ses_fixture',20,20,
           '{\"type\":\"patch\",\"files\":[\"fixture/private-a.rs\",\"fixture/private-b.rs\"],\"hash\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}');"
    ).unwrap();
    native
        .execute(
            "UPDATE session_v2 SET time_updated=?1",
            [std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64],
        )
        .unwrap();
    drop(native);
    fs::write(
        &catalog,
        json!({"version":1,"plugins":[{
            "plugin_id":"example.rust-opencode-harness","adapter":adapter,
            "sha256":format!("{:x}", Sha256::digest(fs::read(&adapter).unwrap())),
            "protocol":1,"features":["source-adapter/1","configured-root/1"],
            "observation_format":"agenturm-observations/1"
        }]})
        .to_string(),
    )
    .unwrap();
    fs::write(&config,json!({"version":2,"plugin_host":PathBuf::from(plugin_host),"plugin_catalog":catalog,
        "sources":[{"plugin_id":"example.rust-opencode-harness","source_id":"harness.opencode","source_root":source}]
    }).to_string()).unwrap();
    let (db_arg, config_arg) = (db.to_str().unwrap(), config.to_str().unwrap());
    let collect = || checked(run(&["collect", "--db", db_arg, "--config", config_arg]));
    let history =
        || -> Value { serde_json::from_str(&checked(run(&["query", "--db", db_arg]))).unwrap() };
    let select_change = |history: &Value| -> Value {
        history["observations"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["observation"]["kind"] == "file_change")
            .max_by_key(|row| row["revision"].as_u64())
            .unwrap()
            .clone()
    };
    collect();
    let first_history = history();
    let first = select_change(&first_history);
    for private in [
        "fixture/private-a.rs",
        "fixture/private-b.rs",
        "private synthetic prompt",
    ] {
        assert!(!first_history.to_string().contains(private));
    }
    assert_eq!(first["observation"]["files"], 2);
    assert_eq!(first["observation"]["digest"].as_str().unwrap().len(), 64);
    let preview = |event: &Value, turn: &str, session: &str| {
        run(&[
            "content",
            "preview",
            "--kind",
            "opencode.edit_detail",
            "--db",
            db_arg,
            "--config",
            config_arg,
            "--source-id",
            "harness.opencode",
            "--session-id",
            session,
            "--turn-id",
            turn,
            "--operation-id",
            event["identity"]["operation_id"].as_str().unwrap(),
            "--event-id",
            event["event_id"].as_str().unwrap(),
            "--revision",
            &event["revision"].to_string(),
        ])
    };
    let reveal = |event: &Value| {
        preview(
            event,
            event["identity"]["turn_id"].as_str().unwrap(),
            "ses_fixture",
        )
    };
    let grant = |kind: &str| {
        run(&[
            "content",
            "grant",
            "--kind",
            kind,
            "--source-id",
            "harness.opencode",
            "--db",
            db_arg,
            "--config",
            config_arg,
        ])
    };
    denied(reveal(&first), "requires approval");
    checked(grant("opencode.edit_detail"));
    denied(
        grant("codex.edit_detail"),
        "requires its matching pinned harness source",
    );
    let expected =
        json!({"files":["fixture/private-a.rs","fixture/private-b.rs"],"reported_files":2});
    assert_eq!(
        serde_json::from_str::<Value>(&checked(reveal(&first))).unwrap(),
        expected
    );
    // Review and broker delivery use this same VerifiedEdit proof shape.
    {
        let matches = records(run(&[
            "investigate",
            "path",
            "fixture/private-a.rs",
            "--db",
            db_arg,
            "--config",
            config_arg,
            "--source-id",
            "harness.opencode",
            "--session-id",
            "ses_fixture",
        ]));
        assert_eq!(matches[0]["type"], "match");
        assert_eq!(matches[0]["event_id"], first["event_id"]);
        let source_detail = records(run(&[
            "investigate",
            "source",
            first["event_id"].as_str().unwrap(),
            "--reference",
            matches[0]["source_reference"].as_str().unwrap(),
            "--db",
            db_arg,
            "--config",
            config_arg,
        ]));
        assert_eq!(
            source_detail[0]["evidence"],
            json!({"provider_detail":{"provider":"open_code","detail":expected}})
        );
    }
    denied(
        preview(&first, "different-turn", "ses_fixture"),
        "no verified detail",
    );
    denied(
        preview(
            &first,
            first["identity"]["turn_id"].as_str().unwrap(),
            "ses_sibling",
        ),
        "no verified detail",
    );
    // Advance the source cursor WITHOUT re-admitting the selected patch. Its
    // retained record commitment remains sufficient, independently of prompt proofs.
    let native = rusqlite::Connection::open(&source).unwrap();
    native
        .execute(
            "INSERT INTO session_message VALUES('msg_later','ses_fixture','user',5,40,40,'{}')",
            [],
        )
        .unwrap();
    drop(native);
    collect();
    let second = select_change(&history());
    assert_eq!(
        serde_json::from_str::<Value>(&checked(reveal(&second))).unwrap(),
        expected
    );
    // Neither the native hash nor its timestamp changes in this attack.
    let native = rusqlite::Connection::open(&source).unwrap();
    native
        .execute(
            "UPDATE part SET data=replace(data,'private-a.rs','rewritten.rs')",
            [],
        )
        .unwrap();
    native
        .execute("UPDATE session_v2 SET time_updated=time_updated+1", [])
        .unwrap();
    drop(native);
    denied(reveal(&second), "no verified detail");
    collect();
    let current = select_change(&history());
    assert!(current["revision"].as_u64().unwrap() > second["revision"].as_u64().unwrap());
    denied(reveal(&second), "no verified detail");
    assert_eq!(
        serde_json::from_str::<Value>(&checked(reveal(&current))).unwrap(),
        json!({"files":["fixture/rewritten.rs","fixture/private-b.rs"],"reported_files":2})
    );
    let native = rusqlite::Connection::open(&source).unwrap();
    let long_path = format!("fixture/{}", "x".repeat(1000));
    native
        .execute(
            "UPDATE part SET data=?1",
            [json!({"type":"patch","files":[long_path],"hash":"a".repeat(40)}).to_string()],
        )
        .unwrap();
    native
        .execute("UPDATE session_v2 SET time_updated=time_updated+1", [])
        .unwrap();
    drop(native);
    collect();
    let long = select_change(&history());
    let revealed: Value = serde_json::from_str(&checked(reveal(&long))).unwrap();
    assert_eq!(revealed["files"][0].as_str().unwrap().len(), 512);
    assert_eq!(revealed["truncated"], true);
    let native = rusqlite::Connection::open(&source).unwrap();
    native
        .execute(
            "UPDATE part SET data=?1",
            [
                json!({"type":"patch","files":["fixture/unsafe\u{1b}.rs"],"hash":"a".repeat(40)})
                    .to_string(),
            ],
        )
        .unwrap();
    native
        .execute("UPDATE session_v2 SET time_updated=time_updated+1", [])
        .unwrap();
    drop(native);
    collect();
    let unsafe_change = select_change(&history());
    denied(reveal(&unsafe_change), "no verified detail");
    checked(run(&[
        "content",
        "revoke",
        "--kind",
        "opencode.edit_detail",
        "--source-id",
        "harness.opencode",
        "--db",
        db_arg,
    ]));
    denied(reveal(&unsafe_change), "requires approval");
    checked(run(&[
        "content",
        "grant",
        "--source-id",
        "harness.opencode",
        "--db",
        db_arg,
        "--config",
        config_arg,
    ]));
    denied(reveal(&unsafe_change), "requires approval");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn pi_edit_and_mcp_details_require_independent_grants_and_preserve_local_prompts() {
    let (Some(plugin_host), Some(adapter)) = (
        std::env::var_os("AGENTURM_RUNTIME_PLUGIN_HOST"),
        std::env::var_os("AGENTURM_RUNTIME_PI_ADAPTER"),
    ) else {
        eprintln!("skipping Pi private operation proof: set plugin host and Pi adapter paths");
        return;
    };
    let scratch = Scratch::new();
    let adapter = pin_fixture_adapter(&scratch, &adapter);
    let source = scratch.0.join("pi-operations.jsonl");
    let config = scratch.0.join("sources.json");
    let db = scratch.0.join("history.sqlite");
    let catalog = scratch.0.join("catalog.json");
    let plugin_id = "example.rust-pi-harness";
    let rows = concat!(
        r#"{"type":"session","id":"pi-op-fixture"}"#,
        "\n",
        r#"{"type":"message","id":"turn-user","timestamp":"2026-11-20T12:00:00Z","message":{"role":"user","content":"pi local prompt canary"}}"#,
        "\n",
        r#"{"type":"message","id":"assistant-tools","timestamp":"2026-11-20T12:00:01Z","message":{"role":"assistant","content":[{"type":"toolCall","id":"call_edit|fc_edit","name":"edit","arguments":{"path":"fixture/pi.rs","oldText":"pi old value","newText":"pi new value"}},{"type":"toolCall","id":"call_mcp|ctc_mcp","name":"mcp__fixture__lookup","arguments":{"query":"pi mcp lookup value"}}]}}"#,
        "\n",
    );
    fs::write(&source, rows).unwrap();
    fs::write(
        catalog.as_path(),
        json!({
            "version": 1,
            "plugins":[{
                "plugin_id":plugin_id, "adapter":adapter,
                "sha256":format!("{:x}", Sha256::digest(fs::read(&adapter).unwrap())),
                "protocol":1,"features":["source-adapter/1","configured-root/1"],
                "observation_format":"agenturm-observations/1"}],
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        config.as_path(),
        json!({
            "version":2, "plugin_host":PathBuf::from(plugin_host), "plugin_catalog":catalog,
            "sources":[{"plugin_id":plugin_id, "source_id":"harness.pi", "source_root":source}],
        })
        .to_string(),
    )
    .unwrap();
    let (db_arg, config_arg) = (db.to_str().unwrap(), config.to_str().unwrap());
    let binding: Value = serde_json::from_str(&checked(run(&[
        "content",
        "binding",
        "--config",
        config_arg,
        "--source-id",
        "harness.pi",
    ])))
    .unwrap();
    assert_eq!(binding["source_id"], "harness.pi");
    assert_eq!(binding["kind"], "pi.user_text");
    assert_eq!(binding["source_fingerprint"].as_array().unwrap().len(), 32);
    assert!(!binding.to_string().contains("pi local prompt canary"));
    checked(run(&["collect", "--db", db_arg, "--config", config_arg]));
    let query = checked(run(&["query", "--db", db_arg]));
    for private in [
        "pi old value",
        "pi new value",
        "fixture/pi.rs",
        "pi mcp lookup value",
        "pi local prompt canary",
    ] {
        assert!(!query.contains(private), "query leaked {private}");
    }
    let history: Value = serde_json::from_str(&query).unwrap();
    let edit = history["observations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["observation"]["kind"] == "file_change")
        .unwrap()
        .clone();
    let mcp = history["observations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["observation"]["kind"] == "tool" && row["observation"]["category"] == "mcp")
        .unwrap()
        .clone();
    let preview_operation = |kind: &str, row: &Value| {
        let revision = row["revision"].to_string();
        run(&[
            "content",
            "preview",
            "--kind",
            kind,
            "--source-id",
            "harness.pi",
            "--db",
            db_arg,
            "--config",
            config_arg,
            "--session-id",
            "pi-op-fixture",
            "--turn-id",
            row["identity"]["turn_id"].as_str().unwrap(),
            "--event-id",
            row["event_id"].as_str().unwrap(),
            "--revision",
            revision.as_str(),
            "--operation-id",
            row["identity"]["operation_id"].as_str().unwrap(),
        ])
    };
    let grant = |kind: &str| {
        run(&[
            "content",
            "grant",
            "--db",
            db_arg,
            "--config",
            config_arg,
            "--source-id",
            "harness.pi",
            "--kind",
            kind,
        ])
    };
    let revoke = |kind: &str| {
        run(&[
            "content",
            "revoke",
            "--db",
            db_arg,
            "--source-id",
            "harness.pi",
            "--kind",
            kind,
        ])
    };
    let local_prompt = || {
        let listed = checked(run(&[
            "content",
            "list",
            "--db",
            db_arg,
            "--source-id",
            "harness.pi",
            "--config",
            config_arg,
            "--session-id",
            "pi-op-fixture",
        ]));
        let references: Value = serde_json::from_str(&listed).unwrap();
        let rows = references.as_array().unwrap();
        assert_eq!(rows.len(), 1);
        let revealed = checked(run(&[
            "content",
            "preview",
            "--db",
            db_arg,
            "--source-id",
            "harness.pi",
            "--config",
            config_arg,
            "--session-id",
            "pi-op-fixture",
            "--event-id",
            rows[0]["event_id"].as_str().unwrap(),
            "--revision",
            &rows[0]["revision"].to_string(),
        ]));
        assert_eq!(
            serde_json::from_str::<String>(&revealed).unwrap(),
            "pi local prompt canary"
        );
    };
    local_prompt();

    denied(
        preview_operation("pi.edit_detail", &edit),
        "requires approval",
    );
    denied(
        preview_operation("pi.mcp_payload", &mcp),
        "requires approval",
    );
    checked(grant("pi.edit_detail"));
    denied(
        grant("codex.edit_detail"),
        "requires its matching pinned harness source",
    );
    // Edits and MCP payloads keep separate grants.
    denied(
        preview_operation("pi.mcp_payload", &mcp),
        "requires approval",
    );
    let mut wrong = edit.clone();
    wrong["identity"]["operation_id"] = json!("another-operation");
    denied(
        preview_operation("pi.edit_detail", &wrong),
        "no verified detail",
    );
    let mut wrong_turn = edit.clone();
    wrong_turn["identity"]["turn_id"] = json!("another-turn");
    denied(
        preview_operation("pi.edit_detail", &wrong_turn),
        "no verified detail",
    );
    let revealed = checked(preview_operation("pi.edit_detail", &edit));
    assert_eq!(
        serde_json::from_str::<Value>(&revealed).unwrap(),
        json!({
            "tool":"edit",
            "path":"fixture/pi.rs",
            "oldText":"pi old value",
            "newText":"pi new value",
        })
    );
    assert!(!revealed.contains("pi local prompt canary"));
    local_prompt();
    checked(revoke("pi.edit_detail"));
    denied(
        preview_operation("pi.edit_detail", &edit),
        "requires approval",
    );
    local_prompt();

    checked(grant("pi.mcp_payload"));
    let mut wrong = mcp.clone();
    wrong["identity"]["operation_id"] = json!("another-operation");
    denied(
        preview_operation("pi.mcp_payload", &wrong),
        "no verified payload",
    );
    let revealed = checked(preview_operation("pi.mcp_payload", &mcp));
    assert_eq!(
        serde_json::from_str::<Value>(&revealed).unwrap(),
        json!({"arguments":{"query":"pi mcp lookup value"}})
    );
    assert!(!revealed.contains("pi local prompt canary"));
    local_prompt();
    checked(revoke("pi.mcp_payload"));
    denied(
        preview_operation("pi.mcp_payload", &mcp),
        "requires approval",
    );
    local_prompt();
}

#[test]
fn claude_and_kiro_preview_the_exact_native_user_rows() {
    for (kind, session, member, rows) in [
        (
            "claude",
            "claude-fixture",
            "session.jsonl",
            concat!(
                r#"{"type":"summary","sessionId":"claude-fixture"}"#,
                "\n",
                r#"{"type":"user","sessionId":"claude-fixture","uuid":"prompt-1","timestamp":"2026-11-20T12:00:00Z","message":{"content":"review synthetic handoff"}}"#,
                "\n",
                r#"{"type":"user","sessionId":"claude-fixture","uuid":"meta","isMeta":true,"timestamp":"2026-11-20T12:00:01Z","message":{"content":"synthetic metadata"}}"#,
                "\n",
            ),
        ),
        (
            "kiro",
            "sess_kiro_fixture",
            "sess_kiro_fixture/messages.jsonl",
            concat!(
                r#"{"id":"prompt-1","timestamp":"2026-11-20T12:00:00Z","payload":{"type":"user","content":"review synthetic handoff"}}"#,
                "\n",
                r#"{"id":"steer","timestamp":"2026-11-20T12:00:01Z","payload":{"type":"user","source":"steer","content":"synthetic steering"}}"#,
                "\n",
            ),
        ),
    ] {
        let (Some(plugin_host), Some(adapter)) = (
            std::env::var_os("AGENTURM_RUNTIME_PLUGIN_HOST"),
            std::env::var_os(format!(
                "AGENTURM_RUNTIME_{}_ADAPTER",
                kind.to_ascii_uppercase()
            )),
        ) else {
            eprintln!("skipping {kind} prompt process test: set the plugin host and adapter paths");
            continue;
        };
        let scratch = Scratch::new();
        let adapter = pin_fixture_adapter(&scratch, &adapter);
        let source = scratch.0.join(member);
        let config = scratch.0.join("config.json");
        let database = scratch.0.join("history.sqlite");
        let catalog = scratch.0.join("catalog.json");
        let plugin_id = format!("example.rust-{kind}-harness");
        let source_id = format!("harness.{kind}");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(&source, rows).unwrap();
        fs::write(
            &catalog,
            serde_json::to_vec(&json!({
                "version": 1,
                "plugins": [{
                    "plugin_id": plugin_id,
                    "adapter": &adapter,
                    "sha256": format!("{:x}", Sha256::digest(fs::read(&adapter).unwrap())),
                    "protocol": 1,
                    "features": ["source-adapter/1", "configured-root/1"],
                    "observation_format": "agenturm-observations/1",
                }],
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(&config, serde_json::to_vec(&json!({
            "version": 2,
            "plugin_host": PathBuf::from(plugin_host),
            "plugin_catalog": catalog,
            "sources": [{"plugin_id": plugin_id, "source_root": source, "source_id": source_id}],
        })).unwrap()).unwrap();
        let (config_arg, db_arg) = (config.to_str().unwrap(), database.to_str().unwrap());
        assert!(
            checked(run(&["collect", "--config", config_arg, "--db", db_arg]))
                .contains("ACK sent=true")
        );
        let content = |action: &str, args: &[&str]| {
            let mut command = vec!["content", action, "--db", db_arg, "--source-id", &source_id];
            command.extend_from_slice(args);
            run(&command)
        };
        let list = || content("list", &["--config", config_arg, "--session-id", session]);
        checked(content("revoke", &[]));
        let references = serde_json::from_str::<Value>(&checked(list())).unwrap();
        let rows = references.as_array().unwrap();
        assert_eq!(
            rows.len(),
            1,
            "{kind} should show only the exact eligible user row"
        );
        let event_id = rows[0]["event_id"].as_str().unwrap();
        let revision = rows[0]["revision"].as_u64().unwrap();
        assert_eq!(revision > 0, kind == "claude");
        let preview = checked(content(
            "preview",
            &[
                "--config",
                config_arg,
                "--event-id",
                event_id,
                "--revision",
                &revision.to_string(),
            ],
        ));
        assert_eq!(preview, "\"review synthetic handoff\"\n");
        checked(content("revoke", &[]));
        assert_eq!(
            serde_json::from_str::<Value>(&checked(list())).unwrap(),
            references
        );
    }
}

#[test]
fn configured_p003_prompt_history_matches_all_five_providers() {
    let Some(binaries) = prompt_fixtures::runtime_binaries() else {
        eprintln!(
            "skipping five-provider prompt history: set the plugin host and all five adapter paths"
        );
        return;
    };
    let fixture = macos_fixtures::FixtureRoot::build();
    prompt_fixtures::add_assistant_tool_sentinels(&fixture);
    for provider in prompt_fixtures::PROVIDERS {
        assert!(
            prompt_fixtures::source_contains_noise(&fixture, provider),
            "{provider} source must carry assistant/tool sentinels"
        );
    }
    let (config, database) = prompt_fixtures::write_all_provider_collection(&fixture, &binaries);
    let (config_arg, db_arg) = (
        config.to_str().expect("UTF-8 prompt config"),
        database.to_str().expect("UTF-8 prompt database"),
    );
    let home = fixture.home();
    let collection = run_isolated(&home, &["collect", "--config", config_arg, "--db", db_arg]);
    let collected = checked(collection);
    assert!(collected.contains("ACK sent=true"), "{collected}");
    for entry in fixture.providers() {
        assert!(
            collected.contains(&format!("{}: committed", entry.source_id)),
            "missing committed source {} in {collected}",
            entry.source_id
        );
    }
    let query = checked(run_isolated(&home, &["query", "--db", db_arg]));
    for entry in fixture.providers() {
        let (assistant, tool) = prompt_fixtures::assistant_tool_sentinels(entry.provider);
        for private in [entry.prompt, assistant, tool] {
            assert!(
                !query.contains(private),
                "{} leaked into query output: {private}",
                entry.provider
            );
        }
    }

    let entries = fixture.providers();
    assert_eq!(entries.len(), 5);
    for entry in &entries {
        let (assistant, tool) = prompt_fixtures::assistant_tool_sentinels(entry.provider);
        let content = |action: &str, extra: &[&str]| {
            let mut args = vec![
                "content",
                action,
                "--db",
                db_arg,
                "--source-id",
                entry.source_id,
            ];
            args.extend_from_slice(extra);
            run_isolated(&home, &args)
        };
        // Prompt history stays grant-free after an explicit source approval
        // revocation for every provider.
        assert_eq!(
            checked(content("revoke", &[])),
            "Content preview approval is revoked.\n"
        );
        let listed = checked(content(
            "list",
            &["--config", config_arg, "--session-id", entry.session_id],
        ));
        for private in [entry.prompt, assistant, tool] {
            assert!(
                !listed.contains(private),
                "{} list leaked {private}",
                entry.provider
            );
        }
        let references: Value = serde_json::from_str(&listed).unwrap();
        let rows = references.as_array().unwrap();
        assert_eq!(rows.len(), 1, "{} exact prompt row", entry.provider);
        let event_id = rows[0]["event_id"].as_str().unwrap();
        let revision = rows[0]["revision"].to_string();
        let selection = [
            "--config",
            config_arg,
            "--event-id",
            event_id,
            "--revision",
            revision.as_str(),
            "--session-id",
            entry.session_id,
        ];
        let revealed = checked(content("preview", &selection));
        assert_eq!(
            revealed,
            format!(
                "{}\n",
                serde_json::to_string(entry.prompt).expect("encode expected prompt")
            ),
            "{} exact user prompt reveal",
            entry.provider
        );
        assert!(!revealed.contains(assistant));
        assert!(!revealed.contains(tool));

        // Empty scope stays an empty successful list, distinct from denial.
        assert_eq!(
            checked(content(
                "list",
                &["--config", config_arg, "--session-id", "empty-session-003"],
            )),
            "[]\n",
            "{} empty scope",
            entry.provider
        );
        let mut wrong_scope = selection.to_vec();
        let last = wrong_scope.len() - 1;
        wrong_scope[last] = "empty-session-003";
        denied(
            content("preview", &wrong_scope),
            "selected revision is unavailable",
        );

        // The same event under another source owner is denied, including the
        // duplicate session ID shared by Codex and Claude.
        let other = if entry.provider == "codex" {
            "claude"
        } else {
            "codex"
        };
        let other_source = fixture.provider(other).source_id;
        let mut wrong_owner = vec![
            "content",
            "preview",
            "--db",
            db_arg,
            "--source-id",
            other_source,
        ];
        wrong_owner.extend_from_slice(&selection);
        denied(
            run_isolated(&home, &wrong_owner),
            "selected revision is unavailable",
        );
        if entry.provider != "codex" && entry.provider != "claude" {
            let wrong_source_list = run_isolated(
                &home,
                &[
                    "content",
                    "list",
                    "--db",
                    db_arg,
                    "--source-id",
                    other_source,
                    "--config",
                    config_arg,
                    "--session-id",
                    entry.session_id,
                ],
            );
            assert_eq!(
                checked(wrong_source_list),
                "[]\n",
                "{} session ID belongs only to its source",
                entry.provider
            );
        }
    }
}

#[test]
fn configured_prompt_history_handles_write_after_cursor_missing_and_replaced_sources() {
    let Some(binaries) = prompt_fixtures::runtime_binaries() else {
        eprintln!(
            "skipping prompt source mutations: set the plugin host and all five adapter paths"
        );
        return;
    };
    let fixture = macos_fixtures::FixtureRoot::build();
    prompt_fixtures::add_assistant_tool_sentinels(&fixture);
    let (config, database) = prompt_fixtures::write_all_provider_collection(&fixture, &binaries);
    let (config_arg, db_arg) = (
        config.to_str().expect("UTF-8 prompt config"),
        database.to_str().expect("UTF-8 prompt database"),
    );
    let home = fixture.home();
    assert!(
        checked(run_isolated(
            &home,
            &["collect", "--config", config_arg, "--db", db_arg]
        ))
        .contains("ACK sent=true")
    );
    let entries = fixture.providers();

    for entry in &entries {
        let (assistant, tool) = prompt_fixtures::assistant_tool_sentinels(entry.provider);
        prompt_fixtures::append_later_user_prompt(
            &fixture,
            entry.provider,
            &prompt_fixtures::later_prompt(entry.provider),
        );
        // The uncommitted tail sits after the committed cursor: the retained
        // prompt still lists and reveals exactly without silently including it.
        let listed = checked(run_isolated(
            &home,
            &[
                "content",
                "list",
                "--db",
                db_arg,
                "--source-id",
                entry.source_id,
                "--config",
                config_arg,
                "--session-id",
                entry.session_id,
            ],
        ));
        let references: Value = serde_json::from_str(&listed).unwrap();
        let rows = references.as_array().unwrap();
        assert_eq!(
            rows.len(),
            1,
            "{} write after cursor must not alter the committed page",
            entry.provider
        );
        let preview = |row: &Value| {
            checked(run_isolated(
                &home,
                &[
                    "content",
                    "preview",
                    "--db",
                    db_arg,
                    "--source-id",
                    entry.source_id,
                    "--config",
                    config_arg,
                    "--event-id",
                    row["event_id"].as_str().unwrap(),
                    "--revision",
                    &row["revision"].to_string(),
                    "--session-id",
                    entry.session_id,
                ],
            ))
        };
        let before: String = serde_json::from_str(&preview(&rows[0])).unwrap();
        assert_eq!(before, entry.prompt, "{}", entry.provider);
        assert!(!before.contains(assistant) && !before.contains(tool));
        assert!(
            !listed.contains(&prompt_fixtures::later_prompt(entry.provider)),
            "{} uncollected tail leaked into list",
            entry.provider
        );
    }
    assert!(
        checked(run_isolated(
            &home,
            &["collect", "--config", config_arg, "--db", db_arg]
        ))
        .contains("ACK sent=true")
    );
    for entry in &entries {
        let (assistant, tool) = prompt_fixtures::assistant_tool_sentinels(entry.provider);
        let listed = checked(run_isolated(
            &home,
            &[
                "content",
                "list",
                "--db",
                db_arg,
                "--source-id",
                entry.source_id,
                "--config",
                config_arg,
                "--session-id",
                entry.session_id,
            ],
        ));
        let references: Value = serde_json::from_str(&listed).unwrap();
        let rows = references.as_array().unwrap();
        assert_eq!(
            rows.len(),
            2,
            "{} later user row admitted after re-collect",
            entry.provider
        );
        let mut revealed = Vec::new();
        for row in rows {
            let text: String = serde_json::from_str(&checked(run_isolated(
                &home,
                &[
                    "content",
                    "preview",
                    "--db",
                    db_arg,
                    "--source-id",
                    entry.source_id,
                    "--config",
                    config_arg,
                    "--event-id",
                    row["event_id"].as_str().unwrap(),
                    "--revision",
                    &row["revision"].to_string(),
                    "--session-id",
                    entry.session_id,
                ],
            )))
            .unwrap();
            assert!(!text.contains(assistant) && !text.contains(tool));
            revealed.push(text);
        }
        let later = prompt_fixtures::later_prompt(entry.provider);
        let mut expected = vec![entry.prompt.to_owned(), later];
        expected.sort();
        revealed.sort();
        assert_eq!(revealed, expected, "{}", entry.provider);
    }

    // Replace every configured source with a fresh inode holding the same
    // synthetic content; all retained prompt references must revalidate.
    for entry in &entries {
        prompt_fixtures::replace_source(&fixture, entry.provider);
    }
    for entry in &entries {
        let (assistant, tool) = prompt_fixtures::assistant_tool_sentinels(entry.provider);
        let list = run_isolated(
            &home,
            &[
                "content",
                "list",
                "--db",
                db_arg,
                "--source-id",
                entry.source_id,
                "--config",
                config_arg,
                "--session-id",
                entry.session_id,
            ],
        );
        assert!(
            !list.status.success(),
            "{} replaced source list",
            entry.provider
        );
        assert!(list.stdout.is_empty());
        let errors = String::from_utf8(list.stderr).unwrap();
        assert!(
            errors.contains("no longer matches the committed checkpoint")
                || errors.contains("Prompt source changed"),
            "{} replaced source error: {errors}",
            entry.provider
        );
        for private in [entry.prompt, assistant, tool] {
            assert!(!errors.contains(private));
        }
    }

    // Missing sources remain a denial, never an empty history.
    for entry in &entries {
        prompt_fixtures::remove_source(&fixture, entry.provider);
    }
    for entry in &entries {
        let (assistant, tool) = prompt_fixtures::assistant_tool_sentinels(entry.provider);
        let list = run_isolated(
            &home,
            &[
                "content",
                "list",
                "--db",
                db_arg,
                "--source-id",
                entry.source_id,
                "--config",
                config_arg,
                "--session-id",
                entry.session_id,
            ],
        );
        assert!(
            !list.status.success(),
            "{} missing source list",
            entry.provider
        );
        assert!(list.stdout.is_empty());
        let errors = String::from_utf8(list.stderr).unwrap();
        assert!(
            errors.contains("Prompt source changed")
                || errors.contains("cannot open")
                || errors.contains("unavailable"),
            "{} missing source error: {errors}",
            entry.provider
        );
        for private in [entry.prompt, assistant, tool] {
            assert!(!errors.contains(private));
        }
    }
}

fn median_ms(mut samples: Vec<f64>) -> (f64, f64, f64) {
    samples.sort_by(f64::total_cmp);
    let median = samples[samples.len() / 2];
    (median, samples[0], samples[samples.len() - 1])
}

#[test]
#[ignore = "timing fixture: run with --ignored --nocapture and runtime binaries"]
fn pty_prompt_timing_with_256_prompts_and_100k_unrelated_events() {
    let Some(binaries) = prompt_fixtures::built_pi_binaries() else {
        eprintln!("skipping PTY prompt timing: no runtime plugin host and Pi adapter available");
        return;
    };
    let fixture = macos_fixtures::FixtureRoot::build();
    prompt_fixtures::write_many_prompts(&fixture, 256);
    let (config, database) = prompt_fixtures::write_provider_collection(&fixture, "pi", &binaries);
    let (config_arg, db_arg) = (
        config.to_str().expect("UTF-8 timing config"),
        database.to_str().expect("UTF-8 timing database"),
    );
    let home = fixture.home();
    // The source reader advances a bounded window per collect tick; several
    // ticks cover the 256-prompt synthetic transcript completely.
    for _ in 0..4 {
        let collected = checked(run_isolated(
            &home,
            &["collect", "--config", config_arg, "--db", db_arg],
        ));
        assert!(collected.contains("source checked") || collected.contains("ACK sent=true"));
    }
    prompt_fixtures::seed_unrelated_events(&database, 100_000);
    let mut pty = prompt_pty::Pty::launch(
        env!("CARGO_BIN_EXE_agenturm"),
        &home,
        &["cockpit", "--db", db_arg],
        &[
            ("AGENTURM_CONTENT_CONFIG", config_arg),
            ("AGENTURM_CLASSIC_HOME", "1"),
        ],
        120,
        36,
    );
    pty.wait(&["command center", "Pi explicit title"], &[]);
    pty.key("\r");
    pty.wait(&["Overview", "Prompts"], &[]);

    // Key-to-useful index frame.
    let started = Instant::now();
    pty.key("\x1b[C");
    pty.wait(&["Requests"], &["Prompt history", "loaded · oldest"]);
    let index_cold = started.elapsed().as_secs_f64() * 1000.0;
    let mut index_warm = Vec::new();
    for _ in 0..5 {
        pty.key("\x1b");
        pty.wait(&["Overview"], &["Requests"]);
        let started = Instant::now();
        pty.key("\x1b[C");
        pty.wait(&["Requests"], &["Prompt history", "loaded · oldest"]);
        index_warm.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    pty.key("\x1b");
    pty.wait(&["Overview"], &["Requests"]);

    // Key P to verified prompt body: cold then five warm.
    let latest = "TIMING_PROMPT_255";
    let previous = "TIMING_PROMPT_254";
    let started = Instant::now();
    pty.key("P");
    pty.wait(&[latest], &[]);
    let body_cold = started.elapsed().as_secs_f64() * 1000.0;
    let mut body_warm = Vec::new();
    for _ in 0..5 {
        pty.key("\x1b");
        pty.wait(&["Overview"], &[latest, "Requests"]);
        let started = Instant::now();
        pty.key("P");
        pty.wait(&[latest], &[]);
        body_warm.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    let mut adjacent = Vec::new();
    for direction in ["[", "]", "[", "]", "["] {
        let expected = if direction == "[" { previous } else { latest };
        let other = if direction == "[" { latest } else { previous };
        let started = Instant::now();
        pty.key(direction);
        pty.wait(&[expected], &[other]);
        adjacent.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    let (warm_median, warm_min, warm_max) = median_ms(body_warm.clone());
    let (index_median, index_min, index_max) = median_ms(index_warm.clone());
    let (adjacent_median, adjacent_min, adjacent_max) = median_ms(adjacent.clone());
    println!(
        "prompt_timing_pty viewport=120x36 prompts=256 unrelated_events=100000 driver=rust_pty_wait_poll_ms_no_fixed_quiet_interval index_cold_ms={index_cold:.3} index_warm_samples={index_warm:?} index_median_ms={index_median:.3} index_range_ms={index_min:.3}..{index_max:.3} body_cold_ms={body_cold:.3} body_warm_samples={body_warm:?} body_median_ms={warm_median:.3} body_range_ms={warm_min:.3}..{warm_max:.3} adjacent_samples={adjacent:?} adjacent_median_ms={adjacent_median:.3} adjacent_range_ms={adjacent_min:.3}..{adjacent_max:.3} pty_only=true no_body_logged=true"
    );
    pty.key("\x1b");
    pty.wait(&["Overview"], &[latest, "Requests"]);
    pty.key("\x1b");
    pty.wait(&["command center"], &[]);
}

#[test]
fn pty_prompt_history_pages_opens_escapes_resizes_and_reopens() {
    let Some(binaries) = prompt_fixtures::runtime_binaries() else {
        eprintln!("skipping prompt PTY paging: set the plugin host and all five adapter paths");
        return;
    };
    let fixture = macos_fixtures::FixtureRoot::build().prompts_101();
    prompt_fixtures::add_assistant_tool_sentinels(&fixture);
    let (config, database) = prompt_fixtures::write_provider_collection(&fixture, "pi", &binaries);
    let (config_arg, db_arg) = (
        config.to_str().expect("UTF-8 prompt config"),
        database.to_str().expect("UTF-8 prompt database"),
    );
    let home = fixture.home();
    assert!(
        checked(run_isolated(
            &home,
            &["collect", "--config", config_arg, "--db", db_arg]
        ))
        .contains("ACK sent=true")
    );
    let query = checked(run_isolated(&home, &["query", "--db", db_arg]));
    assert!(!query.contains("synthetic prompt 000"));
    let mut pty = prompt_pty::Pty::launch(
        env!("CARGO_BIN_EXE_agenturm"),
        &home,
        &["cockpit", "--db", db_arg],
        &[
            ("AGENTURM_CONTENT_CONFIG", config_arg),
            ("AGENTURM_CLASSIC_HOME", "1"),
        ],
        132,
        38,
    );
    pty.wait(&["command center", "Pi explicit title"], &[]);
    pty.key("\r");
    pty.wait(&["Overview", "Prompts"], &[]);
    pty.key("\x1b[C");
    pty.wait(&["Requests"], &["Prompt history", "loaded · oldest"]);
    pty.key("\x1b[H");
    pty.wait(&["2026-11-20 12:00:01Z"], &[]);
    pty.key("[");
    pty.wait(&["2026-11-20 12:00:00Z"], &[]);
    pty.key("\x1b[H");
    let oldest = "synthetic prompt 000 PI_SENTINEL_55d0-000";
    // Browsing alone reveals no body; Enter explicitly reads the selection.
    pty.wait(&["Enter to read this prompt."], &[oldest]);
    pty.key("\r");
    pty.wait(
        &[oldest],
        &[
            prompt_fixtures::PI_ASSISTANT_SENTINEL,
            prompt_fixtures::PI_TOOL_SENTINEL,
        ],
    );
    pty.key("\x1b");
    pty.wait(&["Enter to read this prompt."], &[oldest]);
    pty.key("\x1b");
    // The repaired Overview preserves the earliest assignment, so the oldest
    // request text may legitimately remain visible as the assignment excerpt;
    // assert the prompt navigator closed and Overview restored instead.
    pty.wait(
        &["Overview", "You asked", oldest],
        &[
            "Requests",
            "Enter to read this prompt.",
            prompt_fixtures::PI_ASSISTANT_SENTINEL,
            prompt_fixtures::PI_TOOL_SENTINEL,
        ],
    );
    pty.key("\x1b");
    pty.wait(&["command center"], &[oldest]);
    pty.resize(80, 24);
    pty.settle(std::time::Duration::from_millis(150));
    pty.wait(&["command center"], &[oldest]);
    pty.key("P");
    let newest = "synthetic prompt 100 PI_SENTINEL_55d0-100";
    pty.wait(
        &[newest],
        &[
            prompt_fixtures::PI_ASSISTANT_SENTINEL,
            prompt_fixtures::PI_TOOL_SENTINEL,
        ],
    );
    pty.resize(120, 30);
    pty.settle(std::time::Duration::from_millis(150));
    pty.wait(
        &[newest],
        &[
            prompt_fixtures::PI_ASSISTANT_SENTINEL,
            prompt_fixtures::PI_TOOL_SENTINEL,
        ],
    );
    pty.key("\x1b");
    pty.wait(&["command center"], &[newest]);
    pty.key("P");
    pty.wait(
        &[newest],
        &[
            prompt_fixtures::PI_ASSISTANT_SENTINEL,
            prompt_fixtures::PI_TOOL_SENTINEL,
        ],
    );
    pty.key("\x1b");
    pty.wait(&["command center"], &[newest]);
    assert!(!pty.transcript_contains(prompt_fixtures::PI_ASSISTANT_SENTINEL));
    assert!(!pty.transcript_contains(prompt_fixtures::PI_TOOL_SENTINEL));
    // Reopen the saved cockpit process at another terminal size and verify
    // the same verified prompt history is available without stale dismissal.
    drop(pty);
    let mut reopened = prompt_pty::Pty::launch(
        env!("CARGO_BIN_EXE_agenturm"),
        &home,
        &["cockpit", "--db", db_arg],
        &[
            ("AGENTURM_CONTENT_CONFIG", config_arg),
            ("AGENTURM_CLASSIC_HOME", "1"),
        ],
        100,
        28,
    );
    reopened.wait(&["command center", "Pi explicit title"], &[]);
    reopened.key("P");
    reopened.wait(
        &[newest],
        &[
            prompt_fixtures::PI_ASSISTANT_SENTINEL,
            prompt_fixtures::PI_TOOL_SENTINEL,
        ],
    );
    reopened.key("\x1b");
    reopened.wait(&["command center"], &[newest]);
    assert!(!reopened.transcript_contains(prompt_fixtures::PI_ASSISTANT_SENTINEL));
    assert!(!reopened.transcript_contains(prompt_fixtures::PI_TOOL_SENTINEL));
}

#[test]
fn pty_prompt_history_switches_all_five_providers_and_clears_stale_or_mutated_sources() {
    let Some(binaries) = prompt_fixtures::runtime_binaries() else {
        eprintln!("skipping prompt PTY providers: set the plugin host and all five adapter paths");
        return;
    };
    let fixture = macos_fixtures::FixtureRoot::build();
    prompt_fixtures::add_assistant_tool_sentinels(&fixture);
    let (config, database) = prompt_fixtures::write_all_provider_collection(&fixture, &binaries);
    let (config_arg, db_arg) = (
        config.to_str().expect("UTF-8 prompt config"),
        database.to_str().expect("UTF-8 prompt database"),
    );
    let home = fixture.home();
    assert!(
        checked(run_isolated(
            &home,
            &["collect", "--config", config_arg, "--db", db_arg]
        ))
        .contains("ACK sent=true")
    );
    for entry in fixture.providers() {
        assert!(
            checked(run_isolated(
                &home,
                &[
                    "content",
                    "revoke",
                    "--db",
                    db_arg,
                    "--source-id",
                    entry.source_id,
                ],
            ))
            .contains("revoked")
        );
    }
    let mut pty = prompt_pty::Pty::launch(
        env!("CARGO_BIN_EXE_agenturm"),
        &home,
        &["cockpit", "--db", db_arg],
        &[
            ("AGENTURM_CONTENT_CONFIG", config_arg),
            ("AGENTURM_CLASSIC_HOME", "1"),
        ],
        132,
        38,
    );
    pty.wait(&["command center"], &[]);
    let entries = fixture.providers();
    let search_term = |provider: &str, entry: &macos_fixtures::ProviderFixture| {
        if matches!(provider, "codex" | "claude") {
            entry.source_id
        } else {
            entry.session_id
        }
    };
    for (index, entry) in entries.iter().enumerate() {
        let (assistant, tool) = prompt_fixtures::assistant_tool_sentinels(entry.provider);
        let query = search_term(entry.provider, entry);
        pty.key("/");
        pty.key(query);
        pty.key("\r");
        pty.wait(&["1 shown"], &[]);
        pty.key("P");
        pty.wait(&[entry.prompt], &[assistant, tool]);
        // Earlier providers must not remain visible in the reader.
        for earlier in &entries[..index] {
            assert!(
                !pty.screen().contains(earlier.prompt),
                "{} leaked while opening {}",
                earlier.provider,
                entry.provider
            );
        }
        pty.key("\x1b");
        pty.wait(&["1 shown"], &[entry.prompt]);
        pty.key("\x1b");
        // Clearing the search keeps the same selected source in the full roster.
        pty.wait(&[], &[query]);
    }
    // Reopen, then replace the source with a fresh inode: the next read must
    // deny without showing the previously revealed prompt body.
    let pi = fixture.provider("pi");
    pty.key("/");
    pty.key(pi.session_id);
    pty.key("\r");
    pty.wait(&["1 shown"], &[]);
    pty.key("P");
    pty.wait(&[pi.prompt], &[]);
    pty.key("\x1b");
    pty.wait(&["1 shown"], &[pi.prompt]);
    // Reopen and dismiss immediately without waiting for the reader refresh:
    // no late or stale prompt body may appear.
    pty.key("P");
    pty.key("\x1b");
    pty.wait(&["1 shown"], &[pi.prompt]);
    pty.key("P");
    pty.wait(&[pi.prompt], &[]);
    pty.key("\x1b");
    pty.wait(&["1 shown"], &[pi.prompt]);
    prompt_fixtures::replace_source(&fixture, "pi");
    pty.key("P");
    let denied = pty.wait(&["Could not read prompt source"], &[pi.prompt]);
    assert!(!denied.contains(pi.prompt));
    pty.key("\x1b");
    pty.wait(&["1 shown"], &[pi.prompt]);
    prompt_fixtures::remove_source(&fixture, "pi");
    pty.key("P");
    pty.wait(&["Could not read prompt source"], &[pi.prompt]);
    for entry in &entries {
        let (assistant, tool) = prompt_fixtures::assistant_tool_sentinels(entry.provider);
        assert!(!pty.transcript_contains(assistant));
        assert!(!pty.transcript_contains(tool));
    }
}

fn isolated_command(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agenturm"));
    command
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("LANG", "C.UTF-8")
        .env("TERM", "xterm-256color")
        .env("TMPDIR", home);
    command
}

const CLI_TIMEOUT: Duration = Duration::from_secs(60);
static CLI_OUTPUT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn run_isolated(home: &Path, args: &[&str]) -> Output {
    let mut command = isolated_command(home);
    command.args(args);
    let label = format!("agenturm {}", args.join(" "));
    run_bounded(command, &label, home)
}

fn run_bounded(mut command: Command, label: &str, output_dir: &Path) -> Output {
    use std::os::unix::process::CommandExt;

    let sequence = CLI_OUTPUT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let stem = format!(
        ".agenturm-prompt-cli-{}-{sequence}-{nonce}",
        std::process::id()
    );
    let stdout_path = output_dir.join(format!("{stem}.stdout"));
    let stderr_path = output_dir.join(format!("{stem}.stderr"));
    let stdout_file = fs::File::create(&stdout_path).unwrap_or_else(|error| {
        panic!(
            "create stdout capture for {label} at {}: {error}",
            stdout_path.display()
        )
    });
    let stderr_file = fs::File::create(&stderr_path).unwrap_or_else(|error| {
        let _ = fs::remove_file(&stdout_path);
        panic!(
            "create stderr capture for {label} at {}: {error}",
            stderr_path.display()
        )
    });
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = fs::remove_file(&stdout_path);
            let _ = fs::remove_file(&stderr_path);
            panic!("spawn {label}: {error}");
        }
    };
    let pid = libc::pid_t::try_from(child.id()).expect("CLI PID fits pid_t");
    let started = Instant::now();
    let deadline = started + CLI_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                // SAFETY: negative pid targets only the child's process group.
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
                let _ = child.kill();
                let stdout = fs::read_to_string(&stdout_path).unwrap_or_default();
                let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
                let _ = fs::remove_file(&stdout_path);
                let _ = fs::remove_file(&stderr_path);
                panic!(
                    "wait failed for {label} after {:?}: {error}\nstdout: {stdout}\nstderr: {stderr}",
                    started.elapsed()
                );
            }
        }
        let now = Instant::now();
        if now >= deadline {
            // SAFETY: negative pid targets only the child's process group so
            // collect and any host/adapter descendants cannot stay alive.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
            let _ = child.kill();
            let reap_deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < reap_deadline {
                if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let stdout = fs::read_to_string(&stdout_path).unwrap_or_default();
            let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
            let _ = fs::remove_file(&stdout_path);
            let _ = fs::remove_file(&stderr_path);
            panic!(
                "timed out after {:?} waiting for {label}\nstdout: {stdout}\nstderr: {stderr}",
                CLI_TIMEOUT
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = fs::read(&stdout_path).unwrap_or_else(|error| {
        panic!(
            "read stdout capture for {label} at {}: {error}",
            stdout_path.display()
        )
    });
    let stderr = fs::read(&stderr_path).unwrap_or_else(|error| {
        panic!(
            "read stderr capture for {label} at {}: {error}",
            stderr_path.display()
        )
    });
    let _ = fs::remove_file(&stdout_path);
    let _ = fs::remove_file(&stderr_path);
    Output {
        status,
        stdout,
        stderr,
    }
}

fn pin_fixture_adapter(root: &Scratch, built: &std::ffi::OsStr) -> PathBuf {
    let adapter = root.0.join("adapter");
    fs::copy(built, &adapter).unwrap();
    adapter
}

fn run(args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agenturm"));
    command.args(args);
    let output_dir = std::env::temp_dir()
        .canonicalize()
        .expect("canonicalize CLI output directory");
    run_bounded(
        command,
        &format!("agenturm {}", args.join(" ")),
        &output_dir,
    )
}

fn checked(output: Output) -> String {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn records(output: Output) -> Vec<Value> {
    checked(output)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn denied(output: Output, expected: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(errors.contains(expected), "{errors}");
    for private in [
        "fixture-private-value",
        "pi old value",
        "pi new value",
        "fixture/pi.rs",
        "pi mcp lookup value",
        "pi local prompt canary",
        "claude mcp private value",
        "private stdout from fixture",
        "private environment",
        "fixture/private-a.rs",
        "fixture/private-b.rs",
        "private synthetic prompt",
    ] {
        assert!(
            !errors.contains(private),
            "denied error leaked {private}: {errors}"
        );
    }
}

static SCRATCH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let pid = std::process::id();
        loop {
            let sequence = SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("agenturm-pi-preview-{pid}-{sequence}"));
            match fs::create_dir(&path) {
                Ok(()) => {
                    // macOS temp paths arrive through the /var symlink alias; the
                    // production source opener correctly refuses symlink components.
                    // Keep the fixture root canonical so its files open through no-follow.
                    return Self(fs::canonicalize(&path).expect("canonicalize scratch root"));
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    panic!("create scratch root {}: {error}", path.display());
                }
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn scratch_directories_are_unique_across_concurrent_threads() {
    use std::sync::{Arc, Barrier};

    const THREADS: usize = 16;
    let barrier = Arc::new(Barrier::new(THREADS));
    let handles: Vec<_> = (0..THREADS)
        .map(|index| {
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                let scratch = Scratch::new();
                let path = scratch.0.clone();
                assert!(path.is_dir(), "scratch root must exist: {}", path.display());
                assert_eq!(
                    path,
                    fs::canonicalize(&path).unwrap(),
                    "scratch root must be canonical"
                );
                fs::write(path.join("owner"), format!("thread-{index}")).unwrap();
                (scratch, path, index)
            })
        })
        .collect();
    let allocations: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().expect("scratch thread"))
        .collect();
    let unique: std::collections::HashSet<_> = allocations
        .iter()
        .map(|(_, path, _)| path.clone())
        .collect();
    assert_eq!(unique.len(), THREADS);
    for (_, path, index) in &allocations {
        assert_eq!(
            fs::read_to_string(path.join("owner")).unwrap(),
            format!("thread-{index}")
        );
    }
    let paths: Vec<PathBuf> = allocations
        .iter()
        .map(|(_, path, _)| path.clone())
        .collect();
    drop(allocations);
    for path in paths {
        assert!(
            !path.exists(),
            "scratch root must be removed on drop: {}",
            path.display()
        );
    }
}

#[test]
fn configured_generic_source_investigates_and_reveals_without_bundled_denial() {
    use agenturm_kernel::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationStore,
    };
    use agenturm_store::Store;

    let scratch = Scratch::new();
    let source_id = "harness.v2-h01-sixth";
    let plugin_id = "fixture.v2-h01-sixth";
    let source_root = scratch.0.join("sixth-source");
    fs::create_dir(&source_root).unwrap();
    let prompt = "synthetic sixth private prompt\n";
    fs::write(
        source_root.join("source.txt"),
        format!("{prompt}\u{0007}\u{202e}"),
    )
    .unwrap();
    let adapter = scratch.0.join("sixth_adapter.py");
    fs::write(&adapter, b"fixture adapter\n").unwrap();
    let artifact_sha256 = format!("{:x}", Sha256::digest(fs::read(&adapter).unwrap()));
    let catalog = scratch.0.join("catalog.json");
    fs::write(
        &catalog,
        serde_json::to_vec(&json!({
            "version": 1,
            "plugins": [{
                "plugin_id": plugin_id,
                "adapter": adapter,
                "sha256": artifact_sha256,
                "protocol": 1,
                "features": ["source-adapter/1", "configured-root/1"],
                "observation_format": "agenturm-observations/1",
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    let config = scratch.0.join("config.json");
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "version": 2,
            "plugin_host": scratch.0.join("plugin-host"),
            "plugin_catalog": catalog,
            "sources": [{
                "plugin_id": plugin_id,
                "source_id": source_id,
                "source_root": source_root,
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    let db = scratch.0.join("sixth-history.sqlite");
    let source = ExtensionId::parse(source_id).unwrap();
    let mut store = Store::open(&db).unwrap();
    let mut identity = ObservationIdentity::session("sixth-session-003");
    identity.turn_id = Some("sixth-turn".into());
    ObservationStore::commit(
        &mut store,
        source_id,
        None,
        "sixth-cursor-1",
        &[Observation {
            harness_id: source,
            event_id: "sixth-event-1".into(),
            revision: 0,
            identity,
            observed_at_unix_ns: 1_000_000_000,
            kind: ObservationKind::Message {
                role: "user".into(),
            },
        }],
    )
    .unwrap();
    drop(store);
    let (db_arg, config_arg) = (db.to_str().unwrap(), config.to_str().unwrap());
    let found = records(run(&[
        "investigate",
        "instruction",
        "synthetic sixth private prompt",
        "--db",
        db_arg,
        "--config",
        config_arg,
        "--source-id",
        source_id,
        "--session-id",
        "sixth-session-003",
        "--turn-id",
        "sixth-turn",
    ]));
    assert_eq!(found[0]["type"], "match");
    assert_eq!(found[0]["excerpt"], prompt);
    let reference = found[0]["source_reference"].as_str().unwrap();
    assert!(!found[0].to_string().contains("\u{0007}"));
    assert!(!found[0].to_string().contains("\u{202e}"));
    let revealed: Value = serde_json::from_str(&checked(run(&[
        "investigate",
        "source",
        "sixth-event-1",
        "--reference",
        reference,
        "--db",
        db_arg,
        "--config",
        config_arg,
    ])))
    .unwrap();
    assert_eq!(revealed["type"], "source");
    assert_eq!(revealed["scope"]["turn_id"], "sixth-turn");
    assert_eq!(revealed["evidence"]["text"], prompt);
}
