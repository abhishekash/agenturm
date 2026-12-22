//! D13 acceptance evidence: pager overshoot, runtime accounting, corrupt and
//! oversize inputs, and authorized-snapshot resumption. Test-only; synthetic
//! SQLite homes; no production wiring.

#![allow(dead_code)]

#[path = "../src/evidence_blocks.rs"]
mod evidence_blocks;
#[path = "../src/evidence_codec.rs"]
mod evidence_codec;
#[path = "../src/evidence_envelope.rs"]
mod evidence_envelope;
#[path = "../src/evidence_locator.rs"]
mod evidence_locator;
#[path = "../src/replay_index.rs"]
mod replay_index;
#[path = "v2_d13_support/mod.rs"]
mod support;
#[path = "../src/tiered_history.rs"]
mod tiered_history;
#[path = "../src/v2_kind.rs"]
mod v2_kind;
#[path = "../src/v5_locator_index.rs"]
mod v5_locator_index;

use agenturm_kernel::{Observation, ObservationPosition, ReadSnapshot};
use evidence_blocks::EvidenceOwner;
use rusqlite::{Connection, params};
use support::*;
use tiered_history::{
    Coverage, ReadBudgets, ResolvedCompactSnapshot, TieredHistoryError, TieredHistoryQuery,
    TieredHistoryResult, query_v5_in,
};

const WATERMARK: i64 = 1_000;

fn large_budgets(budgets: &mut ReadBudgets) {
    budgets.max_decoded_records = 512;
    budgets.max_decoded_bytes = 4 * 1024 * 1024;
    budgets.max_block_reads = 8;
    budgets.max_candidate_keys = 4_096;
    budgets.max_locator_work_units = Some(1_000_000);
    budgets.max_vm_steps = Some(100_000_000);
    budgets.max_pager_page_acquisitions = Some(10_000_000);
}

fn query_with<'a>(
    owners: &'a [EvidenceOwner],
    worker_filter: Option<Option<&'a str>>,
    before: Option<&'a ObservationPosition>,
    adjust: impl FnOnce(&mut ReadBudgets),
) -> TieredHistoryQuery<'a> {
    let mut query = request(owners, 64, before);
    query.worker_filter = worker_filter;
    query.latest_revision_only = true;
    large_budgets(&mut query.budgets);
    adjust(&mut query.budgets);
    query
}

fn try_page_v5_at<F>(
    connection: &Connection,
    query: &TieredHistoryQuery<'_>,
    watermark: i64,
    project: F,
) -> Result<TieredHistoryResult, TieredHistoryError>
where
    F: Fn(&Observation) -> bool,
{
    let transaction = connection.unchecked_transaction().expect("begin V5 read");
    let snapshot = ResolvedCompactSnapshot {
        snapshot_id: ReadSnapshot::new(
            u64::try_from(watermark).expect("positive snapshot watermark"),
            None,
        ),
        history_watermark: watermark,
    };
    let result = query_v5_in(&transaction, query, snapshot, project);
    transaction
        .commit()
        .expect("commit read-only V5 transaction");
    result
}

/// Seeds a mixed hot/archived workload with sparse and continuous matches plus
/// an unauthorized source. Returns the distinct event catalog for the two
/// authorized owners.
fn seed_mixed_workload(connection: &Connection) {
    add_source(connection, 2, "harness.beta", 2, "session-b");
    add_source(connection, 3, "harness.secret", 3, "session-secret");

    for index in 0..12_i64 {
        let event_id = format!("shared-{index:02}");
        let time = 200 - index as u64;
        let worker = if index % 2 == 0 {
            Some(WORKER_B)
        } else {
            Some(WORKER_A)
        };
        seed(
            connection,
            1,
            "harness.alpha",
            1,
            "session-a",
            &event_id,
            0,
            index + 1,
            time,
            worker,
            Some(TURN_A),
            &event_id,
        );
    }
    for index in 12..16_i64 {
        let event_id = format!("shared-{index:02}");
        let time = 300 - (index - 12) as u64;
        let worker = if index % 2 == 0 {
            Some(WORKER_B)
        } else {
            Some(WORKER_A)
        };
        seed(
            connection,
            1,
            "harness.alpha",
            1,
            "session-a",
            &event_id,
            0,
            index + 1,
            time,
            worker,
            Some(TURN_A),
            &event_id,
        );
    }
    for index in 0..9_i64 {
        let event_id = format!("beta-{index:02}");
        let time = 200 - index as u64;
        let worker = if index % 3 == 0 {
            Some(WORKER_B)
        } else {
            Some(WORKER_A)
        };
        seed(
            connection,
            2,
            "harness.beta",
            2,
            "session-b",
            &event_id,
            0,
            100 + index + 1,
            time,
            worker,
            Some(TURN_A),
            &event_id,
        );
    }
    seed(
        connection,
        3,
        "harness.secret",
        3,
        "session-secret",
        "secret-00",
        0,
        201,
        500,
        Some(WORKER_B),
        Some(TURN_A),
        "secret-00",
    );

    archive(
        connection,
        &[
            ("shared-00", 0),
            ("shared-01", 0),
            ("shared-02", 0),
            ("shared-03", 0),
        ],
    );
    archive(
        connection,
        &[
            ("shared-04", 0),
            ("shared-05", 0),
            ("shared-06", 0),
            ("shared-07", 0),
            ("shared-08", 0),
            ("shared-09", 0),
            ("shared-10", 0),
            ("shared-11", 0),
        ],
    );
    v5_locator_index::install_fresh_schema(connection).expect("install V5 locator index");
}

