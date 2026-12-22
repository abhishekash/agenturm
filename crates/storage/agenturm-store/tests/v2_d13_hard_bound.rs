//! Independent D13 proof for the hard runtime pager bound and exact runtime
//! SQL accounting, using a test-only SQLite page-cache wrapper.

#![allow(dead_code)]

#[path = "../src/evidence_blocks.rs"]
mod evidence_blocks;
#[path = "../src/evidence_codec.rs"]
mod evidence_codec;
#[path = "../src/evidence_envelope.rs"]
mod evidence_envelope;
#[path = "../src/evidence_locator.rs"]
mod evidence_locator;
#[path = "v2_d13_hard_bound_support/mod.rs"]
mod hard_bound;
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

use agenturm_kernel::ReadSnapshot;
use agenturm_sqlite_metrics::{PagerPageAcquisitions, PagerPageScope};
use hard_bound::CapSnapshot;
use rusqlite::Connection;
use std::path::Path;
use std::process::Command;
use support::*;
use tiered_history::{
    Coverage, ReadBudgets, ResolvedCompactSnapshot, TieredHistoryError, TieredHistoryQuery,
    TieredHistoryResult, query_v5_in,
};

const WATERMARK: i64 = 1_000;
const CHILD_ENV: &str = "AGENTURM_V2_D13_HARD_BOUND_CHILD";
const EVIDENCE_MARKER: &str = "D13_HARD_BOUND_EVIDENCE ";

fn query_with<'a>(
    owners: &'a [evidence_blocks::EvidenceOwner],
    worker_filter: Option<Option<&'a str>>,
    adjust: impl FnOnce(&mut ReadBudgets),
) -> TieredHistoryQuery<'a> {
    let mut query = request(owners, 64, None);
    query.worker_filter = worker_filter;
    query.latest_revision_only = true;
    let budgets = &mut query.budgets;
    budgets.max_decoded_records = 512;
    budgets.max_decoded_bytes = 4 * 1024 * 1024;
    budgets.max_block_reads = 8;
    budgets.max_candidate_keys = 4_096;
    budgets.max_locator_work_units = Some(1_000_000);
    budgets.max_vm_steps = Some(100_000_000);
    budgets.max_pager_page_acquisitions = Some(10_000_000);
    adjust(budgets);
    query
}

fn seed_fixture(connection: &Connection) {
    for index in 0..40_i64 {
        let event_id = format!("hb-{index:02}");
        seed(
            connection,
            1,
            "harness.alpha",
            1,
            "session-a",
            &event_id,
            0,
            index + 1,
            500 - index as u64,
            if index % 3 == 0 {
                Some(WORKER_B)
            } else {
                Some(WORKER_A)
            },
            Some(TURN_A),
            &event_id,
        );
    }
    v5_locator_index::install_fresh_schema(connection).expect("install v5 schema");
}

struct ReadRun {
    outcome: Result<TieredHistoryResult, TieredHistoryError>,
    pager: PagerPageAcquisitions,
    engine: CapSnapshot,
}

fn run_read(
    path: &Path,
    owners: &[evidence_blocks::EvidenceOwner],
    snapshot: ResolvedCompactSnapshot,
    prewarm_schema: bool,
    cap: u64,
    pager_budget: u64,
) -> ReadRun {
    hard_bound::reset(u64::MAX);
    let connection = Connection::open(path).expect("open synthetic database");
    if prewarm_schema {
        let tables: i64 = connection
            .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
            .expect("prewarm SQLite schema");
        assert!(tables > 0, "schema prewarm must load the synthetic schema");
    }
    let tx = connection
        .unchecked_transaction()
        .expect("begin read transaction");
    let outer_pager = PagerPageScope::start(&connection).expect("start outer pager scope");
    hard_bound::reset(cap);
    let query = query_with(owners, Some(Some(WORKER_B)), |budgets| {
        budgets.max_pager_page_acquisitions = Some(pager_budget);
    });
    let outcome = query_v5_in(&tx, &query, snapshot, |_| true);
    let engine = hard_bound::snapshot();
    let pager = outer_pager.snapshot().expect("snapshot outer pager scope");
    let _ = tx.rollback();
    ReadRun {
        outcome,
        pager,
        engine,
    }
}