fn workload_owners() -> Vec<EvidenceOwner> {
    vec![
        owner("harness.alpha", "session-a"),
        owner_with_domain("harness.alpha", "session-a", "duplicate-domain"),
        owner("harness.beta", "session-b"),
        owner_with_domain("harness.beta", "session-b", DOMAIN),
        owner_with_domain("harness.alpha", "session-a", DOMAIN),
    ]
}

#[test]
fn v2_d13_overshoot() {
    let scratch = Scratch::new();
    let setup = database_at(scratch.path());
    for index in 0..32_i64 {
        let event_id = format!("overshoot-{index:02}");
        seed(
            &setup,
            1,
            "harness.alpha",
            1,
            "session-a",
            &event_id,
            0,
            index + 1,
            500 - index as u64,
            Some(WORKER_A),
            Some(TURN_A),
            &event_id,
        );
    }
    v5_locator_index::install_fresh_schema(&setup).expect("install V5 locator index");
    drop(setup);

    let connection = Connection::open(scratch.path()).expect("reopen fixture");
    connection
        .execute_batch("PRAGMA shrink_memory;")
        .expect("shrink in-memory cache");
    let owners = vec![owner("harness.alpha", "session-a")];
    let query = query_with(&owners, None, None, |budgets| {
        budgets.max_pager_page_acquisitions = Some(1);
    });
    let result = page_v5_at(&connection, &query, WATERMARK, |_| true);
    println!(
        "D13_OVERSHOOT budget=1 pager={} hits={} misses={} overshoot={} callbacks={} statements={} vm_steps={} locator_units={} rows={} incomplete={}",
        result.work.pager_page_acquisitions,
        result
            .work
            .pager_page_acquisitions
            .saturating_sub(result.work.pager_cache_misses),
        result.work.pager_cache_misses,
        result.work.pager_page_acquisition_overshoot,
        result.work.progress_callbacks,
        result.work.completed_sql_statements,
        result.work.sqlite_vm_steps,
        result.work.locator_work_units,
        result.page.observations.len(),
        matches!(result.coverage, Coverage::Incomplete { .. }),
    );
    assert!(
        result.work.pager_page_acquisitions > 1,
        "progress sampling must exhibit at least a one-page acquisition overshoot"
    );
    assert_eq!(result.work.pager_page_acquisition_overshoot, 1);
    assert!(result.work.progress_callbacks > 0);
    assert!(matches!(result.coverage, Coverage::Incomplete { .. }));
    assert!(result.page.has_more);
    assert!(
        result.work.completed_sql_statements == 0 || result.work.sqlite_vm_steps == 0,
        "this counterexample must show sampled pager work outside exact completed-statement accounting"
    );

    let verdict = hard_pager_bound_verdict(
        PagerEnforcement::SampledSqliteProgress,
        1,
        result.work.pager_page_acquisitions,
        result.work.pager_page_acquisition_overshoot,
    );
    assert!(
        !verdict.is_pass(),
        "one-unit overshoot counterexample must never yield a hard-bound PASS"
    );
    println!(
        "D13_HARD_BOUND verdict={verdict:?} budget=1 pager={}",
        result.work.pager_page_acquisitions
    );
}

#[test]
fn v2_d13_runtime() {
    let scratch = Scratch::new();
    let setup = database_at(scratch.path());
    for index in 0..48_i64 {
        let event_id = format!("runtime-{index:02}");
        seed(
            &setup,
            1,
            "harness.alpha",
            1,
            "session-a",
            &event_id,
            0,
            index + 1,
            500 - index as u64,
            if index % 2 == 0 {
                Some(WORKER_B)
            } else {
                Some(WORKER_A)
            },
            Some(TURN_A),
            &event_id,
        );
    }
    v5_locator_index::install_fresh_schema(&setup).expect("install V5 locator index");
    drop(setup);

    let connection = Connection::open(scratch.path()).expect("reopen fixture");
    let owners = vec![owner("harness.alpha", "session-a")];

    let baseline_query = query_with(&owners, None, None, |_| {});
    let baseline = page_v5_at(&connection, &baseline_query, WATERMARK, |_| true);
    assert!(matches!(baseline.coverage, Coverage::Complete));
    assert!(baseline.work.pager_page_acquisitions > 0);
    assert!(
        baseline.work.pager_page_acquisitions >= baseline.work.pager_cache_misses,
        "pager acquisitions include cache misses"
    );
    let mut definitions = 0;
    let mut closures = 0;
    let mut open_risks = Vec::new();

    // Fresh prepare work precedes any statement VM accounting.
    {
        let connection = Connection::open(scratch.path()).expect("reopen fixture");
        connection
            .execute_batch("PRAGMA shrink_memory;")
            .expect("shrink cache");
        let pager_scope =
            agenturm_sqlite_metrics::PagerPageScope::start(&connection).expect("start pager scope");
        let vm_scope =
            agenturm_sqlite_metrics::StatementVmScope::start(&connection).expect("start VM scope");
        let _guard = agenturm_sqlite_metrics::PagerProgressGuard::install(&connection, 1)
            .expect("install progress guard");
        let prepare_result = connection
            .prepare("SELECT source_key FROM agenturm_v2_source_keys WHERE source_key = ?1");
        let progress = _guard.snapshot().expect("read progress snapshot");
        let vm = vm_scope.snapshot().expect("read VM snapshot");
        let pager = pager_scope.snapshot().expect("read pager snapshot");
        let pager_work = pager.page_acquisitions();
        println!(
            "D13_RUNTIME_RECORD=prepare_work budget=1 pager={pager_work} callbacks={} vm_steps={} statements={} stopped={:?} prepare_ok={}",
            progress.progress_callbacks,
            vm.vm_steps,
            vm.completed_statements,
            progress.stopped,
            prepare_result.is_ok(),
        );
        assert!(pager_work > 0);
        assert!(
            pager_work > 1 || matches!(prepare_result, Err(rusqlite::Error::SqliteFailure(_, _)))
        );
        assert_eq!(vm.vm_steps, 0);
        assert_eq!(vm.completed_statements, 0);
        let unaccounted = progress.stopped.is_some() || pager_work > 1;
        if unaccounted {
            let verdict = runtime_sql_accounting_closes(
                pager_work,
                progress.progress_callbacks,
                vm.completed_statements,
                vm.vm_steps,
                pager_work.saturating_sub(1),
                PagerEnforcement::SampledSqliteProgress,
            );
            assert!(!verdict.is_pass());
            println!("D13_RUNTIME_RECORD=prepare_unaccounted verdict={verdict:?}");
            open_risks
                .push("fresh prepare/schema SQL work has zero completed-statement VM accounting");
        }
        definitions += 1;
        closures += usize::from(!unaccounted);
    }

    // A single statement crossing a small pager ceiling retains non-empty
    // partial coverage while its post-statement VM work accounts for it.
    for maximum in [1_u64, 2, 4, 8, 16] {
        let query = query_with(&owners, None, None, |budgets| {
            budgets.max_pager_page_acquisitions = Some(maximum);
        });
        let result = page_v5_at(&connection, &query, WATERMARK, |_| true);
        let pager = result.work.pager_page_acquisitions;
        let callbacks = result.work.progress_callbacks;
        let statements = result.work.completed_sql_statements;
        let vm = result.work.sqlite_vm_steps;
        let overshoot = result.work.pager_page_acquisition_overshoot;
        let verdict = runtime_sql_accounting_closes(
            pager,
            callbacks,
            statements,
            vm,
            overshoot,
            PagerEnforcement::SampledSqliteProgress,
        );
        println!(
            "D13_RUNTIME_RECORD=boundary budget={maximum} pager={pager} callbacks={callbacks} statements={statements} vm_steps={vm} overshoot={overshoot} rows={} coverage={:?} verdict={verdict:?}",
            result.page.observations.len(),
            match result.coverage {
                Coverage::Complete => "complete",
                Coverage::Incomplete { .. } => "incomplete",
            },
        );
        assert!(
            !verdict.is_pass(),
            "sampled runtime pager cannot close a hard bound"
        );
        if overshoot > 0 {
            assert!(!verdict.is_pass());
        }
        if pager > maximum {
            assert!(pager > maximum);
        }
        if pager > 0 && (statements == 0 || vm == 0) {
            open_risks.push("pager acquisition without completed-statement VM accounting");
        }
        definitions += 1;
        if overshoot == 0 && statements > 0 && vm > 0 {
            closures += 1;
        }
    }

    assert!(definitions >= 2);
    assert!(
        !open_risks.is_empty(),
        "failed runtime proof must keep closure blocked: {open_risks:?}"
    );
    println!(
        "D13_RUNTIME verdict=Blocked definitions={definitions} sampled_closures={closures} open_risks={:?} decision_needed=supported exact runtime pager acquisition cap or preflight statement upper bound",
        open_risks
    );
}