fn exact_accounting(
    prewarmed: bool,
    pager: PagerPageAcquisitions,
    engine: CapSnapshot,
    result: &TieredHistoryResult,
) -> ExactRuntimeSqlAccounting {
    ExactRuntimeSqlAccounting {
        schema_prewarmed: prewarmed,
        engine_fetch_attempts: engine.attempts,
        engine_page_grants: engine.granted,
        engine_fetch_denials: engine.denied,
        attached_page_grants: engine.attached_page_grants,
        attached_lookup_grants: engine.attached_lookup_grants,
        detached_grants: engine.detached_grants,
        caches_created: engine.caches_created,
        caches_destroyed: engine.caches_destroyed,
        pager_acquisitions: pager.page_acquisitions(),
        progress_callbacks: result.work.progress_callbacks,
        completed_statements: result.work.completed_sql_statements,
        sqlite_vm_steps: result.work.sqlite_vm_steps,
        overshoot: result.work.pager_page_acquisition_overshoot,
        enforcement: PagerEnforcement::ExactInEngineAcquisitionCap,
    }
}

fn completed(run: &ReadRun) -> &TieredHistoryResult {
    match &run.outcome {
        Ok(result) => {
            assert!(
                matches!(result.coverage, Coverage::Complete),
                "expected complete read, got {:?}",
                result.coverage
            );
            result
        }
        Err(error) => panic!("expected complete read, got error: {error:?}"),
    }
}