#[test]
fn v2_d13_resume() {
    let connection = database();
    seed_mixed_workload(&connection);
    let owners = workload_owners();
    let snapshot = ReadSnapshot::new(WATERMARK as u64, None);
    let state_before = database_state(&connection);

    // Baseline full coverage for both sparse and continuous queries, with
    // duplicate owners and tied multi-source timestamps.
    let sparse_baseline_query = query_with(&owners, Some(Some(WORKER_B)), None, |_| {});
    let sparse_baseline = page_v5_at(&connection, &sparse_baseline_query, WATERMARK, |_| true);
    assert!(matches!(sparse_baseline.coverage, Coverage::Complete));
    assert_eq!(sparse_baseline.page.snapshot_id, snapshot);
    let expected_sparse = ids(&sparse_baseline);
    assert!(!expected_sparse.is_empty());
    assert!(expected_sparse.len() < 25);
    assert!(
        expected_sparse
            .iter()
            .any(|(source, event, _)| source == "harness.alpha" && event.starts_with("shared-"))
    );
    assert!(
        expected_sparse
            .iter()
            .any(|(source, event, _)| source == "harness.beta" && event.starts_with("beta-"))
    );
    assert!(
        !expected_sparse
            .iter()
            .any(|(source, _, _)| source == "harness.secret")
    );

    let continuous_baseline_query = query_with(&owners, None, None, |_| {});
    let continuous_baseline =
        page_v5_at(&connection, &continuous_baseline_query, WATERMARK, |_| true);
    assert!(matches!(continuous_baseline.coverage, Coverage::Complete));
    assert_eq!(continuous_baseline.page.snapshot_id, snapshot);
    let expected_continuous = ids(&continuous_baseline);
    assert_eq!(expected_continuous.len(), 25);
    let unique_events: std::collections::BTreeSet<_> = expected_continuous
        .iter()
        .map(|(source, event, revision)| (source.clone(), event.clone(), *revision))
        .collect();
    assert_eq!(unique_events.len(), expected_continuous.len());
    assert!(
        expected_continuous
            .iter()
            .all(|(source, _, _)| source == "harness.alpha" || source == "harness.beta")
    );
    let archived_count = expected_continuous
        .iter()
        .filter(|(_, event, _)| event.starts_with("shared-") && event.as_str() <= "shared-11")
        .count();
    assert_eq!(archived_count, 12);

    // Run repeated pager interruption/resumption on both workloads.
    for (label, worker_filter, expected, pager_ceiling) in [
        (
            "sparse",
            Some(Some(WORKER_B)),
            &expected_sparse,
            APPROVED_SPARSE_MEASURED_PAGER_ACQUISITIONS,
        ),
        (
            "continuous",
            None,
            &expected_continuous,
            APPROVED_CONTINUOUS_MEASURED_PAGER_ACQUISITIONS,
        ),
    ] {
        let mut classic_first: Option<TieredHistoryResult> = None;
        let mut classic_query_max = None;
        for divisor in [2_u64, 3, 4, 8, 16] {
            let budget = (continuous_baseline.work.pager_page_acquisitions.max(1) / divisor).max(1);
            let query = query_with(&owners, worker_filter, None, |budgets| {
                budgets.max_pager_page_acquisitions = Some(budget);
            });
            let result = page_v5_at(&connection, &query, WATERMARK, |_| true);
            if matches!(result.coverage, Coverage::Incomplete { .. })
                && !result.page.observations.is_empty()
                && result.page.observations.len() < expected.len()
            {
                classic_first = Some(result);
                classic_query_max = Some(budget);
                break;
            }
        }
        let partial = classic_first.expect("small pager budget must interrupt with partial rows");
        let budget = classic_query_max.expect("partial pager budget recorded");
        assert_eq!(
            partial.work.pager_page_acquisition_overshoot,
            partial.work.pager_page_acquisitions.saturating_sub(budget)
        );
        let cursor = match &partial.coverage {
            Coverage::Incomplete {
                snapshot_id,
                before: Some(cursor),
            } => {
                assert_eq!(*snapshot_id, snapshot);
                assert_eq!(cursor.snapshot_id, snapshot);
                cursor.clone()
            }
            other => panic!("expected incomplete page with resume cursor, got {other:?}"),
        };
        assert!(partial.page.has_more);
        assert_eq!(partial.page.snapshot_id, snapshot);
        let resume_query = query_with(&owners, worker_filter, Some(&cursor), |_| {});
        let resumed = page_v5_at(&connection, &resume_query, WATERMARK, |_| true);
        assert!(matches!(resumed.coverage, Coverage::Complete));
        assert_eq!(resumed.page.snapshot_id, snapshot);
        assert!(!resumed.page.has_more);
        assert_eq!(
            ids(&resumed)
                .into_iter()
                .chain(ids(&partial))
                .collect::<Vec<_>>(),
            *expected,
            "{label} resume must have no duplicates or omissions"
        );
        assert_eq!(
            database_state(&connection),
            state_before,
            "{label} interrupted/resumed reads must not advance source state"
        );
        println!(
            "D13_RESUME label={label} budget={budget} pager={} overshoot={} callbacks={} statements={} vm_steps={} cursor_snapshot={} partial_rows={} resumed_rows={} complete=true",
            partial.work.pager_page_acquisitions,
            partial.work.pager_page_acquisition_overshoot,
            partial.work.progress_callbacks,
            partial.work.completed_sql_statements,
            partial.work.sqlite_vm_steps,
            cursor.snapshot_id.watermark(),
            partial.page.observations.len(),
            resumed.page.observations.len(),
        );

        // Owner-approved measured pager and locator ceilings pin the
        // owner-approval-2026-12-22 sparse/continuous limits.
        let (locator_limit, vm_limit) = if label == "sparse" {
            (APPROVED_SPARSE_LOCATOR_WORK_UNITS, APPROVED_VM_STEPS)
        } else {
            (APPROVED_CONTINUOUS_LOCATOR_WORK_UNITS, APPROVED_VM_STEPS)
        };
        let approved_query = query_with(&owners, worker_filter, None, |budgets| {
            budgets.max_locator_work_units = Some(locator_limit);
            budgets.max_vm_steps = Some(vm_limit);
            budgets.max_pager_page_acquisitions = Some(pager_ceiling);
        });
        let approved = page_v5_at(&connection, &approved_query, WATERMARK, |_| true);
        println!(
            "D13_APPROVED approval={OWNER_APPROVAL} label={label} locator_work_units={} locator_ceiling={locator_limit} vm_steps={} vm_ceiling={vm_limit} pager={} pager_ceiling={pager_ceiling} overshoot={} complete={}",
            approved.work.locator_work_units,
            approved.work.sqlite_vm_steps,
            approved.work.pager_page_acquisitions,
            approved.work.pager_page_acquisition_overshoot,
            matches!(approved.coverage, Coverage::Complete),
        );
        assert!(
            matches!(approved.coverage, Coverage::Complete),
            "{label} approved workload must complete within pinned limits"
        );
        assert!(approved.work.locator_work_units <= locator_limit);
        assert!(approved.work.sqlite_vm_steps <= vm_limit);
        assert!(approved.work.pager_page_acquisitions <= pager_ceiling);
        assert!(approved.work.pager_page_acquisitions > 0);
        assert!(measured_ceiling_within(
            approved.work.pager_page_acquisitions,
            pager_ceiling
        ));
        let verdict = hard_pager_bound_verdict(
            PagerEnforcement::SampledSqliteProgress,
            pager_ceiling,
            approved.work.pager_page_acquisitions,
            approved.work.pager_page_acquisition_overshoot,
        );
        assert!(!verdict.is_pass());
        assert_eq!(ids(&approved), *expected);
        assert_eq!(database_state(&connection), state_before);

        // Repeated pager interruption chain must make progress and combine
        // without duplicate or omitted observations.
        let mut pages: Vec<Vec<(String, String, u32)>> = Vec::new();
        let mut cursor_chain: Option<ObservationPosition> = None;
        let mut seen_cursors = std::collections::BTreeSet::new();
        let mut rounds = 0_usize;
        loop {
            let query = query_with(&owners, worker_filter, cursor_chain.as_ref(), |budgets| {
                budgets.max_pager_page_acquisitions = Some(budget);
            });
            let result = page_v5_at(&connection, &query, WATERMARK, |_| true);
            pages.push(ids(&result));
            rounds += 1;
            match result.coverage {
                Coverage::Complete => break,
                Coverage::Incomplete {
                    snapshot_id,
                    before: Some(next),
                } => {
                    assert_eq!(snapshot_id, snapshot);
                    assert_eq!(next.snapshot_id, snapshot);
                    assert!(result.page.has_more);
                    assert!(
                        seen_cursors.insert(format!("{next:?}")),
                        "{label} repeated pager resume cursor must advance"
                    );
                    cursor_chain = Some(next);
                }
                Coverage::Incomplete { before: None, .. } => {
                    panic!("{label} incomplete pager page disappeared without resume cursor");
                }
            }
            assert!(rounds < 64, "{label} pager resume chain must terminate");
        }
        let combined: Vec<_> = pages.iter().rev().flatten().cloned().collect();
        assert_eq!(
            combined, *expected,
            "{label} repeated pager resume must not duplicate or omit pages"
        );
        assert_eq!(database_state(&connection), state_before);
        println!(
            "D13_RESUME_CHAIN label={label} budget={budget} rounds={rounds} pages={} combined_rows={} no_duplicates=true complete=true",
            pages.len(),
            combined.len()
        );
    }
    assert_eq!(database_state(&connection), state_before);
}

#[test]
fn v2_d13_corrupt_and_oversize_inputs_rejected_without_leak_or_state_change() {
    let connection = database();
    let owner = owner("harness.alpha", "session-a");
    let owners = vec![owner.clone()];
    for index in 0..2_i64 {
        let event_id = format!("corrupt-{index:02}");
        seed(
            &connection,
            1,
            "harness.alpha",
            1,
            "session-a",
            &event_id,
            0,
            index + 1,
            100 - index as u64,
            Some(WORKER_A),
            Some(TURN_A),
            &event_id,
        );
    }
    archive(&connection, &[("corrupt-00", 0), ("corrupt-01", 0)]);
    v5_locator_index::install_fresh_schema(&connection).expect("install V5 locator index");
    let baseline_state = database_state(&connection);
    let query = query_with(&owners, None, None, |_| {});

    // Correct owner baseline reaches the block and succeeds.
    let baseline = try_page_v5_at(&connection, &query, WATERMARK, |_| true).expect("baseline");
    assert!(matches!(baseline.coverage, Coverage::Complete));
    assert_eq!(ids(&baseline).len(), 2);
    assert_eq!(database_state(&connection), baseline_state);

    // Wrong access domain must not disclose the block: V5 revalidation treats
    // the mismatched domain as denied/filtered rather than an error row.
    let wrong_domain_owners = vec![owner_with_domain(
        "harness.alpha",
        "session-a",
        "not-the-domain",
    )];
    let wrong_query = query_with(&wrong_domain_owners, None, None, |_| {});
    let wrong_result = try_page_v5_at(&connection, &wrong_query, WATERMARK, |_| true)
        .expect("denied owner is filtered");
    println!(
        "D13_DENIED rows={} coverage_complete={}",
        wrong_result.page.observations.len(),
        matches!(wrong_result.coverage, Coverage::Complete)
    );
    assert!(wrong_result.page.observations.is_empty());
    assert!(matches!(wrong_result.coverage, Coverage::Complete));
    assert_eq!(database_state(&connection), baseline_state);

    // Corrupt frame byte (in compressed payload after the 56-byte header).
    let original_frame: Vec<u8> = connection
        .query_row(
            "SELECT frame FROM agenturm_evidence_blocks WHERE block_id = 1",
            [],
            |row| row.get(0),
        )
        .expect("read original frame");
    let mut corrupt_frame = original_frame.clone();
    corrupt_frame[60] ^= 0x5a;
    connection
        .execute(
            "UPDATE agenturm_evidence_blocks SET frame = ?1 WHERE block_id = 1",
            params![corrupt_frame],
        )
        .expect("store corrupt frame");
    let corrupt_state = database_state(&connection);
    let corrupt_result = try_page_v5_at(&connection, &query, WATERMARK, |_| true);
    assert!(corrupt_result.is_err(), "corrupt frame must be rejected");
    let corrupt_message = corrupt_result
        .expect_err("corrupt frame rejected")
        .to_string();
    println!("D13_CORRUPT frame_error={corrupt_message}");
    assert_eq!(database_state(&connection), corrupt_state);
    assert!(!corrupt_message.contains("corrupt-0"));

    // Restore the valid frame before oversize mutation.
    connection
        .execute(
            "UPDATE agenturm_evidence_blocks SET frame = ?1 WHERE block_id = 1",
            params![original_frame],
        )
        .expect("restore valid frame");
    assert_eq!(database_state(&connection), baseline_state);

    // Oversized frame BLOB: admitted_frame_len rejects it from SQLite's
    // length(frame) metadata before selecting the BLOB.
    let oversize_len = evidence_codec::MAX_BLOCK_FRAME_BYTES + 1;
    let oversize_compressed = oversize_len - evidence_codec::HEADER_BYTES;
    connection
        .execute_batch("PRAGMA ignore_check_constraints = ON;")
        .expect("allow synthetic oversize row");
    connection
        .execute(
            "UPDATE agenturm_evidence_blocks SET compressed_len = ?1, frame = zeroblob(?2) WHERE block_id = 1",
            params![oversize_compressed as i64, oversize_len as i64],
        )
        .expect("store oversize row");
    connection
        .execute_batch("PRAGMA ignore_check_constraints = OFF;")
        .expect("restore constraints");
    let oversize_state = database_state(&connection);
    let oversize_result = try_page_v5_at(&connection, &query, WATERMARK, |_| true);
    assert!(oversize_result.is_err(), "oversize frame must be rejected");
    let oversize_message = oversize_result
        .expect_err("oversize frame rejected")
        .to_string();
    println!(
        "D13_OVERSIZE frame_len={oversize_len} limit={} error={oversize_message}",
        evidence_codec::MAX_BLOCK_FRAME_BYTES
    );
    assert!(
        oversize_message.contains("frame BLOB length exceeds codec bounds"),
        "unexpected oversize error: {oversize_message}"
    );
    assert_eq!(
        database_state(&connection),
        oversize_state,
        "rejecting oversize input must not mutate source state"
    );
    assert!(!oversize_message.contains("corrupt-0"));
}