fn run_child() {
    hard_bound::install();
    let scratch = Scratch::new();
    let setup = database_at(scratch.path());
    seed_fixture(&setup);
    drop(setup);
    let owners = vec![owner("harness.alpha", "session-a")];
    let snapshot = ResolvedCompactSnapshot {
        snapshot_id: ReadSnapshot::new(WATERMARK as u64, None),
        history_watermark: WATERMARK,
    };

    // Baseline prewarmed read with no active exact cap: every page fetch is
    // granted and every grant is attributed to an attached or detached cache.
    let baseline_run = run_read(
        scratch.path(),
        &owners,
        snapshot,
        true,
        u64::MAX,
        10_000_000,
    );
    let baseline = completed(&baseline_run);
    let baseline_pager = baseline_run.pager.page_acquisitions();
    let baseline_engine = baseline_run.engine;
    assert!(baseline_pager > 0, "baseline must acquire SQLite pages");
    assert_eq!(
        baseline.work.pager_page_acquisitions, baseline_pager,
        "query budget accounting must match independent outer DBSTATUS scope"
    );
    assert_eq!(
        baseline_engine.attached_page_grants, baseline_pager,
        "DBSTATUS attached acquisitions must match attached page grants"
    );
    assert_eq!(
        baseline_engine.attached_lookup_grants, 0,
        "baseline should not use unattributed attached lookups"
    );
    assert!(
        baseline_engine.detached_grants > 0,
        "removed/temp SQLite caches must be counted by the engine wrapper"
    );
    assert!(
        baseline_engine.granted > baseline_pager,
        "attached DBSTATUS alone undercounts engine page fetches"
    );
    assert_eq!(
        baseline_engine.granted,
        baseline_engine.attached_page_grants
            + baseline_engine.attached_lookup_grants
            + baseline_engine.detached_grants
    );
    assert_eq!(
        baseline_engine.caches_created, baseline_engine.caches_destroyed,
        "transient SQLite caches must close inside the read window"
    );
    assert!(baseline_engine.caches_created > 0);
    assert!(baseline_engine.denied == 0);
    assert!(baseline.work.completed_sql_statements > 0);
    assert!(baseline.work.sqlite_vm_steps > 0);
    assert!(baseline.work.progress_callbacks > 0);
    assert_eq!(baseline.work.pager_page_acquisition_overshoot, 0);
    let baseline_exact = exact_accounting(true, baseline_run.pager, baseline_engine, baseline);
    assert!(
        exact_runtime_sql_accounting_verdict(baseline_exact).is_pass(),
        "prewarmed exact runtime SQL accounting must close"
    );
    assert!(
        hard_pager_bound_verdict(
            PagerEnforcement::ExactInEngineAcquisitionCap,
            baseline_engine.granted,
            baseline_engine.granted,
            0,
        )
        .is_pass()
    );

    // Exact cap equal to baseline engine grants: the normal read still
    // completes, with zero denials and the same result shape.
    let exact_cap = baseline_engine.granted;
    let exact_run = run_read(
        scratch.path(),
        &owners,
        snapshot,
        true,
        exact_cap,
        10_000_000,
    );
    let exact_result = completed(&exact_run);
    assert_eq!(exact_run.engine.granted, exact_cap);
    assert_eq!(exact_run.engine.denied, 0);
    assert_eq!(exact_run.engine.attempts, exact_cap);
    assert_eq!(exact_run.pager.page_acquisitions(), baseline_pager);
    assert_eq!(
        exact_result.work.pager_page_acquisitions,
        exact_run.pager.page_acquisitions()
    );
    assert_eq!(
        exact_result.work.completed_sql_statements,
        baseline.work.completed_sql_statements
    );
    assert_eq!(
        exact_result.work.sqlite_vm_steps,
        baseline.work.sqlite_vm_steps
    );
    assert!(
        hard_pager_bound_verdict(
            PagerEnforcement::ExactInEngineAcquisitionCap,
            exact_cap,
            exact_run.engine.granted,
            exact_result.work.pager_page_acquisition_overshoot,
        )
        .is_pass()
    );
    let exact_accounting_verdict =
        exact_accounting(true, exact_run.pager, exact_run.engine, exact_result);
    assert!(exact_runtime_sql_accounting_verdict(exact_accounting_verdict).is_pass());

    // One page below baseline: the engine denies the fetch and the read fails
    // closed without ever granting more than the cap.
    let under_cap = baseline_engine.granted - 1;
    let under_run = run_read(
        scratch.path(),
        &owners,
        snapshot,
        true,
        under_cap,
        10_000_000,
    );
    assert!(
        under_run.outcome.is_err(),
        "cap one below baseline must fail closed"
    );
    assert!(under_run.engine.denied > 0);
    assert!(under_run.engine.granted <= under_cap);
    assert_eq!(
        under_run.engine.attempts,
        under_run.engine.granted + under_run.engine.denied
    );
    assert!(under_run.pager.page_acquisitions() <= under_cap);
    assert_eq!(
        under_run.pager.page_acquisitions(),
        under_run.engine.attached_page_grants
    );
    assert!(
        hard_pager_bound_verdict(
            PagerEnforcement::ExactInEngineAcquisitionCap,
            under_cap,
            under_run.engine.granted,
            0,
        )
        .is_pass()
    );

    // A tiny cap of one acquisition: fail closed after exactly one grant.
    let tiny_cap = 1;
    let tiny_run = run_read(
        scratch.path(),
        &owners,
        snapshot,
        true,
        tiny_cap,
        10_000_000,
    );
    assert!(tiny_run.outcome.is_err());
    assert_eq!(tiny_run.engine.granted, tiny_cap);
    assert!(tiny_run.engine.denied > 0);
    assert!(tiny_run.pager.page_acquisitions() <= tiny_cap);
    assert!(
        hard_pager_bound_verdict(
            PagerEnforcement::ExactInEngineAcquisitionCap,
            tiny_cap,
            tiny_run.engine.granted,
            0,
        )
        .is_pass()
    );

    // Fresh connection without schema prewarm reproduces the original BLOCKED
    // runtime SQL accounting outcome: internal schema-init SQL runs before
    // trace/profile accounting, so engine grants and pager acquisitions rise
    // while completed statements and VM steps do not account for that work.
    let fresh_run = run_read(
        scratch.path(),
        &owners,
        snapshot,
        false,
        u64::MAX,
        10_000_000,
    );
    let fresh = completed(&fresh_run);
    assert!(fresh_run.engine.denied == 0);
    assert!(
        fresh_run.engine.granted > baseline_engine.granted,
        "schema initialization must add engine page fetches"
    );
    assert!(
        fresh_run.pager.page_acquisitions() > baseline_pager,
        "schema initialization must add attached pager acquisitions"
    );
    assert_eq!(
        fresh.work.completed_sql_statements, baseline.work.completed_sql_statements,
        "internal schema SQL is not included in completed statement accounting"
    );
    assert_eq!(
        fresh.work.sqlite_vm_steps, baseline.work.sqlite_vm_steps,
        "internal schema SQL is not included in VM step accounting"
    );
    let fresh_verdict = exact_runtime_sql_accounting_verdict(exact_accounting(
        false,
        fresh_run.pager,
        fresh_run.engine,
        fresh,
    ));
    assert!(
        !fresh_verdict.is_pass(),
        "fresh unpreamed schema path must stay BLOCKED"
    );
    assert!(matches!(fresh_verdict, ProofVerdict::Blocked(_)));

    // Sampled progress negative control: with the engine cap disabled and a
    // pager budget of one, sampled progress overshoots the budget and neither
    // the sampled hard-bound verdict nor sampled runtime accounting passes.
    let sampled_run = run_read(scratch.path(), &owners, snapshot, true, u64::MAX, 1);
    let sampled = match &sampled_run.outcome {
        Ok(result) => {
            assert!(
                matches!(result.coverage, Coverage::Incomplete { .. }),
                "sampled pager budget must return incomplete coverage"
            );
            result
        }
        Err(error) => panic!("sampled pager budget unexpectedly failed: {error:?}"),
    };
    assert!(
        sampled.work.pager_page_acquisitions > 1,
        "sampled pager accounting must overshoot the budget of one"
    );
    assert!(sampled.work.pager_page_acquisition_overshoot >= 1);
    assert!(sampled_run.pager.page_acquisitions() > 1);
    assert!(sampled_run.engine.granted > 1);
    assert!(
        !hard_pager_bound_verdict(
            PagerEnforcement::SampledSqliteProgress,
            1,
            sampled.work.pager_page_acquisitions,
            sampled.work.pager_page_acquisition_overshoot,
        )
        .is_pass(),
        "sampled progress must not close the hard pager bound"
    );
    assert!(
        !runtime_sql_accounting_closes(
            sampled.work.pager_page_acquisitions,
            sampled.work.progress_callbacks,
            sampled.work.completed_sql_statements,
            sampled.work.sqlite_vm_steps,
            sampled.work.pager_page_acquisition_overshoot,
            PagerEnforcement::SampledSqliteProgress,
        )
        .is_pass(),
        "sampled progress must not close runtime SQL accounting"
    );

    println!(
        "{EVIDENCE_MARKER}baseline_pager={baseline_pager} baseline_engine_grants={} attached_grants={} attached_lookup_grants={} detached_grants={} detached_caches={} statements={} vm_steps={} callbacks={} exact_runtime_verdict=Pass exact_hard_bound_verdict=Pass exact_cap={exact_cap} exact_cap_completed=1 under_cap_granted={} under_cap_denied={} under_cap_pager={} tiny_cap_granted={} tiny_cap_denied={} tiny_cap_pager={} fresh_pager={} fresh_engine_grants={} fresh_exact_verdict=Blocked sampled_pager={} sampled_engine_grants={} sampled_overshoot={} sampled_hard_verdict=Blocked sampled_runtime_verdict=Blocked",
        baseline_engine.granted,
        baseline_engine.attached_page_grants,
        baseline_engine.attached_lookup_grants,
        baseline_engine.detached_grants,
        baseline_engine.caches_created,
        baseline.work.completed_sql_statements,
        baseline.work.sqlite_vm_steps,
        baseline.work.progress_callbacks,
        under_run.engine.granted,
        under_run.engine.denied,
        under_run.pager.page_acquisitions(),
        tiny_run.engine.granted,
        tiny_run.engine.denied,
        tiny_run.pager.page_acquisitions(),
        fresh_run.pager.page_acquisitions(),
        fresh_run.engine.granted,
        sampled.work.pager_page_acquisitions,
        sampled_run.engine.granted,
        sampled.work.pager_page_acquisition_overshoot,
    );
}

#[test]
#[ignore = "spawned in an isolated child process by v2_d13_hard_bound_exact_runtime_accounting"]
fn v2_d13_hard_bound_child_probe() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    run_child();
}

#[test]
fn v2_d13_hard_bound_exact_runtime_accounting() {
    let executable = std::env::current_exe().expect("current test executable");
    let output = Command::new(executable)
        .args([
            "--ignored",
            "--exact",
            "v2_d13_hard_bound_child_probe",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_ENV, "1")
        .output()
        .expect("run isolated hard-bound child probe");
    assert!(
        output.status.success(),
        "hard-bound child failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let evidence = stdout
        .lines()
        .find_map(|line| line.find(EVIDENCE_MARKER).map(|index| &line[index..]))
        .unwrap_or_else(|| panic!("missing {EVIDENCE_MARKER} in child output:\n{stdout}"));
    assert!(evidence.contains("exact_runtime_verdict=Pass"));
    assert!(evidence.contains("exact_hard_bound_verdict=Pass"));
    assert!(evidence.contains("fresh_exact_verdict=Blocked"));
    assert!(evidence.contains("sampled_hard_verdict=Blocked"));
    assert!(evidence.contains("sampled_runtime_verdict=Blocked"));
    println!("{evidence}");
}