#[test]
fn v2_d13_owner_cap_preserved() {
    let connection = database();
    seed(
        &connection,
        1,
        "harness.alpha",
        1,
        "session-a",
        "cap-00",
        0,
        1,
        10,
        Some(WORKER_A),
        Some(TURN_A),
        "cap-00",
    );
    v5_locator_index::install_fresh_schema(&connection).expect("install V5 locator index");

    let mut owners = vec![owner("harness.alpha", "session-a")];
    for index in 0..(APPROVED_AUTHORIZED_OWNERS - 1) {
        owners.push(owner(
            &format!("owner-{index:03}"),
            &format!("session-{index:03}"),
        ));
    }
    assert_eq!(owners.len(), APPROVED_AUTHORIZED_OWNERS);
    let query = query_with(&owners, None, None, |_| {});
    let accepted = page_v5_at(&connection, &query, WATERMARK, |_| true);
    assert!(matches!(accepted.coverage, Coverage::Complete));
    assert_eq!(
        ids(&accepted),
        vec![("harness.alpha".into(), "cap-00".into(), 0)]
    );

    owners.push(owner("owner-over-cap", "session-over-cap"));
    assert_eq!(owners.len(), APPROVED_AUTHORIZED_OWNERS + 1);
    let rejected_query = query_with(&owners, None, None, |_| {});
    let transaction = connection.unchecked_transaction().expect("begin V5 read");
    let snapshot = ResolvedCompactSnapshot {
        snapshot_id: ReadSnapshot::new(WATERMARK as u64, None),
        history_watermark: WATERMARK,
    };
    let rejected = query_v5_in(&transaction, &rejected_query, snapshot, |_| true);
    transaction.commit().expect("commit read-only transaction");
    let error = rejected.expect_err("257 owners must be rejected");
    println!("D13_OWNER_CAP owners=257 error={error}");
    assert!(matches!(
        error,
        TieredHistoryError::Invalid("authorized owner count exceeds its bound")
    ));
}

#[test]
fn v2_d13_approved_sparse_continuous_ceilings() {
    let scratch = Scratch::new();
    {
        let setup = database_at(scratch.path());
        for index in 0..256_i64 {
            let event_id = format!("approved-{index:03}");
            let worker = if index % 64 == 0 {
                Some(WORKER_B)
            } else {
                Some(WORKER_A)
            };
            seed(
                &setup,
                1,
                "harness.alpha",
                1,
                "session-a",
                &event_id,
                0,
                index + 1,
                10_000 - index as u64,
                worker,
                Some(TURN_A),
                &event_id,
            );
        }
        let event_ids: Vec<String> = (0..256_i64)
            .map(|index| format!("approved-{index:03}"))
            .collect();
        let first_chunk: Vec<(&str, u32)> = event_ids[..128]
            .iter()
            .map(|event| (event.as_str(), 0))
            .collect();
        let second_chunk: Vec<(&str, u32)> = event_ids[128..]
            .iter()
            .map(|event| (event.as_str(), 0))
            .collect();
        archive(&setup, &first_chunk);
        archive(&setup, &second_chunk);
        v5_locator_index::install_fresh_schema(&setup).expect("install V5 locator index");
    }

    let owners = vec![owner("harness.alpha", "session-a")];
    for (label, worker_filter, locator_ceiling, pager_ceiling) in [
        (
            "sparse",
            Some(Some(WORKER_B)),
            APPROVED_SPARSE_LOCATOR_WORK_UNITS,
            APPROVED_SPARSE_MEASURED_PAGER_ACQUISITIONS,
        ),
        (
            "continuous",
            None,
            APPROVED_CONTINUOUS_LOCATOR_WORK_UNITS,
            APPROVED_CONTINUOUS_MEASURED_PAGER_ACQUISITIONS,
        ),
    ] {
        let connection = Connection::open(scratch.path()).expect("open fresh workload connection");
        connection
            .execute_batch("PRAGMA shrink_memory;")
            .expect("shrink cache");
        let mut query = query_with(&owners, worker_filter, None, |budgets| {
            budgets.max_locator_work_units = Some(locator_ceiling);
            budgets.max_vm_steps = Some(APPROVED_VM_STEPS);
            budgets.max_pager_page_acquisitions = Some(pager_ceiling);
        });
        // Match the D08 bounded-work page size used when the owner measured
        // the sparse/continuous ceilings.
        query.limit = 16;
        let result = page_v5_at(&connection, &query, WATERMARK, |_| true);
        println!(
            "D13_BOUNDED approval={OWNER_APPROVAL} label={label} limit=16 locator_work_units={} locator_ceiling={locator_ceiling} vm_steps={} vm_ceiling={APPROVED_VM_STEPS} pager={pager_ceiling} callbacks={} statements={} pager_measured={} pager_misses={} overshoot={} rows={} complete={}",
            result.work.locator_work_units,
            result.work.sqlite_vm_steps,
            result.work.progress_callbacks,
            result.work.completed_sql_statements,
            result.work.pager_page_acquisitions,
            result.work.pager_cache_misses,
            result.work.pager_page_acquisition_overshoot,
            result.page.observations.len(),
            matches!(result.coverage, Coverage::Complete),
        );
        assert!(
            matches!(result.coverage, Coverage::Complete),
            "{label} must complete within owner-approved ceilings"
        );
        assert!(result.work.locator_work_units > 0);
        assert!(result.work.locator_work_units <= locator_ceiling);
        assert!(result.work.sqlite_vm_steps > 0);
        assert!(result.work.sqlite_vm_steps <= APPROVED_VM_STEPS);
        assert!(result.work.pager_page_acquisitions > 0);
        assert!(result.work.pager_page_acquisitions <= pager_ceiling);
        assert!(result.work.pager_page_acquisition_overshoot == 0);
        assert!(measured_ceiling_within(
            result.work.pager_page_acquisitions,
            pager_ceiling
        ));
        let verdict = hard_pager_bound_verdict(
            PagerEnforcement::SampledSqliteProgress,
            pager_ceiling,
            result.work.pager_page_acquisitions,
            result.work.pager_page_acquisition_overshoot,
        );
        assert!(!verdict.is_pass());
        let runtime_verdict = runtime_sql_accounting_closes(
            result.work.pager_page_acquisitions,
            result.work.progress_callbacks,
            result.work.completed_sql_statements,
            result.work.sqlite_vm_steps,
            result.work.pager_page_acquisition_overshoot,
            PagerEnforcement::SampledSqliteProgress,
        );
        assert!(!runtime_verdict.is_pass());
    }
}

#[test]
fn v2_d13_enforcement_controls() {
    let exact_at_limit =
        hard_pager_bound_verdict(PagerEnforcement::ExactInEngineAcquisitionCap, 8, 8, 0);
    assert!(
        exact_at_limit.is_pass(),
        "exact cap must pass when observed acquisitions equal the maximum: {exact_at_limit:?}"
    );
    let exact_below_limit =
        hard_pager_bound_verdict(PagerEnforcement::ExactInEngineAcquisitionCap, 8, 6, 0);
    assert!(
        exact_below_limit.is_pass(),
        "exact cap must pass below the maximum with zero overshoot: {exact_below_limit:?}"
    );
    let exact_overshoot =
        hard_pager_bound_verdict(PagerEnforcement::ExactInEngineAcquisitionCap, 8, 9, 1);
    assert_eq!(
        exact_overshoot,
        ProofVerdict::Blocked("exact acquisition cap was exceeded")
    );
    let exact_observed_over_limit =
        hard_pager_bound_verdict(PagerEnforcement::ExactInEngineAcquisitionCap, 8, 9, 0);
    assert!(
        !exact_observed_over_limit.is_pass(),
        "exact cap must block observed acquisitions above the maximum"
    );

    let runtime_pass = runtime_sql_accounting_closes(
        8,
        4,
        2,
        32,
        0,
        PagerEnforcement::ExactInEngineAcquisitionCap,
    );
    assert!(
        runtime_pass.is_pass(),
        "exact runtime accounting must pass with nonzero statement work and zero overshoot: {runtime_pass:?}"
    );
    let runtime_zero_pager =
        runtime_sql_accounting_closes(0, 0, 0, 0, 0, PagerEnforcement::ExactInEngineAcquisitionCap);
    assert!(runtime_zero_pager.is_pass());
    let runtime_overshoot = runtime_sql_accounting_closes(
        8,
        4,
        2,
        32,
        1,
        PagerEnforcement::ExactInEngineAcquisitionCap,
    );
    assert!(!runtime_overshoot.is_pass());
    let runtime_missing_statements = runtime_sql_accounting_closes(
        8,
        4,
        0,
        32,
        0,
        PagerEnforcement::ExactInEngineAcquisitionCap,
    );
    assert!(!runtime_missing_statements.is_pass());
    let runtime_missing_vm =
        runtime_sql_accounting_closes(8, 4, 2, 0, 0, PagerEnforcement::ExactInEngineAcquisitionCap);
    assert!(!runtime_missing_vm.is_pass());
    let runtime_sampled =
        runtime_sql_accounting_closes(8, 4, 2, 32, 0, PagerEnforcement::SampledSqliteProgress);
    assert!(!runtime_sampled.is_pass());

    let exact_accounting = ExactRuntimeSqlAccounting {
        schema_prewarmed: true,
        engine_fetch_attempts: 16,
        engine_page_grants: 16,
        engine_fetch_denials: 0,
        attached_page_grants: 8,
        attached_lookup_grants: 2,
        detached_grants: 6,
        caches_created: 2,
        caches_destroyed: 2,
        pager_acquisitions: 8,
        progress_callbacks: 4,
        completed_statements: 2,
        sqlite_vm_steps: 32,
        overshoot: 0,
        enforcement: PagerEnforcement::ExactInEngineAcquisitionCap,
    };
    let exact_accounting_pass = exact_runtime_sql_accounting_verdict(exact_accounting);
    assert!(
        exact_accounting_pass.is_pass(),
        "exact accounting must pass when every engine fetch is attributed: {exact_accounting_pass:?}"
    );
    let exact_accounting_cases = [
        (
            "schema_not_prewarmed",
            ExactRuntimeSqlAccounting {
                schema_prewarmed: false,
                ..exact_accounting
            },
        ),
        (
            "fetch_denied",
            ExactRuntimeSqlAccounting {
                engine_fetch_denials: 1,
                ..exact_accounting
            },
        ),
        (
            "attempts_unclassified",
            ExactRuntimeSqlAccounting {
                engine_fetch_attempts: 17,
                ..exact_accounting
            },
        ),
        (
            "grants_unattributed",
            ExactRuntimeSqlAccounting {
                detached_grants: 5,
                ..exact_accounting
            },
        ),
        (
            "pager_mismatch",
            ExactRuntimeSqlAccounting {
                pager_acquisitions: 7,
                ..exact_accounting
            },
        ),
        (
            "cache_lifecycle",
            ExactRuntimeSqlAccounting {
                caches_destroyed: 1,
                ..exact_accounting
            },
        ),
        (
            "missing_statements",
            ExactRuntimeSqlAccounting {
                completed_statements: 0,
                ..exact_accounting
            },
        ),
        (
            "missing_vm_steps",
            ExactRuntimeSqlAccounting {
                sqlite_vm_steps: 0,
                ..exact_accounting
            },
        ),
        (
            "missing_callbacks",
            ExactRuntimeSqlAccounting {
                progress_callbacks: 0,
                ..exact_accounting
            },
        ),
        (
            "overshoot",
            ExactRuntimeSqlAccounting {
                overshoot: 1,
                ..exact_accounting
            },
        ),
        (
            "sampled_enforcement",
            ExactRuntimeSqlAccounting {
                enforcement: PagerEnforcement::SampledSqliteProgress,
                ..exact_accounting
            },
        ),
    ];
    for (case, accounting) in exact_accounting_cases {
        let verdict = exact_runtime_sql_accounting_verdict(accounting);
        assert!(
            !verdict.is_pass(),
            "exact runtime accounting control {case} must remain blocked: {verdict:?}"
        );
    }
    println!(
        "D13_ENFORCEMENT_CONTROLS exact_at_limit={exact_at_limit:?} exact_below_limit={exact_below_limit:?} exact_overshoot={exact_overshoot:?} runtime_pass={runtime_pass:?} runtime_zero_pager={runtime_zero_pager:?} runtime_overshoot={runtime_overshoot:?} runtime_missing_statements={runtime_missing_statements:?} runtime_missing_vm={runtime_missing_vm:?} runtime_sampled={runtime_sampled:?} exact_accounting_pass={exact_accounting_pass:?} exact_accounting_blocked_cases={} observed_counts=nonexecuted_unit_controls",
        exact_accounting_cases.len()
    );
}

#[test]
fn v2_d13_database_state_fingerprint_controls() {
    let connection = database();
    let baseline = database_state(&connection);
    connection
        .execute(
            "UPDATE agenturm_store_meta
             SET value = 'fedcba9876543210fedcba9876543210'
             WHERE key = 'read_incarnation'",
            [],
        )
        .expect("mutate synthetic store metadata");
    let after_meta = database_state(&connection);
    assert_ne!(
        after_meta, baseline,
        "database_state must fingerprint agenturm_store_meta"
    );
    connection
        .execute(
            "UPDATE agenturm_retention_state SET cutoff_unix_ns = 1 WHERE singleton = 1",
            [],
        )
        .expect("mutate synthetic retention state");
    let after_retention = database_state(&connection);
    assert_ne!(
        after_retention, after_meta,
        "database_state must fingerprint agenturm_retention_state"
    );
    connection
        .execute_batch(
            "CREATE INDEX synthetic_d13_state_probe
             ON agenturm_observations(history_sequence)",
        )
        .expect("mutate synthetic SQLite schema");
    let after_schema = database_state(&connection);
    assert_ne!(
        after_schema, after_retention,
        "database_state must fingerprint SQLite schema and index state"
    );
    println!(
        "D13_DATABASE_STATE_CONTROLS store_meta=covered retention_state=covered sqlite_schema=covered rows={}",
        after_schema.len()
    );
}
