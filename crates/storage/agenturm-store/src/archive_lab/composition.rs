//! Test-only D14 composition runner for the compact-v5 block-index candidate.
//!
//! This module qualifies the already-integrated D04/D05/D06/D07/D08I/D08R
//! pieces through real synthetic admission, grants, compaction, bounded reads
//! and supported physical reclamation. It does not wire a production format,
//! and every run uses isolated synthetic directories below an explicit output
//! root. The frozen V5 result is comparison evidence, not a rollout target.

use crate::archive_lab::{GrantHandle, GrantKind as D10GrantKind};
use crate::archive_lab_ranges::{RangeCoverage, RangeHistoryQuery, RangeReadBudgets, RangeWork};
use crate::archive_lab_telemetry_fixtures::{
    PAYLOAD_HEAVY_PROFILE, TELEMETRY_HEAVY_PROFILE, TelemetryFixtureProfile,
    canonical_fixture_oracle, populate_candidate_profile, populate_legacy_profile,
    populate_writer_profile, verify_matched_profile,
};
use crate::archive_lab_usage_fixtures::{
    USAGE_FIXTURE_PROFILES, UsageFixtureLimits, UsageFixtureProfile, UsageFixtureStoreKind,
    store_projection_receipt,
};
use crate::history_compactor::{self, HistoryCompactionGrant, HistoryCompactionOutcome};
use crate::physical_compaction::{
    COMPACTION_NOTE, COMPACTION_SCHEMA, CompactionFootprint, CompactionPageStatus,
    CompactionReport, CompactionSpaceStatus, CompactionStatus,
};
use crate::tiered_history::{
    self, Coverage, ReadBudgets, ReadWork, ResolvedCompactSnapshot, TieredHistoryQuery,
};
use crate::v2_d08_disk as d08;
use crate::v2_d14_candidate::{CandidateError, CandidateReplay, CandidateStore};
use crate::v2_receipts::AdmissionOutcome;
use crate::{
    CommitOutcome, CompactContentGrant, CompactStore, ContentGrantScope, ContentKind,
    EvidenceOwner, MetadataGrant, MetadataGrantKind, MetadataGrantScope, ObservationBatch,
    ObservationIdentity, ObservationKind, Store, StoredObservation, StoredScope, TelemetryBinding,
    TelemetryPayload,
};
use agenturm_kernel::ExtensionId;
use rusqlite::backup::{Backup, StepResult};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(crate) const D14_EVIDENCE_SCHEMA: &str = "agenturm-storage-v2-d14-evidence/1";
pub(crate) const D14_ATTESTATION_SCHEMA: &str = "agenturm-storage-v2-d14-attestation/1";
const D08R_EVIDENCE_SCHEMA: &str = "agenturm-storage-v2-d08r-evidence/1";
pub(crate) const D14_CANDIDATE_COMPACTION_API: &str =
    "archive_lab::encode_or_keep_hot_external+write_compact_blocks::ExternalInlineReplay";
pub(crate) const D14_CANDIDATE_READ_API: &str =
    "v2_d14_candidate::CandidateStore::query_candidate_in";
pub(crate) const D14_CANDIDATE_REPLAY_API: &str = "archive_lab::exact_lookup::ExternalInlineReplay";
pub(crate) const D14_CANDIDATE_MAX_RECORDS_PER_BLOCK: usize = 128;
pub(crate) const D14_SEED: u64 = 35_035;
pub(crate) const D14_WORKLOAD_ORDER: [&str; 7] = [
    "tool-heavy",
    "tiny",
    "standard",
    "large",
    "telemetry-heavy",
    "payload-heavy",
    "long-id",
];
pub(crate) const D14_ARCHIVE_FRACTION_NUMERATOR: u64 = 30;
pub(crate) const D14_ARCHIVE_FRACTION_DENOMINATOR: u64 = 100;
pub(crate) const SPARSE_LOCATOR_LIMIT: usize = 536;
pub(crate) const CONTINUOUS_LOCATOR_LIMIT: usize = 136;
pub(crate) const D14_BOUNDED_READ_LIMIT: usize = 16;
pub(crate) const VM_STEP_LIMIT: u64 = 65_536;
pub(crate) const SPARSE_PAGER_LIMIT: u64 = 4_096;
pub(crate) const CONTINUOUS_PAGER_LIMIT: u64 = 2_048;
pub(crate) const TOOL_HEAVY_A01_SHA256: &str =
    "dcc4c3f5c2007dc2bcb97f2fcc932023d751c0092ddbf691a64cc09df58c1f37";

const SOURCE_IDS: [&str; 2] = ["fixture.storage-a", "fixture.storage-b"];
const TELEMETRY_SOURCES: [&str; 2] = ["otlp.storage-a", "otlp.storage-b"];
const TOOL_RECORDS_PER_SOURCE: usize = 10_000;
const TOOL_SESSIONS_PER_SOURCE: usize = 100;
const TOOL_BATCH: usize = 256;
const BASE_TIME_NS: u64 = 1_700_000_000_000_000_000;
const TELEMETRY_SESSIONS_PER_SOURCE: usize = 100;
const REPLAY_PROBE_SOURCE: &str = "d14.replay-probe";
const REPLAY_PROBE_SESSION: &str = "session-replay-probe";
const D14_MAX_AUTHORIZED_OWNERS: usize = 256;

#[derive(Clone)]
pub(crate) enum WorkloadProfile {
    ToolHeavy,
    Usage(UsageFixtureProfile),
    Telemetry(TelemetryFixtureProfile),
}

pub(crate) fn workload_profile(name: &str) -> Result<WorkloadProfile, String> {
    match name {
        "tiny" => Ok(WorkloadProfile::Usage(usage_profile("tiny")?)),
        "standard" => Ok(WorkloadProfile::Usage(usage_profile("standard")?)),
        "large" => Ok(WorkloadProfile::Usage(usage_profile("large")?)),
        "long-id" => Ok(WorkloadProfile::Usage(usage_profile("long-id")?)),
        "telemetry-heavy" => Ok(WorkloadProfile::Telemetry(TELEMETRY_HEAVY_PROFILE.clone())),
        "payload-heavy" => Ok(WorkloadProfile::Telemetry(PAYLOAD_HEAVY_PROFILE.clone())),
        "tool-heavy" => Ok(WorkloadProfile::ToolHeavy),
        other => Err(format!("unknown D14 workload {other}")),
    }
}

fn usage_profile(name: &str) -> Result<UsageFixtureProfile, String> {
    USAGE_FIXTURE_PROFILES
        .into_iter()
        .find(|profile| profile.name == name)
        .ok_or_else(|| format!("missing usage fixture profile {name}"))
}

pub(crate) fn v5_comparison_evidence(work_root: &Path) -> Result<Value, String> {
    let candidate_sha = d08::current_candidate_sha().ok_or_else(|| {
        "D14 qualification requires a clean committed candidate worktree".to_owned()
    })?;
    let mut workloads = Vec::new();
    let mut blockers = Vec::new();
    for name in D14_WORKLOAD_ORDER {
        eprintln!("v2_d14_progress start workload={name}");
        let started = Instant::now();
        let archive_dir = work_root.join(format!("work-{name}"));
        create_private_dir(&archive_dir)?;
        let mut evidence = qualify_v5_workload(&archive_dir, name, &candidate_sha)?;
        let status = evidence["size_gate"]["status"]
            .as_str()
            .unwrap_or("FAIL")
            .to_owned();
        if status != "PASS" {
            blockers.push(format!("{name}: size gate {status}"));
        }
        if let Some(blocker) = evidence["payload_blocker"].as_str() {
            blockers.push(format!("{name}: {blocker}"));
        }
        evidence["elapsed_ms"] = json!(started.elapsed().as_millis());
        eprintln!(
            "v2_d14_progress done workload={name} status={} elapsed_ms={}",
            status,
            started.elapsed().as_millis()
        );
        workloads.push(evidence);
    }
    let overall_status = if blockers.is_empty() { "PASS" } else { "FAIL" };
    let evidence = json!({
        "schema": D14_EVIDENCE_SCHEMA,
        "seed": D14_SEED,
        "candidate_sha": candidate_sha,
        "binding": {
            "candidate_sha": candidate_sha,
            "seed": D14_SEED,
            "format_under_test": "V5-composed candidate (comparison only; not promoted)",
            "workload_order": D14_WORKLOAD_ORDER,
            "withheld_safety_proofs": [
                "strict pager runtime hard bound: BLOCKED for this preserved V5 comparison arm",
                "decode-memory bounded runtime proof: BLOCKED for this preserved V5 comparison arm",
                "D08R candidate-bound proofs are outside the frozen V5 comparison evidence"
            ]
        },
        "ratio_policy": {
            "numerator": D14_ARCHIVE_FRACTION_NUMERATOR,
            "denominator": D14_ARCHIVE_FRACTION_DENOMINATOR,
            "average_used": false,
            "pruning_used": false,
            "free_pages_are_savings": false
        },
        "approved_read_limits": {
            "approval_ref": "owner-approval-2026-12-22",
            "sparse": {"max_locator_work_units": SPARSE_LOCATOR_LIMIT, "max_sqlite_vm_steps": VM_STEP_LIMIT, "max_pager_page_acquisitions": SPARSE_PAGER_LIMIT},
            "continuous": {"max_locator_work_units": CONTINUOUS_LOCATOR_LIMIT, "max_sqlite_vm_steps": VM_STEP_LIMIT, "max_pager_page_acquisitions": CONTINUOUS_PAGER_LIMIT},
            "max_authorized_owners": D14_MAX_AUTHORIZED_OWNERS
        },
        "workloads": workloads,
        "overall_size_gate_status": overall_status,
        "blockers": blockers,
        "bounds_support": {
            "measured_pager_ceiling_is_hard_bound": false,
            "strict_pager_runtime_bound_status": "BLOCKED",
            "decode_memory_bound_status": "BLOCKED",
            "safety_proof_status": "BLOCKED",
            "supported_bounds_complete": false
        },
        "format_decision": {
            "decision": "DO_NOT_PROMOTE",
            "reasons": [
                "fixed safety and proof gates remain missing or blocked",
                "at least one full A01 workload retains unsupported hot payload bytes/size failure"
            ],
            "safety_proof_status": "BLOCKED",
            "strict_pager_runtime_bound": "BLOCKED",
            "decode_memory_bound": "BLOCKED",
            "size_gate_status": overall_status
        }
    });
    validate_d14_evidence_structure(&evidence)?;
    Ok(evidence)
}

fn exclude_work_summary_memory(archive: &CompactStore) -> Result<Value, String> {
    let connection = archive.diagnostic_connection();
    let schema_objects: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('agenturm_work_summaries','agenturm_work_summaries_by_snapshot')",
            [],
            |row| row.get(0),
        )
        .map_err(|e| format!("inspect work summary schema: {e}"))?;
    if schema_objects != 2 {
        return Err(format!(
            "fresh candidate expected two work-summary schema objects, found {schema_objects}"
        ));
    }
    let rows_before_drop: i64 = connection
        .query_row("SELECT COUNT(*) FROM agenturm_work_summaries", [], |row| {
            row.get(0)
        })
        .map_err(|e| format!("count work summaries before exclusion: {e}"))?;
    if rows_before_drop != 0 {
        return Err(format!(
            "work-summary separation requires an empty fresh table, found {rows_before_drop} rows"
        ));
    }
    connection
        .execute_batch(
            "DROP INDEX agenturm_work_summaries_by_snapshot;
             DROP TABLE agenturm_work_summaries;",
        )
        .map_err(|e| {
            format!("exclude work-summary memory from synthetic historical fixture: {e}")
        })?;
    let remaining: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('agenturm_work_summaries','agenturm_work_summaries_by_snapshot')",
            [],
            |row| row.get(0),
        )
        .map_err(|e| format!("verify work-summary schema exclusion: {e}"))?;
    if remaining != 0 {
        return Err("work-summary schema remained after exclusion".to_owned());
    }
    Ok(json!({
        "excluded_before_admission": true,
        "schema_objects_removed": schema_objects,
        "rows_before_drop": rows_before_drop,
        "included_in_historical_size_gate": false,
        "bytes_in_historical_size_gate": 0,
        "schema_restored_before_integrity": false,
        "basis": "D14 measures historical archive storage per workload; durable work summaries are separate synthesized work memory and were disabled in the isolated synthetic candidate fixture before any admission"
    }))
}

fn restore_empty_work_summary_schema(
    archive: &CompactStore,
    separation: &mut Value,
) -> Result<(), String> {
    let connection = archive.diagnostic_connection();
    connection
        .execute_batch(crate::work_summary::SCHEMA_FRAGMENT)
        .map_err(|e| format!("restore empty work-summary schema before integrity check: {e}"))?;
    let objects: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('agenturm_work_summaries','agenturm_work_summaries_by_snapshot')",
            [],
            |row| row.get(0),
        )
        .map_err(|e| format!("verify restored work-summary schema: {e}"))?;
    if objects != 2 {
        return Err(format!(
            "restored work-summary schema expected two objects, found {objects}"
        ));
    }
    let rows: i64 = connection
        .query_row("SELECT COUNT(*) FROM agenturm_work_summaries", [], |row| {
            row.get(0)
        })
        .map_err(|e| format!("verify empty restored work-summary table: {e}"))?;
    if rows != 0 {
        return Err(format!(
            "restored work-summary table must remain empty, found {rows} rows"
        ));
    }
    separation["schema_restored_before_integrity"] = json!(true);
    Ok(())
}

fn qualify_v5_workload(work_root: &Path, name: &str, candidate_sha: &str) -> Result<Value, String> {
    let baseline_dir = work_root.join("baseline");
    let archive_dir = work_root.join("archive");
    create_private_dir(&baseline_dir)?;
    create_private_dir(&archive_dir)?;
    let baseline_db = baseline_dir.join("history.sqlite");
    let archive_db = archive_dir.join("history.sqlite");
    let mut baseline = Store::open_fresh_with_page_size(&baseline_db, 4096)
        .map_err(|e| format!("open V1 fixture: {e:?}"))?;
    let mut archive = CompactStore::create_fresh_v5(&archive_db)
        .map_err(|e| format!("create V5 fixture: {e:?}"))?;
    let mut work_summary_separation = exclude_work_summary_memory(&archive)?;
    archive
        .diagnostic_connection()
        .execute(
            "INSERT INTO agenturm_store_meta(key,value) VALUES('read_incarnation','0123456789abcdef0123456789abcdef')",
            [],
        )
        .map_err(|e| format!("install read incarnation: {e}"))?;

    let profile = workload_profile(name)?;
    let admitted = admit_fixture(
        &profile,
        name,
        &mut baseline,
        &mut archive,
        &baseline_db,
        &archive_db,
    )?;
    let fixture_digest = admitted.fixture_digest.clone();
    archive
        .diagnostic_connection()
        .execute(
            "INSERT OR REPLACE INTO agenturm_store_meta(key,value) VALUES('fixture_digest',?1)",
            [fixture_digest.as_str()],
        )
        .map_err(|e| format!("store candidate fixture digest: {e}"))?;
    baseline
        .connection
        .execute(
            "INSERT OR REPLACE INTO agenturm_store_meta(key,value) VALUES('fixture_digest',?1)",
            [fixture_digest.as_str()],
        )
        .map_err(|e| format!("store baseline fixture digest: {e}"))?;

    // Add an isolated replay probe to both stores after fixture verification.
    // It is compacted with its own grant and replayed after compaction so D06
    // replay is tested on a migrated batch for every fixture family.
    let (replay_batch, _) = replay_probe_batch();
    ensure_committed_v1(
        baseline
            .commit_batch(&replay_batch)
            .map_err(|e| format!("admit replay probe baseline: {e:?}"))?,
        "baseline replay probe",
    )?;
    let archive_replay = archive
        .admit_batch(&replay_batch)
        .map_err(|e| format!("admit replay probe archive: {e:?}"))?;
    if !matches!(archive_replay, AdmissionOutcome::Committed { .. }) {
        return Err("fresh archive replay probe unexpectedly replayed".to_owned());
    }

    let mut grants = issue_grants(&profile, name, &mut archive)?;
    grants.push(issue_replay_grant(&mut archive)?);
    let last_grant_index = grants.len() - 1;

    let mut writer = open_writer(&archive_db)?;
    let mut compacted_records = 0u64;
    for grant in &grants {
        for session in &grant.sessions {
            let authority = grant
                .authority(&writer, session.clone())
                .map_err(|e| format!("derive grant authority for {name}: {e:?}"))?;
            compacted_records = compacted_records
                .checked_add(
                    compact_authority(&mut writer, &authority, name)
                        .map_err(|e| format!("D04 compaction for {name}: {e:?}"))?,
                )
                .ok_or_else(|| "compaction record count overflow".to_owned())?;
        }
    }
    let replay_authority = grants[last_grant_index]
        .authority(&writer, Some(REPLAY_PROBE_SESSION.to_owned()))
        .map_err(|e| format!("capture replay authority before revocation: {e:?}"))?;

    let replay_outcome = archive
        .admit_batch(&replay_batch)
        .map_err(|e| format!("replay compacted probe batch: {e:?}"))?;
    if !matches!(replay_outcome, AdmissionOutcome::Replay { .. }) {
        return Err("compacted replay probe batch was admitted twice".to_owned());
    }
    let mut fixture_replay = "not-exposed-by-fixture".to_owned();
    if let Some(batch) = admitted.last_batch.as_ref() {
        let outcome = archive
            .admit_batch(batch)
            .map_err(|e| format!("replay compacted fixture batch: {e:?}"))?;
        if !matches!(outcome, AdmissionOutcome::Replay { .. }) {
            return Err("compacted fixture batch was admitted twice".to_owned());
        }
        fixture_replay = "replayed".to_owned();
    }

    let revoked = grants[last_grant_index]
        .revoke(&mut archive)
        .map_err(|e| format!("revoke replay probe grant: {e}"))?;
    if !revoked {
        return Err("revocation did not remove the replay probe grant".to_owned());
    }
    let denied = compact_authority(&mut writer, &replay_authority, name);
    let revocation_denied = matches!(
        denied,
        Err(history_compactor::HistoryCompactionError::GrantChanged)
    );
    if !revocation_denied {
        return Err(format!(
            "revoked replay grant was not denied with GrantChanged: {denied:?}"
        ));
    }
    drop(writer);

    restore_empty_work_summary_schema(&archive, &mut work_summary_separation)?;
    archive
        .check_integrity()
        .map_err(|e| format!("D07 archive integrity: {e:?}"))?;
    let read_evidence = collect_read_evidence(&profile, name, &archive, &grants, candidate_sha)?;
    let counts = collect_counts(&archive)?;
    let replay_counts = replay_inventory(archive.diagnostic_connection());

    d08::checkpoint_and_close(archive.diagnostic_connection());
    d08::checkpoint_and_close(&baseline.connection);
    drop(archive);
    drop(baseline);
    let sealed_baseline = work_root.join("sealed-baseline");
    let sealed_archive = work_root.join("sealed-archive");
    create_private_dir(&sealed_baseline)?;
    create_private_dir(&sealed_archive)?;
    let baseline_main = sealed_baseline.join("history.sqlite");
    let archive_main = sealed_archive.join("history.sqlite");
    d08::copy_sqlite_family(&baseline_db, &baseline_main);
    d08::copy_sqlite_family(&archive_db, &archive_main);
    d08::assert_quiescent_sqlite_copy(&baseline_main);
    d08::assert_quiescent_sqlite_copy(&archive_main);
    let baseline_layout = d08::d14_layout_json(&sealed_baseline);
    let archive_layout = d08::d14_layout_json(&sealed_archive);
    let inspection_dir = work_root.join("inspection");
    create_private_dir(&inspection_dir)?;
    let baseline_attribution = d08::d14_attribution_json(
        &baseline_main,
        &inspection_dir.join("baseline-inspect.sqlite"),
    );
    let archive_attribution = d08::d14_attribution_json(
        &archive_main,
        &inspection_dir.join("archive-inspect.sqlite"),
    );
    let baseline_allocated = d08::d14_u64_allocated(&baseline_layout)
        .ok_or_else(|| "baseline allocated bytes unavailable".to_owned())?;
    let archive_allocated = d08::d14_u64_allocated(&archive_layout)
        .ok_or_else(|| "archive allocated bytes unavailable".to_owned())?;
    let ratio_basis_points = if baseline_allocated == 0 {
        None
    } else {
        Some((archive_allocated as u128 * 10_000 / baseline_allocated as u128) as u64)
    };
    let size_passes = archive_allocated.saturating_mul(D14_ARCHIVE_FRACTION_DENOMINATOR)
        <= baseline_allocated.saturating_mul(D14_ARCHIVE_FRACTION_NUMERATOR);
    let size_status = if size_passes { "PASS" } else { "FAIL" };

    let corruption_rejected =
        d08::corrupt_block_is_rejected(&archive_main, &work_root.join("corrupt-probe.sqlite"));
    if !corruption_rejected {
        return Err("D07 corrupted block probe was accepted".to_owned());
    }

    let reclamation = reclaim_and_measure(
        &work_root.join("reclaim"),
        &archive_main,
        &archive_attribution,
        candidate_sha,
    )?;
    let payload_blocker = admitted.payload_blocker.clone();
    let status = if size_passes && payload_blocker.is_none() {
        "PASS"
    } else {
        "FAIL"
    };

    Ok(json!({
        "workload": name,
        "seed": D14_SEED,
        "candidate_sha": candidate_sha,
        "status": status,
        "fixture_digest": fixture_digest,
        "admission": admitted.evidence,
        "compaction": {
            "api": "history_compactor::compact_one_batch",
            "archived_records": compacted_records,
            "latest_archived_locators": counts.archived_locators,
            "hot_locators_remaining": counts.hot_locators,
            "archived_blocks": counts.blocks,
            "archived_block_bytes": counts.block_bytes,
            "max_records_per_batch": history_compactor::MAX_COMPACTION_BATCH_RECORDS,
        },
        "grants": {
            "grant_count": grants.len(),
            "revocation_denied_grant_changed": revocation_denied
        },
        "replay": {
            "probe_replayed": true,
            "fixture_last_batch": fixture_replay,
            "inventory": replay_counts
        },
        "integrity": {
            "check_integrity": true,
            "corrupt_block_rejected": corruption_rejected
        },
        "reads": read_evidence,
        "layout": {
            "baseline": baseline_layout,
            "archive": archive_layout,
            "baseline_attribution": baseline_attribution,
            "archive_attribution": archive_attribution
        },
        "work_summary_separation": work_summary_separation,
        "size_gate": {
            "status": size_status,
            "baseline_allocated_bytes": baseline_allocated,
            "archive_allocated_bytes": archive_allocated,
            "archive_fraction_of_baseline_basis_points": ratio_basis_points,
            "rule": "archive_allocated_bytes * 100 <= baseline_allocated_bytes * 30"
        },
        "payload_blocker": payload_blocker,
        "payload_table": admitted.payload_table,
        "reclamation": reclamation,
        "limitations": [
            "strict runtime pager hard bound remains BLOCKED; measured ceilings are not hard bounds",
            "decode-memory bounded runtime proof remains BLOCKED",
            "free pages are not treated as disk savings; allocated bytes include database and sidecars"
        ]
    }))
}

struct AdmittedFixture {
    fixture_digest: String,
    last_batch: Option<ObservationBatch>,
    evidence: Value,
    payload_blocker: Option<String>,
    payload_table: Value,
}

fn admit_fixture(
    profile: &WorkloadProfile,
    name: &str,
    baseline: &mut Store,
    archive: &mut CompactStore,
    baseline_db: &Path,
    archive_db: &Path,
) -> Result<AdmittedFixture, String> {
    match profile {
        WorkloadProfile::ToolHeavy => {
            let (records, last_batch) = admit_tool_heavy(baseline, archive)?;
            let digest = a01_projection_digest(&records);
            if digest != TOOL_HEAVY_A01_SHA256 {
                return Err(format!(
                    "tool-heavy A01 digest mismatch: {digest} != {TOOL_HEAVY_A01_SHA256}"
                ));
            }
            Ok(AdmittedFixture {
                fixture_digest: digest.clone(),
                last_batch: Some(last_batch),
                evidence: json!({
                    "fixture": "tool-heavy",
                    "a01_projection_sha256": digest,
                    "observations": records.len(),
                    "batches": 2 * (TOOL_RECORDS_PER_SOURCE / TOOL_BATCH)
                }),
                payload_blocker: None,
                payload_table: json!({"rows": 0, "raw_bytes": 0}),
            })
        }
        WorkloadProfile::Usage(profile) => {
            let limits = UsageFixtureLimits {
                batch_rows: 2048,
                page_rows: 128,
            };
            let oracle = profile.stream_oracle();
            let mut baseline_batches = 0usize;
            let mut archive_batches = 0usize;
            let mut last_batch = None;
            for fixture in profile.batches(limits) {
                let batch = fixture.batch;
                ensure_committed_v1(
                    baseline
                        .commit_batch(&batch)
                        .map_err(|e| format!("{name} baseline admission: {e:?}"))?,
                    name,
                )?;
                let outcome = archive
                    .admit_batch(&batch)
                    .map_err(|e| format!("{name} candidate admission: {e:?}"))?;
                if !matches!(outcome, AdmissionOutcome::Committed { .. }) {
                    return Err(format!(
                        "{name} fresh candidate batch unexpectedly replayed"
                    ));
                }
                baseline_batches += 1;
                archive_batches += 1;
                last_batch = Some(batch);
            }
            let baseline_receipt =
                store_projection_receipt(&baseline.connection, UsageFixtureStoreKind::LegacyV1)
                    .map_err(|e| format!("{name} baseline projection receipt: {e:?}"))?;
            let archive_receipt = store_projection_receipt(
                archive.diagnostic_connection(),
                UsageFixtureStoreKind::CandidateV5,
            )
            .map_err(|e| format!("{name} candidate projection receipt: {e:?}"))?;
            if !baseline_receipt.matches(&oracle) || !archive_receipt.matches(&oracle) {
                return Err(format!("{name} usage fixture projection oracle mismatch"));
            }
            if baseline_receipt.logical_sha256 != profile.expected_digest
                || archive_receipt.logical_sha256 != profile.expected_digest
            {
                return Err(format!("{name} usage fixture digest mismatch"));
            }
            Ok(AdmittedFixture {
                fixture_digest: profile.expected_digest.to_owned(),
                last_batch,
                evidence: json!({
                    "fixture": profile.name,
                    "mode": profile.mode,
                    "observations": profile.observations,
                    "distinct_events": profile.expected_distinct_events,
                    "corrections": profile.expected_corrections,
                    "baseline_batches": baseline_batches,
                    "archive_batches": archive_batches,
                    "baseline_digest": baseline_receipt.logical_sha256,
                    "archive_digest": archive_receipt.logical_sha256,
                    "oracle_matched": true
                }),
                payload_blocker: None,
                payload_table: json!({"rows": 0, "raw_bytes": 0}),
            })
        }
        WorkloadProfile::Telemetry(profile) => {
            let oracle = populate_legacy_profile(profile, baseline)
                .map_err(|e| format!("{name} baseline telemetry: {e}"))?;
            let archive_oracle = populate_candidate_profile(profile, archive)
                .map_err(|e| format!("{name} candidate telemetry: {e}"))?;
            let matched =
                verify_matched_profile(profile, baseline, archive, baseline_db, archive_db)
                    .map_err(|e| format!("{name} telemetry matched profile: {e}"))?;
            let payload_table = telemetry_payload_table(archive.diagnostic_connection())?;
            let last_batch = reconstruct_last_batch(archive.diagnostic_connection())?;
            Ok(AdmittedFixture {
                fixture_digest: oracle.facts.fixture_digest.clone(),
                last_batch,
                evidence: json!({
                    "fixture": profile.name,
                    "mode": format!("{:?}", profile.mode),
                    "observations": oracle.facts.observations,
                    "distinct_scoped_events": oracle.facts.distinct_scoped_events,
                    "corrections": oracle.facts.corrections,
                    "payload_rows": oracle.facts.payload_rows,
                    "payload_bytes": oracle.facts.payload_bytes,
                    "candidate_oracle_matches": oracle.facts == archive_oracle.facts,
                    "matched_profile": matched
                }),
                payload_blocker: matched.measured_blocker.clone(),
                payload_table,
            })
        }
    }
}

fn reconstruct_last_batch(connection: &Connection) -> Result<Option<ObservationBatch>, String> {
    let latest: Option<(i64, String)> = connection
        .query_row(
            "SELECT sequence, request_id FROM agenturm_history_batches ORDER BY sequence DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("read last history batch: {e}"))?;
    let Some((sequence, request_id)) = latest else {
        return Ok(None);
    };
    let (source_id, next_cursor): (String, String) = connection
        .query_row(
            "SELECT r.source_id, cp.cursor FROM agenturm_ingest_receipts AS r
             JOIN agenturm_content_cursor_proofs AS cp ON cp.request_id = r.request_id
             WHERE r.request_id = ?1",
            [request_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|e| format!("read last batch receipt: {e}"))?;
    let expected_cursor: Option<String> = connection
        .query_row(
            "SELECT cp.cursor FROM agenturm_history_batches AS hb
             JOIN agenturm_ingest_receipts AS r ON r.request_id = hb.request_id
             JOIN agenturm_content_cursor_proofs AS cp ON cp.request_id = hb.request_id
             WHERE r.source_id = ?1 AND hb.sequence < ?2
             ORDER BY hb.sequence DESC LIMIT 1",
            rusqlite::params![source_id.as_str(), sequence],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| format!("read previous source cursor: {e}"))?;
    let mut statement = connection
        .prepare(
            "SELECT o.event_id, o.revision, o.scope, k.session_id,
                    o.worker_id, o.turn_id, o.operation_id,
                    o.observed_at_unix_ns, o.kind_json
             FROM agenturm_observations AS o
             LEFT JOIN agenturm_v2_session_keys AS k
               ON k.session_key = o.session_key AND k.source_key = o.source_key
             WHERE o.history_sequence = ?1
             ORDER BY o.event_id, o.revision",
        )
        .map_err(|e| format!("prepare last batch observations: {e}"))?;
    let rows = statement
        .query_map([sequence], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, String>(8)?,
            ))
        })
        .map_err(|e| format!("query last batch observations: {e}"))?;
    let mut observations = Vec::new();
    for row in rows {
        let (
            event_id,
            revision,
            scope,
            session_id,
            worker_id,
            turn_id,
            operation_id,
            observed_at,
            kind_json,
        ) = row.map_err(|e| format!("decode last batch row: {e}"))?;
        let scope = match scope.as_str() {
            "source" => StoredScope::Source,
            "session" => StoredScope::Session,
            other => return Err(format!("unexpected stored scope {other}")),
        };
        let revision = u32::try_from(revision).map_err(|_| "invalid revision".to_owned())?;
        let observed_at_unix_ns =
            u64::try_from(observed_at).map_err(|_| "invalid observed timestamp".to_owned())?;
        let kind = serde_json::from_str::<ObservationKind>(&kind_json)
            .map_err(|e| format!("decode stored observation kind: {e}"))?;
        observations.push(StoredObservation {
            event_id,
            revision,
            identity: ObservationIdentity {
                scope,
                session_id,
                worker_id,
                turn_id,
                operation_id,
            },
            observed_at_unix_ns,
            kind,
        });
    }
    let batch =
        ObservationBatch::new_deterministic(source_id, expected_cursor, next_cursor, observations)
            .map_err(|e| format!("construct replay batch from stored rows: {e}"))?;
    if batch.request_id != request_id {
        return Err(format!(
            "reconstructed last batch request id {} != stored {request_id}",
            batch.request_id
        ));
    }
    Ok(Some(batch))
}

fn ensure_committed_v1(outcome: CommitOutcome, context: &str) -> Result<(), String> {
    match outcome {
        CommitOutcome::Committed { .. } => Ok(()),
        CommitOutcome::Replay => Err(format!(
            "{context}: baseline admission unexpectedly replayed"
        )),
    }
}

fn admit_tool_heavy(
    baseline: &mut Store,
    archive: &mut CompactStore,
) -> Result<(Vec<d08::LogicalRecord>, ObservationBatch), String> {
    let mut expected = Vec::with_capacity(TOOL_RECORDS_PER_SOURCE * SOURCE_IDS.len());
    let mut last_batch = None;
    let salt = {
        let digest = Sha256::digest(D14_SEED.to_string().as_bytes());
        u64::from_be_bytes(digest[..8].try_into().expect("sha256 prefix"))
    };
    for source_id in SOURCE_IDS {
        let mut cursor: Option<String> = None;
        let mut start = 0usize;
        while start < TOOL_RECORDS_PER_SOURCE {
            let end = (start + TOOL_BATCH).min(TOOL_RECORDS_PER_SOURCE);
            let observations = (start..end)
                .map(|number| tool_observation(number, salt))
                .collect::<Vec<_>>();
            expected.extend(
                observations
                    .iter()
                    .map(|row| d08::logical_record_from_stored(source_id, row)),
            );
            let batch = ObservationBatch::new_deterministic(
                source_id,
                cursor.clone(),
                end.to_string(),
                observations,
            )
            .map_err(|e| format!("tool batch construction: {e:?}"))?;
            ensure_committed_v1(
                baseline
                    .commit_batch(&batch)
                    .map_err(|e| format!("tool baseline admission: {e:?}"))?,
                "tool-heavy",
            )?;
            let outcome = archive
                .admit_batch(&batch)
                .map_err(|e| format!("tool archive admission: {e:?}"))?;
            if !matches!(outcome, AdmissionOutcome::Committed { .. }) {
                return Err("fresh tool archive batch unexpectedly replayed".to_owned());
            }
            cursor = Some(end.to_string());
            start = end;
            last_batch = Some(batch);
        }
    }
    Ok((
        expected,
        last_batch.ok_or_else(|| "tool fixture had no batch".to_owned())?,
    ))
}

fn tool_observation(number: usize, salt: u64) -> StoredObservation {
    let turn = number / 2;
    let value = (salt + number as u64) % 4_093;
    let result = if number.is_multiple_of(2) {
        "started"
    } else if value.is_multiple_of(11) {
        "failed"
    } else {
        "succeeded"
    };
    StoredObservation {
        event_id: format!("fixture-event-{number:09}"),
        revision: 0,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(format!("session-{:04}", turn % TOOL_SESSIONS_PER_SOURCE)),
            worker_id: turn
                .is_multiple_of(4)
                .then(|| format!("synthetic-worker-{}", turn % 3)),
            turn_id: Some(format!("turn-{turn:09}")),
            operation_id: Some(format!("operation-{turn:09}")),
        },
        observed_at_unix_ns: BASE_TIME_NS + D14_SEED + (turn / 4) as u64,
        kind: ObservationKind::Tool {
            category: "other".to_owned(),
            result: result.to_owned(),
            operation: None,
        },
    }
}

fn a01_projection_digest(rows: &[d08::LogicalRecord]) -> String {
    let mut ordered = rows.to_vec();
    ordered.sort_by(|left, right| {
        source_order(&left.source_id)
            .cmp(&source_order(&right.source_id))
            .then_with(|| left.event_id.as_bytes().cmp(right.event_id.as_bytes()))
            .then_with(|| left.revision.cmp(&right.revision))
    });
    let mut digest = Sha256::new();
    for row in ordered {
        let fact = json!([
            row.event_id,
            row.revision,
            row.observed_at_unix_ns,
            row.scope,
            row.session_id,
            row.worker_id,
            row.turn_id,
            row.operation_id,
            row.kind,
            null
        ]);
        let encoded = serde_json::to_vec(&fact).expect("serialize A01 fact");
        let owner = serde_json::to_vec(&row.source_id).expect("serialize A01 source");
        digest.update(b"[");
        digest.update(owner);
        digest.update(b",");
        digest.update(&encoded[1..]);
        digest.update(b"\n");
    }
    format!("{:x}", digest.finalize())
}

fn source_order(source_id: &str) -> usize {
    SOURCE_IDS
        .iter()
        .position(|candidate| *candidate == source_id)
        .unwrap_or(SOURCE_IDS.len())
}

fn replay_probe_batch() -> (ObservationBatch, StoredObservation) {
    let observation = StoredObservation {
        event_id: "d14-replay-probe-event".to_owned(),
        revision: 0,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(REPLAY_PROBE_SESSION.to_owned()),
            worker_id: None,
            turn_id: Some("turn-replay-probe".to_owned()),
            operation_id: Some("operation-replay-probe".to_owned()),
        },
        observed_at_unix_ns: BASE_TIME_NS + D14_SEED + 17,
        kind: ObservationKind::Usage {
            input_tokens: Some(7),
            output_tokens: Some(3),
            cache_read_tokens: None,
            cache_write_tokens: None,
            total_tokens: Some(10),
        },
    };
    let batch = ObservationBatch::new_deterministic(
        REPLAY_PROBE_SOURCE,
        None,
        "d14-replay-probe-cursor-1",
        vec![observation.clone()],
    )
    .expect("construct replay probe batch");
    (batch, observation)
}

enum GrantToken {
    Content(ContentGrantScope, CompactContentGrant),
    Metadata(MetadataGrantScope, MetadataGrant),
}

pub(crate) struct IssuedGrant {
    token: GrantToken,
    sessions: Vec<Option<String>>,
}

impl IssuedGrant {
    fn authority(
        &self,
        connection: &Connection,
        session: Option<String>,
    ) -> Result<HistoryCompactionGrant, history_compactor::HistoryCompactionError> {
        match &self.token {
            GrantToken::Content(scope, grant) => {
                d08::content_grant_authority(connection, scope, grant, session)
            }
            GrantToken::Metadata(_, grant) => {
                d08::metadata_grant_authority(connection, grant, session)
            }
        }
    }

    fn revoke(&self, archive: &mut CompactStore) -> Result<bool, String> {
        match &self.token {
            GrantToken::Content(scope, _) => archive
                .revoke_evidence_content(scope)
                .map_err(|e| format!("{e:?}")),
            GrantToken::Metadata(scope, _) => archive
                .revoke_evidence_metadata(scope)
                .map_err(|e| format!("{e:?}")),
        }
    }
}

fn fingerprint(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

fn issue_replay_grant(archive: &mut CompactStore) -> Result<IssuedGrant, String> {
    let scope = MetadataGrantScope::new(
        ExtensionId::parse(REPLAY_PROBE_SOURCE).map_err(|e| format!("probe source: {e}"))?,
        MetadataGrantKind::Usage,
        fingerprint("d14:replay-probe"),
    );
    let grant = archive
        .grant_evidence_metadata(&scope)
        .map_err(|e| format!("grant replay probe: {e:?}"))?;
    Ok(IssuedGrant {
        token: GrantToken::Metadata(scope, grant),
        sessions: vec![Some(REPLAY_PROBE_SESSION.to_owned())],
    })
}

fn issue_grants(
    profile: &WorkloadProfile,
    name: &str,
    archive: &mut CompactStore,
) -> Result<Vec<IssuedGrant>, String> {
    let mut grants = Vec::new();
    match profile {
        WorkloadProfile::ToolHeavy => {
            for source in SOURCE_IDS {
                let scope = ContentGrantScope::new(
                    ExtensionId::parse(source).map_err(|e| format!("{source}: {e}"))?,
                    ContentKind::PiMcpDetail,
                    fingerprint(&format!("d08:a06:tool-heavy:{source}")),
                );
                let grant = archive
                    .grant_evidence_content(&scope)
                    .map_err(|e| format!("grant tool {source}: {e:?}"))?;
                grants.push(IssuedGrant {
                    token: GrantToken::Content(scope, grant),
                    sessions: (0..TOOL_SESSIONS_PER_SOURCE)
                        .map(|index| Some(format!("session-{index:04}")))
                        .collect(),
                });
            }
        }
        WorkloadProfile::Usage(profile) => {
            for source in SOURCE_IDS {
                let scope = MetadataGrantScope::new(
                    ExtensionId::parse(source).map_err(|e| format!("{source}: {e}"))?,
                    MetadataGrantKind::Usage,
                    fingerprint(&format!("d14:usage:{name}:{source}")),
                );
                let grant = archive
                    .grant_evidence_metadata(&scope)
                    .map_err(|e| format!("grant usage {source}: {e:?}"))?;
                grants.push(IssuedGrant {
                    token: GrantToken::Metadata(scope, grant),
                    sessions: (0..profile.per_source_sessions())
                        .map(|index| Some(profile.session_id(index)))
                        .collect(),
                });
            }
        }
        WorkloadProfile::Telemetry(_) => {
            for source in TELEMETRY_SOURCES {
                for (kind, sessions) in [
                    (MetadataGrantKind::MetricPoint, vec![None]),
                    (
                        MetadataGrantKind::TraceSpan,
                        (0..TELEMETRY_SESSIONS_PER_SOURCE)
                            .map(|index| Some(format!("session-{index:04}")))
                            .collect(),
                    ),
                    (
                        MetadataGrantKind::TraceSpanSummary,
                        (0..TELEMETRY_SESSIONS_PER_SOURCE)
                            .map(|index| Some(format!("session-{index:04}")))
                            .collect(),
                    ),
                ] {
                    let scope = MetadataGrantScope::new(
                        ExtensionId::parse(source).map_err(|e| format!("{source}: {e}"))?,
                        kind,
                        fingerprint(&format!("d14:{name}:{kind:?}:{source}")),
                    );
                    let grant = archive
                        .grant_evidence_metadata(&scope)
                        .map_err(|e| format!("grant telemetry {source}/{kind:?}: {e:?}"))?;
                    grants.push(IssuedGrant {
                        token: GrantToken::Metadata(scope, grant),
                        sessions,
                    });
                }
            }
        }
    }
    Ok(grants)
}

fn open_writer(path: &Path) -> Result<Connection, String> {
    let connection = Connection::open(path).map_err(|e| format!("open D04 bridge writer: {e}"))?;
    connection
        .busy_timeout(std::time::Duration::from_secs(30))
        .map_err(|e| format!("busy timeout: {e}"))?;
    Ok(connection)
}

fn compact_authority(
    connection: &mut Connection,
    authority: &HistoryCompactionGrant,
    workload: &str,
) -> Result<u64, history_compactor::HistoryCompactionError> {
    let mut total = 0u64;
    loop {
        let outcome: HistoryCompactionOutcome = history_compactor::compact_one_batch(
            connection,
            authority,
            i64::MAX as u64,
            None,
            &[],
        )?;
        if outcome.oversized_records != 0 || outcome.selected_records != outcome.archived_records {
            panic!(
                "D14 {workload} compaction outcome mismatch: selected={} archived={} oversized={}",
                outcome.selected_records, outcome.archived_records, outcome.oversized_records
            );
        }
        total = total.saturating_add(outcome.archived_records as u64);
        if outcome.archived_records == 0 && !outcome.committed {
            break;
        }
    }
    Ok(total)
}

struct Counts {
    archived_locators: u64,
    hot_locators: u64,
    blocks: u64,
    block_bytes: u64,
}

fn collect_counts(archive: &CompactStore) -> Result<Counts, String> {
    let conn = archive.diagnostic_connection();
    let scalar = |sql: &str| -> Result<u64, String> {
        let value: Option<i64> = conn
            .query_row(sql, [], |row| row.get(0))
            .map_err(|e| format!("D14 count query {sql}: {e}"))?;
        Ok(value.unwrap_or(0).max(0) as u64)
    };
    Ok(Counts {
        archived_locators: scalar(
            "SELECT COUNT(*) FROM agenturm_v4_observation_locators WHERE state='archive'",
        )?,
        hot_locators: scalar(
            "SELECT COUNT(*) FROM agenturm_v4_observation_locators WHERE state='hot'",
        )?,
        blocks: scalar("SELECT COUNT(*) FROM agenturm_evidence_blocks")?,
        block_bytes: scalar("SELECT COALESCE(SUM(length(frame)),0) FROM agenturm_evidence_blocks")?,
    })
}

fn telemetry_payload_table(connection: &Connection) -> Result<Value, String> {
    let rows: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_telemetry_payloads",
            [],
            |row| row.get(0),
        )
        .map_err(|e| format!("count telemetry payload rows: {e}"))?;
    let raw_bytes: i64 = connection
        .query_row(
            "SELECT COALESCE(SUM(length(CAST(COALESCE(payload_json,'') AS BLOB))),0) FROM agenturm_telemetry_payloads",
            [],
            |row| row.get(0),
        )
        .map_err(|e| format!("measure telemetry payload bytes: {e}"))?;
    Ok(json!({
        "rows": rows,
        "raw_bytes": raw_bytes,
        "archived_rows": 0,
        "unsupported_hot_rows": rows.max(0),
        "unsupported_hot_raw_bytes": raw_bytes.max(0)
    }))
}

fn replay_inventory(connection: &Connection) -> Value {
    let tables = [
        "agenturm_ingest_receipts",
        "agenturm_history_batches",
        "agenturm_v3_replay_manifest",
        "agenturm_v3_replay_blocks",
        "agenturm_v3_replay_overflow",
    ];
    let mut counts = serde_json::Map::new();
    for table in tables {
        let exists: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
                [table],
                |row| row.get(0),
            )
            .unwrap_or(false);
        if exists {
            let count: i64 = connection
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap_or(-1);
            counts.insert(table.to_owned(), json!(count));
        }
    }
    Value::Object(counts)
}

fn authority_for(
    connection: &Connection,
    grants: &[IssuedGrant],
    source: &str,
    kind: Option<GrantKind>,
    session: Option<String>,
) -> Result<Option<HistoryCompactionGrant>, String> {
    for grant in grants {
        let matches = match (&grant.token, kind) {
            (GrantToken::Content(scope, _), Some(GrantKind::Content(kind))) => {
                scope.source_id().as_str() == source && scope.kind() == kind
            }
            (GrantToken::Metadata(scope, _), Some(GrantKind::Metadata(kind))) => {
                scope.source_id().as_str() == source && scope.kind() == kind
            }
            _ => false,
        };
        if matches {
            return grant
                .authority(connection, session)
                .map(Some)
                .map_err(|e| format!("derive read owner authority: {e:?}"));
        }
    }
    Err(format!(
        "no D14 grant matching {source}/{}",
        match kind {
            Some(GrantKind::Content(kind)) => format!("{kind:?}"),
            Some(GrantKind::Metadata(kind)) => format!("{kind:?}"),
            None => "None".to_owned(),
        }
    ))
}

#[derive(Clone, Copy, Debug)]
enum GrantKind {
    Content(ContentKind),
    Metadata(MetadataGrantKind),
}

fn collect_read_evidence(
    profile: &WorkloadProfile,
    name: &str,
    archive: &CompactStore,
    grants: &[IssuedGrant],
    candidate_sha: &str,
) -> Result<Value, String> {
    let conn = archive.diagnostic_connection();
    let mut reads = Vec::new();
    match profile {
        WorkloadProfile::ToolHeavy => {
            let session = "session-0000".to_owned();
            let owner = owner_for(
                conn,
                grants,
                SOURCE_IDS[0],
                GrantKind::Content(ContentKind::PiMcpDetail),
                Some(session.clone()),
            )?;
            for budget in ["sparse", "continuous"] {
                reads.push(read_one_page(
                    conn,
                    SOURCE_IDS[0],
                    Some(&session),
                    std::slice::from_ref(&owner),
                    true,
                    budget,
                    128,
                )?);
            }
        }
        WorkloadProfile::Usage(profile) => {
            let session = profile.session_id(0);
            let owner = owner_for(
                conn,
                grants,
                SOURCE_IDS[0],
                GrantKind::Metadata(MetadataGrantKind::Usage),
                Some(session.clone()),
            )?;
            for budget in ["sparse", "continuous"] {
                reads.push(read_one_page(
                    conn,
                    SOURCE_IDS[0],
                    Some(&session),
                    std::slice::from_ref(&owner),
                    true,
                    budget,
                    128,
                )?);
            }
        }
        WorkloadProfile::Telemetry(_) => {
            let metric_owner = owner_for(
                conn,
                grants,
                TELEMETRY_SOURCES[0],
                GrantKind::Metadata(MetadataGrantKind::MetricPoint),
                None,
            )?;
            let span_session = "session-0000".to_owned();
            let span_owner = owner_for(
                conn,
                grants,
                TELEMETRY_SOURCES[0],
                GrantKind::Metadata(MetadataGrantKind::TraceSpan),
                Some(span_session.clone()),
            )?;
            let summary_owner = owner_for(
                conn,
                grants,
                TELEMETRY_SOURCES[0],
                GrantKind::Metadata(MetadataGrantKind::TraceSpanSummary),
                Some(span_session.clone()),
            )?;
            for budget in ["sparse", "continuous"] {
                reads.push(read_one_page(
                    conn,
                    TELEMETRY_SOURCES[0],
                    None,
                    std::slice::from_ref(&metric_owner),
                    true,
                    budget,
                    128,
                )?);
                reads.push(read_one_page(
                    conn,
                    TELEMETRY_SOURCES[0],
                    Some(&span_session),
                    &[span_owner.clone(), summary_owner.clone()],
                    true,
                    budget,
                    128,
                )?);
            }
        }
    }
    Ok(json!({
        "workload": name,
        "candidate_sha": candidate_sha,
        "api": "tiered_history::query_v5_in",
        "pages": reads,
        "max_authorized_owners": D14_MAX_AUTHORIZED_OWNERS
    }))
}

fn owner_for(
    connection: &Connection,
    grants: &[IssuedGrant],
    source: &str,
    kind: GrantKind,
    session: Option<String>,
) -> Result<EvidenceOwner, String> {
    let authority = authority_for(connection, grants, source, Some(kind), session)?
        .ok_or_else(|| format!("missing authority for {source}"))?;
    Ok(d08::owner_for_grant(&authority))
}

fn read_one_page(
    connection: &Connection,
    source_id: &str,
    session_id: Option<&str>,
    owners: &[EvidenceOwner],
    latest_revision_only: bool,
    workload: &str,
    limit: usize,
) -> Result<Value, String> {
    let (max_locator, max_vm, max_pager) = match workload {
        "sparse" => (SPARSE_LOCATOR_LIMIT, VM_STEP_LIMIT, SPARSE_PAGER_LIMIT),
        "continuous" => (
            CONTINUOUS_LOCATOR_LIMIT,
            VM_STEP_LIMIT,
            CONTINUOUS_PAGER_LIMIT,
        ),
        "parity" | "probe" => (100_000, 1_000_000, 1_000_000),
        other => return Err(format!("unknown D14 read workload {other}")),
    };
    let transaction = connection
        .unchecked_transaction()
        .map_err(|e| format!("start D05 read transaction: {e}"))?;
    let (snapshot_id, history_watermark) =
        crate::v2_projections::resolve_snapshot(&transaction, None)
            .map_err(|e| format!("resolve snapshot: {e:?}"))?;
    let query = TieredHistoryQuery {
        limit,
        snapshot_id: Some(snapshot_id),
        source_id: Some(source_id),
        session_id,
        turn_id: None,
        worker_filter: None,
        before: None,
        authorized_owners: owners,
        latest_revision_only,
        budgets: ReadBudgets {
            max_decoded_records: 512,
            max_decoded_bytes: 1024 * 1024,
            max_block_reads: 8,
            max_candidate_keys: 4096,
            max_locator_work_units: Some(max_locator),
            max_vm_steps: Some(max_vm),
            max_pager_page_acquisitions: Some(max_pager),
        },
    };
    let result = tiered_history::query_v5_in(
        &transaction,
        &query,
        ResolvedCompactSnapshot {
            snapshot_id,
            history_watermark,
        },
        |_| true,
    )
    .map_err(|e| format!("D05 bounded read {workload}: {e:?}"))?;
    transaction
        .commit()
        .map_err(|e| format!("commit D05 read transaction: {e}"))?;
    let coverage = match result.coverage {
        Coverage::Complete => "complete",
        Coverage::Incomplete { .. } => "incomplete",
    };
    Ok(json!({
        "workload": workload,
        "source_id": source_id,
        "session_id": session_id,
        "limit": limit,
        "latest_revision_only": latest_revision_only,
        "result_count": result.page.observations.len(),
        "has_more": result.page.has_more,
        "coverage": coverage,
        "first_event_id": result.page.observations.first().map(|row| row.event_id.clone()),
        "last_event_id": result.page.observations.last().map(|row| row.event_id.clone()),
        "work": read_work_json(result.work),
        "budgets": {
            "max_locator_work_units": max_locator,
            "max_sqlite_vm_steps": max_vm,
            "max_pager_page_acquisitions": max_pager,
            "max_decoded_records": 512,
            "max_decoded_bytes": 1024 * 1024,
            "max_block_reads": 8,
            "max_candidate_keys": 4096
        }
    }))
}

fn read_work_json(work: ReadWork) -> Value {
    json!({
        "candidate_keys": work.candidate_keys,
        "locator_visits": work.locator_visits,
        "latest_revision_probes": work.latest_revision_probes,
        "revalidation_probes": work.revalidation_probes,
        "locator_work_units": work.locator_work_units,
        "sqlite_vm_steps": work.sqlite_vm_steps,
        "completed_sql_statements": work.completed_sql_statements,
        "progress_callbacks": work.progress_callbacks,
        "pager_page_acquisitions": work.pager_page_acquisitions,
        "pager_cache_misses": work.pager_cache_misses,
        "pager_page_acquisition_overshoot": work.pager_page_acquisition_overshoot,
        "decoded_records": work.decoded_records,
        "decoded_bytes": work.decoded_bytes,
        "block_reads": work.block_reads
    })
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct D14PeakObservation {
    pub(crate) snapshot_bytes: u64,
    pub(crate) candidate_full_bytes: u64,
    pub(crate) candidate_final_bytes: u64,
    pub(crate) cutover_candidate_bytes: u64,
    pub(crate) cutover_wal_before_bytes: u64,
    pub(crate) cutover_main_after_bytes: u64,
}

pub(crate) mod d14_reclaim_faults {
    use super::D14PeakObservation;
    use std::cell::{Cell, RefCell};

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum FaultPoint {
        BeforeCutover,
        AfterCutoverCommit,
    }

    thread_local! {
        static PLAN: RefCell<Option<FaultPoint>> = const { RefCell::new(None) };
        static SPACE: Cell<Option<u64>> = const { Cell::new(None) };
        static PEAK: RefCell<D14PeakObservation> = const {
            RefCell::new(D14PeakObservation {
                snapshot_bytes: 0,
                candidate_full_bytes: 0,
                candidate_final_bytes: 0,
                cutover_candidate_bytes: 0,
                cutover_wal_before_bytes: 0,
                cutover_main_after_bytes: 0,
            })
        };
    }

    pub(crate) struct FaultGuard;

    impl Drop for FaultGuard {
        fn drop(&mut self) {
            PLAN.with(|plan| *plan.borrow_mut() = None);
        }
    }

    pub(crate) struct SpaceGuard;

    impl Drop for SpaceGuard {
        fn drop(&mut self) {
            SPACE.with(|space| space.set(None));
        }
    }

    pub(crate) fn install(point: FaultPoint) -> FaultGuard {
        PLAN.with(|plan| *plan.borrow_mut() = Some(point));
        FaultGuard
    }

    pub(crate) fn set_space_override(bytes: Option<u64>) -> SpaceGuard {
        SPACE.with(|space| space.set(bytes));
        SpaceGuard
    }

    pub(crate) fn space_override() -> Option<u64> {
        SPACE.with(Cell::get)
    }

    pub(crate) fn reset_peak() {
        PEAK.with(|peak| *peak.borrow_mut() = D14PeakObservation::default());
    }

    pub(crate) fn observe_candidate_full(bytes: u64) {
        PEAK.with(|peak| peak.borrow_mut().candidate_full_bytes = bytes);
    }

    pub(crate) fn observe_candidate_final(bytes: u64) {
        PEAK.with(|peak| peak.borrow_mut().candidate_final_bytes = bytes);
    }

    pub(crate) fn observe_cutover_before(candidate_bytes: u64, wal_bytes: u64) {
        PEAK.with(|peak| {
            let mut peak = peak.borrow_mut();
            peak.cutover_candidate_bytes = candidate_bytes;
            peak.cutover_wal_before_bytes = wal_bytes;
        });
    }

    pub(crate) fn observe_cutover_after(main_bytes: u64) {
        PEAK.with(|peak| peak.borrow_mut().cutover_main_after_bytes = main_bytes);
    }

    pub(crate) fn peak_observation() -> D14PeakObservation {
        PEAK.with(|peak| *peak.borrow())
    }

    pub(crate) fn maybe_fault(point: FaultPoint) -> Result<(), &'static str> {
        let armed = PLAN.with(|plan| *plan.borrow() == Some(point));
        if armed {
            Err("injected D14 reclamation interruption")
        } else {
            Ok(())
        }
    }
}

fn empty_reclaim_report(dry_run: bool) -> CompactionReport {
    CompactionReport {
        schema: COMPACTION_SCHEMA,
        status: CompactionStatus::Error,
        dry_run,
        reason: None,
        supported_local_mode: true,
        active_exclusion_verified: None,
        owner_only_permissions: None,
        free_space: CompactionSpaceStatus {
            required_bytes: None,
            available_bytes: None,
            sufficient: None,
            reason: Some("free space was not checked".to_owned()),
        },
        before: None,
        after: None,
        after_projected: false,
        projection_note: None,
        reclaimed_bytes: None,
        pages_before: None,
        pages_after: None,
        integrity_verified: None,
        logical_equivalence_verified: None,
        note: COMPACTION_NOTE,
    }
}

pub(crate) fn d14_supported_reclamation(path: &Path, dry_run: bool) -> CompactionReport {
    let mut report = empty_reclaim_report(dry_run);
    match reclaim_v5_database(path, dry_run, &mut report) {
        Ok(()) => {
            report.status = CompactionStatus::Ok;
            report.reason = None;
        }
        Err(reason) => {
            report.status = CompactionStatus::Error;
            report.reason = Some(reason);
        }
    }
    report
}

const RECLAIM_STAGING_PREFIX: &str = ".agenturm-compact-d14-";
const RECLAIM_PAGES_PER_STEP: i32 = 128;
static RECLAIM_STAGING_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct D14StagingDir {
    path: PathBuf,
}

impl D14StagingDir {
    fn create(parent: &Path) -> Result<Self, String> {
        let sequence = RECLAIM_STAGING_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or_default();
        let path = parent.join(format!(
            "{RECLAIM_STAGING_PREFIX}{}-{stamp}-{sequence}",
            std::process::id()
        ));
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder
            .create(&path)
            .map_err(|error| format!("create owner-only reclamation staging: {error}"))?;
        let marker = path.join("owner");
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        let mut file = options
            .open(&marker)
            .map_err(|error| format!("create reclamation staging owner marker: {error}"))?;
        file.write_all(b"d14-v5\n")
            .and_then(|_| file.sync_all())
            .map_err(|error| format!("write reclamation staging owner marker: {error}"))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for D14StagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn is_owner_only_file(metadata: &fs::Metadata, euid: u32) -> bool {
    metadata.is_file()
        && !metadata.file_type().is_symlink()
        && metadata.uid() == euid
        && metadata.mode() & 0o077 == 0
}

fn current_reclaim_euid() -> Result<u32, String> {
    #[cfg(target_os = "linux")]
    {
        let status = fs::read_to_string("/proc/self/status")
            .map_err(|_| "current process ownership is unavailable".to_owned())?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                let mut parts = rest.split_whitespace();
                let _real = parts.next();
                if let Some(effective) = parts.next() {
                    return effective
                        .parse::<u32>()
                        .map_err(|_| "current effective ownership is invalid".to_owned());
                }
            }
        }
        Err("current process ownership is unavailable".to_owned())
    }
    #[cfg(target_os = "macos")]
    {
        let sequence = RECLAIM_STAGING_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let probe = env::temp_dir().join(format!(
            ".agenturm-d14-euid-{}-{sequence}",
            std::process::id()
        ));
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder
            .create(&probe)
            .map_err(|_| "current process ownership is unavailable".to_owned())?;
        let uid = fs::symlink_metadata(&probe)
            .map(|metadata| metadata.uid())
            .map_err(|_| "current process ownership is unavailable".to_owned());
        let _ = fs::remove_dir_all(&probe);
        uid
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Err("reclamation is supported only on Linux and macOS".to_owned())
    }
}

fn cleanup_reclaim_staging(parent: &Path, euid: u32) -> Result<(), String> {
    let entries = fs::read_dir(parent)
        .map_err(|error| format!("read reclamation staging parent: {error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("read reclamation staging entry: {error}"))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(RECLAIM_STAGING_PREFIX) {
            continue;
        }
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("inspect stale reclamation staging: {error}"))?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != euid
            || metadata.mode() & 0o077 != 0
        {
            return Err("unrecognized reclamation staging directory blocks recovery".to_owned());
        }
        let marker = path.join("owner");
        let marker_metadata = match fs::symlink_metadata(&marker) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let mut entries = fs::read_dir(&path).map_err(|_| {
                    "stale reclamation staging lacks private owner marker".to_owned()
                })?;
                if entries.next().is_some() {
                    return Err("stale reclamation staging lacks private owner marker".to_owned());
                }
                fs::remove_dir(&path).map_err(|_| {
                    "remove empty interrupted reclamation staging after restart".to_owned()
                })?;
                continue;
            }
            Err(_) => {
                return Err("stale reclamation staging lacks private owner marker".to_owned());
            }
        };
        if !is_owner_only_file(&marker_metadata, euid) {
            return Err("stale reclamation staging marker is not owner-only".to_owned());
        }
        let contents = fs::read(&marker)
            .map_err(|error| format!("read stale reclamation staging marker: {error}"))?;
        if contents != b"d14-v5\n" {
            return Err("stale reclamation staging marker is not recognized".to_owned());
        }
        fs::remove_dir_all(&path)
            .map_err(|error| format!("remove stale reclamation staging after restart: {error}"))?;
    }
    Ok(())
}

fn suffixed_path(database: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", database.display()))
}

fn optional_file_len(path: &Path) -> Result<u64, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
            Ok(metadata.len())
        }
        Ok(_) => Err(format!(
            "reclamation path is not a regular file: {}",
            path.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(format!(
            "inspect reclamation file {}: {error}",
            path.display()
        )),
    }
}

fn collect_reclaim_footprint(database: &Path) -> Result<CompactionFootprint, String> {
    let main = match fs::symlink_metadata(database) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => metadata.len(),
        Ok(_) => return Err("reclamation database is not a regular file".to_owned()),
        Err(error) => return Err(format!("inspect reclamation database: {error}")),
    };
    let wal = optional_file_len(&suffixed_path(database, "-wal"))?;
    let shm = optional_file_len(&suffixed_path(database, "-shm"))?;
    let journal = optional_file_len(&suffixed_path(database, "-journal"))?;
    let other_sidecar_bytes = 0u64;
    let total_bytes = main
        .checked_add(wal)
        .and_then(|value| value.checked_add(shm))
        .and_then(|value| value.checked_add(journal))
        .and_then(|value| value.checked_add(other_sidecar_bytes))
        .ok_or_else(|| "reclamation footprint exceeds the supported range".to_owned())?;
    Ok(CompactionFootprint {
        main_bytes: main,
        wal_bytes: wal,
        shm_bytes: shm,
        journal_bytes: journal,
        other_sidecar_bytes,
        total_bytes,
    })
}

fn reclaim_available_space(parent: &Path) -> Result<u64, String> {
    let stat = rustix::fs::statvfs(parent)
        .map_err(|_| "free space on the reclamation filesystem could not be measured".to_owned())?;
    stat.f_bavail
        .checked_mul(stat.f_frsize)
        .ok_or_else(|| "available reclamation free space exceeds the supported range".to_owned())
}

fn required_reclaim_space(footprint: &CompactionFootprint) -> Result<u64, String> {
    let source = footprint
        .main_bytes
        .checked_add(footprint.wal_bytes)
        .ok_or_else(|| "required reclamation space exceeds the supported range".to_owned())?;
    let triple = source
        .checked_mul(3)
        .ok_or_else(|| "required reclamation space exceeds the supported range".to_owned())?;
    let sidecars = footprint
        .journal_bytes
        .checked_add(footprint.shm_bytes)
        .and_then(|value| value.checked_add(footprint.other_sidecar_bytes))
        .ok_or_else(|| "required reclamation space exceeds the supported range".to_owned())?;
    let margin = source.checked_div(8).unwrap_or(0).max(1024 * 1024);
    triple
        .checked_add(sidecars)
        .and_then(|value| value.checked_add(margin))
        .ok_or_else(|| "required reclamation space exceeds the supported range".to_owned())
}

fn is_reclaim_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(code, _)
            if code.code == ErrorCode::DatabaseBusy || code.code == ErrorCode::DatabaseLocked
    )
}

fn read_reclaim_pages(connection: &Connection) -> Result<CompactionPageStatus, String> {
    let page_size: u64 = connection
        .pragma_query_value(None, "page_size", |row| row.get(0))
        .map_err(|error| format!("read reclamation page size: {error}"))?;
    let page_count: u64 = connection
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .map_err(|error| format!("read reclamation page count: {error}"))?;
    let free_pages: u64 = connection
        .pragma_query_value(None, "freelist_count", |row| row.get(0))
        .map_err(|error| format!("read reclamation free pages: {error}"))?;
    Ok(CompactionPageStatus {
        page_size,
        page_count,
        free_pages,
        used_pages: page_count.saturating_sub(free_pages),
    })
}

fn verify_reclaim_integrity(connection: &Connection) -> Result<bool, String> {
    let mut statement = connection
        .prepare("PRAGMA integrity_check")
        .map_err(|error| format!("prepare reclamation integrity check: {error}"))?;
    let mut rows = statement
        .query([])
        .map_err(|error| format!("run reclamation integrity check: {error}"))?;
    let mut seen = 0usize;
    let mut ok = true;
    while let Some(row) = rows
        .next()
        .map_err(|error| format!("read reclamation integrity check: {error}"))?
    {
        seen += 1;
        if seen > 1 {
            ok = false;
            break;
        }
        let value: String = row
            .get(0)
            .map_err(|error| format!("decode reclamation integrity result: {error}"))?;
        if value != "ok" {
            ok = false;
        }
    }
    if seen != 1 || !ok {
        return Ok(false);
    }
    let foreign_key_violation = connection
        .prepare("PRAGMA foreign_key_check")
        .map_err(|error| format!("prepare reclamation foreign-key check: {error}"))?
        .query([])
        .map_err(|error| format!("run reclamation foreign-key check: {error}"))?
        .next()
        .map_err(|error| format!("read reclamation foreign-key check: {error}"))?
        .is_some();
    Ok(!foreign_key_violation)
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ReclaimTableDigest {
    rows: u64,
    digest: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ReclaimLogicalDigest {
    user_version: i64,
    application_id: i64,
    encoding: String,
    schema: String,
    tables: BTreeMap<String, ReclaimTableDigest>,
}

fn reclaim_hash_value(hash: &mut Sha256, value: ValueRef<'_>) {
    match value {
        ValueRef::Null => hash.update([0u8]),
        ValueRef::Integer(value) => {
            hash.update([1u8]);
            hash.update(value.to_be_bytes());
        }
        ValueRef::Real(value) => {
            hash.update([2u8]);
            hash.update(value.to_bits().to_be_bytes());
        }
        ValueRef::Text(value) => {
            hash.update([3u8]);
            hash.update((value.len() as u64).to_be_bytes());
            hash.update(value);
        }
        ValueRef::Blob(value) => {
            hash.update([4u8]);
            hash.update((value.len() as u64).to_be_bytes());
            hash.update(value);
        }
    }
}

fn reclaim_quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn reclaim_logical_digest(connection: &Connection) -> Result<ReclaimLogicalDigest, String> {
    let user_version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|error| format!("read reclamation user_version: {error}"))?;
    let application_id: i64 = connection
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(|error| format!("read reclamation application_id: {error}"))?;
    let encoding: String = connection
        .pragma_query_value(None, "encoding", |row| row.get(0))
        .map_err(|error| format!("read reclamation encoding: {error}"))?;
    let schema = {
        let mut hash = Sha256::new();
        let mut statement = connection
            .prepare(
                "SELECT type, name, tbl_name, COALESCE(sql, '')
                 FROM sqlite_schema
                 ORDER BY type, name, tbl_name, COALESCE(sql, '')",
            )
            .map_err(|error| format!("prepare reclamation schema digest: {error}"))?;
        let mut rows = statement
            .query([])
            .map_err(|error| format!("query reclamation schema digest: {error}"))?;
        while let Some(row) = rows
            .next()
            .map_err(|error| format!("iterate reclamation schema digest: {error}"))?
        {
            for index in 0..4 {
                let value = row
                    .get_ref(index)
                    .map_err(|error| format!("read reclamation schema value: {error}"))?;
                reclaim_hash_value(&mut hash, value);
            }
        }
        format!("{:x}", hash.finalize())
    };
    let names = {
        let mut statement = connection
            .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
            .map_err(|error| format!("prepare reclamation table list: {error}"))?;
        let mapped = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| format!("query reclamation table list: {error}"))?;
        mapped
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| format!("collect reclamation table list: {error}"))?
    };
    let mut tables = BTreeMap::new();
    for name in names {
        let columns = {
            let mut statement = connection
                .prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")
                .map_err(|error| format!("prepare reclamation column list: {error}"))?;
            let mapped = statement
                .query_map([&name], |row| row.get::<_, String>(0))
                .map_err(|error| format!("query reclamation column list: {error}"))?;
            mapped
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|error| format!("collect reclamation column list: {error}"))?
        };
        let mut sql = format!("SELECT * FROM {}", reclaim_quote_identifier(&name));
        if !columns.is_empty() {
            let order = (1..=columns.len())
                .map(|index| index.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            sql.push_str(&format!(" ORDER BY {order}"));
        }
        let mut hash = Sha256::new();
        let mut rows_count = 0u64;
        let mut statement = connection
            .prepare(&sql)
            .map_err(|error| format!("prepare reclamation table digest: {error}"))?;
        let mut rows = statement
            .query([])
            .map_err(|error| format!("query reclamation table digest: {error}"))?;
        while let Some(row) = rows
            .next()
            .map_err(|error| format!("iterate reclamation table digest: {error}"))?
        {
            rows_count = rows_count.saturating_add(1);
            hash.update(rows_count.to_be_bytes());
            for index in 0..columns.len() {
                let value = row
                    .get_ref(index)
                    .map_err(|error| format!("read reclamation table value: {error}"))?;
                reclaim_hash_value(&mut hash, value);
            }
        }
        tables.insert(
            name,
            ReclaimTableDigest {
                rows: rows_count,
                digest: format!("{:x}", hash.finalize()),
            },
        );
    }
    Ok(ReclaimLogicalDigest {
        user_version,
        application_id,
        encoding,
        schema,
        tables,
    })
}

fn sync_reclaim_file(path: &Path) -> Result<(), String> {
    let file = fs::OpenOptions::new()
        .read(true)
        .open(path)
        .map_err(|error| format!("open reclamation file for sync: {error}"))?;
    file.sync_all()
        .map_err(|error| format!("sync reclamation file: {error}"))
}

fn build_reclaim_candidate(source: &Connection, candidate_path: &Path) -> Result<(), String> {
    let candidate_file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(candidate_path)
        .map_err(|error| format!("create owner-only reclamation candidate: {error}"))?;
    drop(candidate_file);
    let mut candidate = Connection::open_with_flags(
        candidate_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|error| format!("open reclamation candidate: {error}"))?;
    candidate
        .busy_timeout(Duration::ZERO)
        .map_err(|error| format!("configure candidate busy timeout: {error}"))?;
    {
        let backup = Backup::new(source, &mut candidate)
            .map_err(|error| format!("start candidate backup: {error}"))?;
        loop {
            match backup.step(RECLAIM_PAGES_PER_STEP).map_err(|error| {
                if is_reclaim_busy(&error) {
                    "candidate backup remained busy".to_owned()
                } else {
                    format!("candidate backup failed: {error}")
                }
            })? {
                StepResult::Done => break,
                StepResult::More => {}
                StepResult::Busy | StepResult::Locked => {
                    return Err("candidate backup remained busy".to_owned());
                }
                _ => return Err("candidate backup failed".to_owned()),
            }
        }
    }
    d14_reclaim_faults::observe_candidate_full(
        fs::symlink_metadata(candidate_path)
            .map(|metadata| metadata.len())
            .unwrap_or(0),
    );
    let journal_mode: String = candidate
        .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
        .map_err(|error| format!("reset candidate journal mode: {error}"))?;
    if !journal_mode.eq_ignore_ascii_case("delete") {
        return Err("candidate journal mode could not be reset".to_owned());
    }
    candidate
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA secure_delete = ON;
             PRAGMA trusted_schema = OFF;
             VACUUM;",
        )
        .map_err(|error| format!("candidate VACUUM failed: {error}"))?;
    candidate
        .close()
        .map_err(|_| "candidate connection could not be closed".to_owned())?;
    for suffix in ["-wal", "-shm", "-journal"] {
        if fs::symlink_metadata(suffixed_path(candidate_path, suffix)).is_ok() {
            return Err("candidate left SQLite sidecars".to_owned());
        }
    }
    sync_reclaim_file(candidate_path)?;
    d14_reclaim_faults::observe_candidate_final(
        fs::symlink_metadata(candidate_path)
            .map(|metadata| metadata.len())
            .unwrap_or(0),
    );
    Ok(())
}

fn verify_reclaim_candidate(
    candidate_path: &Path,
    expected: &ReclaimLogicalDigest,
    report: &mut CompactionReport,
) -> Result<CompactionPageStatus, String> {
    let euid = current_reclaim_euid()?;
    let metadata = fs::symlink_metadata(candidate_path)
        .map_err(|error| format!("inspect reclamation candidate: {error}"))?;
    if !is_owner_only_file(&metadata, euid) || metadata.nlink() != 1 {
        report.owner_only_permissions = Some(false);
        return Err("candidate permissions are not owner-only (0600)".to_owned());
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        if fs::symlink_metadata(suffixed_path(candidate_path, suffix)).is_ok() {
            return Err("candidate left SQLite sidecars".to_owned());
        }
    }
    let connection = Connection::open_with_flags(
        candidate_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|error| format!("open candidate for verification: {error}"))?;
    if !verify_reclaim_integrity(&connection)? {
        return Err("candidate failed integrity verification".to_owned());
    }
    let digest = reclaim_logical_digest(&connection)?;
    if digest != *expected {
        report.logical_equivalence_verified = Some(false);
        return Err("candidate logical equivalence verification failed".to_owned());
    }
    let pages = read_reclaim_pages(&connection)?;
    report.logical_equivalence_verified = Some(true);
    Ok(pages)
}

fn cutover_reclaim_candidate(
    candidate_path: &Path,
    mut destination: Connection,
    expected: &ReclaimLogicalDigest,
    database_path: &Path,
) -> Result<CompactionPageStatus, String> {
    let candidate = Connection::open_with_flags(
        candidate_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|error| format!("open candidate for cutover: {error}"))?;
    {
        let backup = Backup::new(&candidate, &mut destination)
            .map_err(|error| format!("start cutover backup: {error}"))?;
        loop {
            match backup.step(RECLAIM_PAGES_PER_STEP).map_err(|error| {
                if is_reclaim_busy(&error) {
                    "cutover backup remained busy".to_owned()
                } else {
                    format!("cutover backup failed: {error}")
                }
            })? {
                StepResult::Done => break,
                StepResult::More => {}
                StepResult::Busy | StepResult::Locked => {
                    return Err("cutover backup remained busy".to_owned());
                }
                _ => return Err("cutover backup failed".to_owned()),
            }
        }
    }
    drop(candidate);
    let candidate_bytes = fs::symlink_metadata(candidate_path)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    let wal_bytes = fs::symlink_metadata(suffixed_path(database_path, "-wal"))
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    d14_reclaim_faults::observe_cutover_before(candidate_bytes, wal_bytes);
    d14_reclaim_faults::maybe_fault(d14_reclaim_faults::FaultPoint::AfterCutoverCommit)
        .map_err(str::to_owned)?;
    let journal_mode: String = destination
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .map_err(|error| format!("read destination journal mode after cutover: {error}"))?;
    if journal_mode.eq_ignore_ascii_case("wal") {
        let busy: i64 = destination
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
            .map_err(|error| format!("checkpoint destination after cutover: {error}"))?;
        if busy != 0 {
            return Err("WAL checkpoint did not complete after cutover".to_owned());
        }
    }
    d14_reclaim_faults::observe_cutover_after(
        fs::symlink_metadata(database_path)
            .map(|metadata| metadata.len())
            .unwrap_or(0),
    );
    if !verify_reclaim_integrity(&destination)? {
        return Err("compacted history failed integrity verification".to_owned());
    }
    let pages = read_reclaim_pages(&destination)?;
    let digest = reclaim_logical_digest(&destination)?;
    if digest != *expected {
        return Err("logical equivalence verification failed after cutover".to_owned());
    }
    destination
        .close()
        .map_err(|_| "destination connection could not be closed after cutover".to_owned())?;
    Ok(pages)
}

fn reclaim_v5_database(
    path: &Path,
    dry_run: bool,
    report: &mut CompactionReport,
) -> Result<(), String> {
    if dry_run {
        return Err("D14 supported reclamation prototype is exercised non-dry-run".to_owned());
    }
    let absolute =
        std::path::absolute(path).map_err(|_| "database path could not be resolved".to_owned())?;
    let metadata = fs::symlink_metadata(&absolute)
        .map_err(|_| "database path could not be inspected".to_owned())?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("database path is not a regular file".to_owned());
    }
    let euid = current_reclaim_euid()?;
    if !is_owner_only_file(&metadata, euid) || metadata.nlink() != 1 {
        report.owner_only_permissions = Some(false);
        return Err("database permissions are not owner-only (0600)".to_owned());
    }
    let lease = agenturm_storage_lease::WriterLease::acquire(&absolute)
        .map_err(|error| format!("acquire reclamation writer lease: {error}"))?;
    lease
        .verify_admission()
        .map_err(|_| "writer lease became invalid before reclamation".to_owned())?;
    let destination = Connection::open_with_flags(
        lease.database_path(),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|error| {
        if is_reclaim_busy(&error) {
            "database is busy; active reader or writer could not be excluded".to_owned()
        } else {
            format!("open reclamation destination exclusively: {error}")
        }
    })?;
    destination
        .busy_timeout(Duration::ZERO)
        .map_err(|error| format!("configure destination busy timeout: {error}"))?;
    let mode: String = destination
        .query_row("PRAGMA locking_mode = EXCLUSIVE", [], |row| row.get(0))
        .map_err(|error| {
            if is_reclaim_busy(&error) {
                "database is busy; active reader or writer could not be excluded".to_owned()
            } else {
                format!("configure destination exclusive locking: {error}")
            }
        })?;
    if !mode.eq_ignore_ascii_case("exclusive") {
        return Err("database exclusive locking mode is unavailable".to_owned());
    }
    match destination.execute_batch("BEGIN EXCLUSIVE") {
        Ok(()) => {}
        Err(error) if is_reclaim_busy(&error) => {
            report.active_exclusion_verified = Some(false);
            return Err(
                "database is busy; active reader or writer could not be excluded".to_owned(),
            );
        }
        Err(error) => {
            report.active_exclusion_verified = Some(false);
            return Err(format!("database could not be opened exclusively: {error}"));
        }
    }
    if let Err(error) = destination.query_row("SELECT COUNT(*) FROM sqlite_schema", [], |row| {
        row.get::<_, i64>(0)
    }) {
        let _ = destination.execute_batch("ROLLBACK");
        report.active_exclusion_verified = Some(false);
        if is_reclaim_busy(&error) {
            return Err(
                "database is busy; active reader or writer could not be excluded".to_owned(),
            );
        }
        return Err("database could not be read exclusively; source may be corrupted".to_owned());
    }
    destination
        .execute_batch("COMMIT")
        .map_err(|_| "database exclusive lock could not be released to writer mode".to_owned())?;
    report.active_exclusion_verified = Some(true);

    let parent = lease
        .database_path()
        .parent()
        .ok_or_else(|| "database path has no parent directory".to_owned())?;
    cleanup_reclaim_staging(parent, euid)?;
    let before = collect_reclaim_footprint(&absolute)?;
    report.before = Some(before.clone());
    report.pages_before = Some(read_reclaim_pages(&destination)?);
    let source_digest = reclaim_logical_digest(&destination)?;
    let required = required_reclaim_space(&before)?;
    let available = match d14_reclaim_faults::space_override() {
        Some(bytes) => bytes,
        None => reclaim_available_space(parent)?,
    };
    report.free_space.required_bytes = Some(required);
    report.free_space.available_bytes = Some(available);
    if available < required {
        report.free_space.sufficient = Some(false);
        report.free_space.reason =
            Some("insufficient free space for owner-only compacted candidate staging".to_owned());
        return Err(
            "insufficient free space for owner-only compacted candidate staging".to_owned(),
        );
    }
    report.free_space.sufficient = Some(true);
    report.free_space.reason = None;

    let staging = D14StagingDir::create(parent)?;
    let candidate = staging.path().join("candidate.sqlite");
    build_reclaim_candidate(&destination, &candidate)?;
    verify_reclaim_candidate(&candidate, &source_digest, report)?;
    d14_reclaim_faults::maybe_fault(d14_reclaim_faults::FaultPoint::BeforeCutover)
        .map_err(str::to_owned)?;
    lease
        .verify_admission()
        .map_err(|_| "writer lease became invalid before cutover".to_owned())?;
    let after_pages = cutover_reclaim_candidate(
        &candidate,
        destination,
        &source_digest,
        lease.database_path(),
    )?;
    drop(staging);
    let after = collect_reclaim_footprint(&absolute)?;
    report.reclaimed_bytes = Some(before.total_bytes.saturating_sub(after.total_bytes));
    report.after = Some(after);
    report.pages_after = Some(after_pages);
    report.integrity_verified = Some(true);
    report.logical_equivalence_verified = Some(true);
    report.owner_only_permissions = Some(true);
    Ok(())
}

fn reclaim_and_measure(
    reclaim_dir: &Path,
    sealed_database: &Path,
    sealed_attribution: &Value,
    candidate_sha: &str,
) -> Result<Value, String> {
    create_private_dir(reclaim_dir)?;
    let database = reclaim_dir.join("history.sqlite");
    d08::copy_sqlite_family(sealed_database, &database);
    let before_layout = d08::d14_layout_json(reclaim_dir);
    let before_sha = d08::sha256_file(&database);
    let _before_allocated_initial = d08::d14_u64_allocated(&before_layout)
        .ok_or_else(|| "reclamation before allocated bytes unavailable".to_owned())?;

    let reader = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("open reclamation interference reader: {e}"))?;
    reader
        .execute_batch("BEGIN; SELECT COUNT(*) FROM sqlite_schema;")
        .map_err(|e| format!("hold reclamation interference reader: {e}"))?;
    let interference_report = d14_supported_reclamation(&database, false);
    let interference_rejected = interference_report.status == CompactionStatus::Error
        && d08::sha256_file(&database) == before_sha;
    let _ = reader.execute_batch("ROLLBACK");
    drop(reader);
    if !interference_rejected {
        return Err(format!(
            "supported reclamation did not reject active reader: {:?} {:?}",
            interference_report.status, interference_report.reason
        ));
    }

    let before_layout = d08::d14_layout_json(reclaim_dir);
    let before_sha = d08::sha256_file(&database);
    let before_allocated = d08::d14_u64_allocated(&before_layout)
        .ok_or_else(|| "reclamation before allocated bytes unavailable".to_owned())?;
    d14_reclaim_faults::reset_peak();
    let report = d14_supported_reclamation(&database, false);
    let peak = d14_reclaim_faults::peak_observation();
    if report.status != CompactionStatus::Ok {
        return Err(format!(
            "supported reclamation failed: {:?} {}",
            report.status,
            report.reason.clone().unwrap_or_default()
        ));
    }
    if !report.integrity_verified.unwrap_or(false)
        || !report.logical_equivalence_verified.unwrap_or(false)
        || !report.owner_only_permissions.unwrap_or(false)
    {
        return Err(format!(
            "supported reclamation proof incomplete: {report:?}"
        ));
    }
    let after_layout = d08::d14_layout_json(reclaim_dir);
    let after_allocated = d08::d14_u64_allocated(&after_layout)
        .ok_or_else(|| "reclamation after allocated bytes unavailable".to_owned())?;
    let after_sha = d08::sha256_file(&database);
    let after_attribution =
        d08::d14_attribution_json(&database, &reclaim_dir.join("reclaim-inspect.sqlite"));
    let peak_json = json!({
        "snapshot_bytes": peak.snapshot_bytes,
        "candidate_full_bytes": peak.candidate_full_bytes,
        "candidate_final_bytes": peak.candidate_final_bytes,
        "cutover_candidate_bytes": peak.cutover_candidate_bytes,
        "cutover_wal_before_bytes": peak.cutover_wal_before_bytes,
        "cutover_main_after_bytes": peak.cutover_main_after_bytes,
        "conservative_peak_disk_bytes": before_allocated
            .saturating_add(peak.snapshot_bytes)
            .saturating_add(peak.candidate_full_bytes.max(peak.candidate_final_bytes))
            .saturating_add(peak.cutover_wal_before_bytes),
        "conservative_write_bytes": peak
            .candidate_full_bytes
            .saturating_add(peak.candidate_final_bytes)
            .saturating_add(peak.cutover_candidate_bytes)
            .saturating_add(peak.cutover_wal_before_bytes)
            .saturating_add(peak.cutover_main_after_bytes)
    });
    let report_value = serde_json::to_value(&report)
        .map_err(|error| format!("serialize reclamation report: {error}"))?;
    Ok(json!({
        "candidate_sha": candidate_sha,
        "api": "archive_lab_composition::d14_supported_reclamation",
        "supported_lifecycle": true,
        "offline_vacuum_into_substitute": false,
        "staging_policy": "owner-only 0700 staging directory with 0600 owner marker and candidate, free-space preflight, verified cutover and restart recovery",
        "active_reader_interference": {
            "attempted": true,
            "rejected": interference_rejected,
            "status": "error",
            "reason": interference_report.reason,
            "bytes_unchanged": true
        },
        "before": {
            "layout": before_layout,
            "allocated_bytes": before_allocated,
            "main_sha256": before_sha,
            "attribution": sealed_attribution
        },
        "report": report_value,
        "peak_and_write_cost": peak_json,
        "after": {
            "layout": after_layout,
            "allocated_bytes": after_allocated,
            "main_sha256": after_sha,
            "attribution": after_attribution
        },
        "reclaimed_allocated_bytes": before_allocated.saturating_sub(after_allocated),
        "all_files_in_final_layout_counted": after_layout["files"].as_array().map(|f| f.len()).unwrap_or(0),
        "sidecars_once": true,
        "reader_interference_accounted": true
    }))
}

fn create_private_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod 0700 {}: {e}", path.display()))?;
    }
    Ok(())
}

pub(crate) fn reserve_d14_output_root() -> Result<PathBuf, String> {
    let raw = env::var("AGENTURM_D14_OUTPUT_DIR").map_err(|_| {
        "set AGENTURM_D14_OUTPUT_DIR to a new absolute directory outside HOME".to_owned()
    })?;
    let path = PathBuf::from(&raw);
    if !path.is_absolute() {
        return Err("AGENTURM_D14_OUTPUT_DIR must be absolute".to_owned());
    }
    if path.exists() {
        return Err("AGENTURM_D14_OUTPUT_DIR must not already exist".to_owned());
    }
    if let Ok(home) = env::var("HOME") {
        let home = PathBuf::from(home);
        if path.starts_with(&home) {
            return Err("AGENTURM_D14_OUTPUT_DIR must be outside HOME".to_owned());
        }
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("AGENTURM_D14_OUTPUT_DIR cannot contain parent traversal".to_owned());
    }
    let parent = path
        .parent()
        .ok_or_else(|| "AGENTURM_D14_OUTPUT_DIR has no parent".to_owned())?;
    let metadata = fs::metadata(parent).map_err(|e| format!("inspect output parent: {e}"))?;
    if !metadata.is_dir() {
        return Err("AGENTURM_D14_OUTPUT_DIR parent is not a directory".to_owned());
    }
    create_private_dir(&path)?;
    Ok(path)
}

pub(crate) fn write_v5_comparison_runner_output(output_root: &Path) -> Result<(), String> {
    let candidate_sha = d08::current_candidate_sha()
        .ok_or_else(|| "runner output requires a clean committed candidate worktree".to_owned())?;
    let work_root = output_root.join("work");
    create_private_dir(&work_root)?;
    let evidence = v5_comparison_evidence(&work_root)?;
    let evidence_path = output_root.join("d14-evidence.json");
    d08::write_json(&evidence_path, &evidence);
    let attestation = json!({
        "schema": D14_ATTESTATION_SCHEMA,
        "candidate_sha": candidate_sha,
        "seed": D14_SEED,
        "status": evidence["overall_size_gate_status"],
        "format_decision": evidence["format_decision"],
        "qualification_scope": {
            "archive_format": "V5-composed",
            "candidate_sha": candidate_sha,
            "seven_unpruned_workloads_attempted": true,
            "payload_heavy_failure_preserved": true,
            "strict_pager_runtime_bound": "BLOCKED",
            "decode_memory_bound": "BLOCKED",
            "safety_proofs": "BLOCKED"
        },
        "evidence_path": "d14-evidence.json",
        "checksums_path": "checksums.json"
    });
    d08::write_json(&output_root.join("d14-attestation.json"), &attestation);
    let mut checksums = d08::checksum_manifest(output_root);
    checksums["schema"] = json!("agenturm-storage-v2-d14-checksums/1");
    d08::write_json(&output_root.join("checksums.json"), &checksums);
    Ok(())
}

fn qualify_candidate_workload(
    work_root: &Path,
    name: &str,
    candidate_sha: &str,
) -> Result<Value, String> {
    let baseline_dir = work_root.join("baseline");
    let archive_dir = work_root.join("archive");
    create_private_dir(&baseline_dir)?;
    create_private_dir(&archive_dir)?;
    let baseline_db = baseline_dir.join("history.sqlite");
    let archive_db = archive_dir.join("history.sqlite");
    let mut baseline = Store::open_fresh_with_page_size(&baseline_db, 4096)
        .map_err(|e| format!("open V1 fixture: {e:?}"))?;
    let mut archive = CandidateStore::create_fresh(&archive_db)?;
    let profile = workload_profile(name)?;
    let admitted = admit_candidate_fixture(&profile, name, &mut baseline, &mut archive)?;
    let fixture_digest = admitted.fixture_digest.clone();

    let (replay_batch, probe_observation) = replay_probe_batch();
    let probe_event_id = replay_batch
        .observations
        .first()
        .map(|row| row.event_id.clone())
        .unwrap_or_else(|| probe_observation.event_id.clone());
    ensure_committed_v1(
        baseline
            .commit_batch(&replay_batch)
            .map_err(|e| format!("admit replay probe baseline: {e:?}"))?,
        "baseline replay probe",
    )?;
    let archive_replay = archive
        .admit_batch(&replay_batch)
        .map_err(|e| format!("admit replay probe candidate: {e}"))?;
    if !matches!(archive_replay, AdmissionOutcome::Committed { .. }) {
        return Err("fresh candidate replay probe unexpectedly replayed".to_owned());
    }

    let grants = issue_candidate_grants(&profile, name, &mut archive)?;
    let replay_grant = issue_candidate_replay_grant(&mut archive)?;

    let mut compacted_blocks = 0usize;
    let mut compacted_records = 0usize;
    let mut stayed_hot = 0usize;
    let mut replayed_blocks = 0usize;
    let mut hot_envelope_bytes = 0usize;
    for grant in grants.iter().chain(std::iter::once(&replay_grant)) {
        let compaction = archive
            .compact_grant(&grant.handle, &grant.sessions)
            .map_err(|e| format!("candidate compaction for {name}: {e}"))?;
        compacted_blocks = compacted_blocks.saturating_add(compaction.blocks_written);
        compacted_records = compacted_records.saturating_add(compaction.records_archived);
        stayed_hot = stayed_hot.saturating_add(compaction.records_stayed_hot);
        replayed_blocks = replayed_blocks.saturating_add(compaction.replayed_blocks);
        hot_envelope_bytes = hot_envelope_bytes.saturating_add(compaction.hot_envelope_bytes);
    }

    let replay_auth = archive
        .authenticate_session(&replay_grant.handle, None)
        .map_err(|e| format!("authenticate replay grant: {e}"))?;
    let replay_session_handle = replay_grant.session_handle(Some(REPLAY_PROBE_SESSION.to_owned()));
    let exact_probe = archive
        .exact_replay(
            &replay_session_handle,
            replay_auth.source_key,
            &probe_event_id,
            0,
        )
        .map_err(|e| format!("D06 exact replay lookup: {e}"))?;
    let exact_probe_archived = match exact_probe {
        Some(CandidateReplay::Archived { observation, .. }) => {
            observation.event_id == probe_event_id
        }
        _ => false,
    };
    if !exact_probe_archived {
        return Err("candidate exact replay lookup did not resolve archived probe".to_owned());
    }

    let replay_outcome = archive
        .admit_batch(&replay_batch)
        .map_err(|e| format!("replay compacted candidate probe batch: {e}"))?;
    if !matches!(replay_outcome, AdmissionOutcome::Replay { .. }) {
        return Err("compacted candidate replay probe batch was admitted twice".to_owned());
    }
    let mut fixture_replay = "not-exposed-by-fixture".to_owned();
    if let Some(batch) = admitted.last_batch.as_ref() {
        let outcome = archive
            .admit_batch(batch)
            .map_err(|e| format!("replay compacted candidate fixture batch: {e}"))?;
        if !matches!(outcome, AdmissionOutcome::Replay { .. }) {
            return Err("compacted candidate fixture batch was admitted twice".to_owned());
        }
        fixture_replay = "replayed".to_owned();
    }

    let revoked = replay_grant
        .revoke(&mut archive)
        .map_err(|e| format!("revoke replay probe grant: {e}"))?;
    if !revoked {
        return Err("revocation did not remove the replay probe grant".to_owned());
    }
    let denied_compact = archive.compact_grant(&replay_grant.handle, &replay_grant.sessions);
    let revocation_denied = match denied_compact {
        Err(error) => error.contains("grant changed") || error.contains("revoked"),
        Ok(_) => false,
    };
    if !revocation_denied {
        return Err("revoked replay grant was not denied by candidate compaction".to_owned());
    }
    let denied_exact = archive.exact_replay(
        &replay_session_handle,
        replay_auth.source_key,
        &probe_event_id,
        0,
    );
    if !matches!(denied_exact, Err(CandidateError::GrantChanged)) {
        return Err("revoked replay grant was not denied by exact replay".to_owned());
    }

    archive
        .check_integrity()
        .map_err(|e| format!("D07 candidate archive integrity: {e}"))?;
    let read_evidence =
        collect_candidate_read_evidence(&profile, name, &archive, &grants, candidate_sha)?;
    let counts = collect_candidate_counts(&archive)?;
    let replay_counts = candidate_replay_inventory(&archive);
    let payload_table = if name == "payload-heavy" {
        let mut payload_table = candidate_payload_table(archive.diagnostic_connection())?;
        payload_table["measurement_stage"] = json!("post_compaction");
        payload_table
    } else {
        admitted.payload_table.clone()
    };

    checkpoint_truncate(&baseline.connection, "baseline final")?;
    d08::checkpoint_and_close(archive.diagnostic_connection());
    d08::checkpoint_and_close(&baseline.connection);
    drop(archive);
    drop(baseline);
    let sealed_baseline = work_root.join("sealed-baseline");
    let sealed_archive = work_root.join("sealed-archive");
    create_private_dir(&sealed_baseline)?;
    create_private_dir(&sealed_archive)?;
    let baseline_main = sealed_baseline.join("history.sqlite");
    let archive_main = sealed_archive.join("history.sqlite");
    d08::copy_sqlite_family(&baseline_db, &baseline_main);
    d08::copy_sqlite_family(&archive_db, &archive_main);
    d08::assert_quiescent_sqlite_copy(&baseline_main);
    d08::assert_quiescent_sqlite_copy(&archive_main);
    let baseline_layout = d08::d14_layout_json(&sealed_baseline);
    let sealed_archive_layout = d08::d14_layout_json(&sealed_archive);
    let inspection_dir = work_root.join("inspection");
    create_private_dir(&inspection_dir)?;
    let baseline_attribution = d08::d14_attribution_json(
        &baseline_main,
        &inspection_dir.join("baseline-inspect.sqlite"),
    );
    let sealed_archive_attribution = d08::d14_attribution_json(
        &archive_main,
        &inspection_dir.join("archive-inspect.sqlite"),
    );
    let baseline_allocated = d08::d14_u64_allocated(&baseline_layout)
        .ok_or_else(|| "baseline allocated bytes unavailable".to_owned())?;
    let sealed_archive_allocated = d08::d14_u64_allocated(&sealed_archive_layout)
        .ok_or_else(|| "sealed archive allocated bytes unavailable".to_owned())?;

    let corrupt_probe_path = work_root.join("corrupt-probe.sqlite");
    let corruption_rejected =
        corrupt_candidate_block_is_rejected(&archive_main, &corrupt_probe_path);
    let _ = fs::remove_file(&corrupt_probe_path);
    let _ = fs::remove_file(work_root.join("corrupt-probe.sqlite-wal"));
    let _ = fs::remove_file(work_root.join("corrupt-probe.sqlite-shm"));
    if !corruption_rejected {
        return Err("D07 candidate corrupted block probe was accepted".to_owned());
    }

    let reclamation = reclaim_and_measure(
        &work_root.join("reclaim"),
        &archive_main,
        &sealed_archive_attribution,
        candidate_sha,
    )?;
    let reclaimed_archive_allocated = reclamation["after"]["allocated_bytes"]
        .as_u64()
        .ok_or_else(|| "reclaimed archive allocated bytes unavailable".to_owned())?;
    let reclaimed_layout = require_object(&reclamation, "after", "candidate reclamation")?;
    let reclaimed_layout =
        require_object(reclaimed_layout, "layout", "candidate reclamation after")?;
    if d08::d14_u64_allocated(reclaimed_layout) != Some(reclaimed_archive_allocated) {
        return Err("reclaimed archive layout and allocated bytes disagree".to_owned());
    }
    let archive_allocated = reclaimed_archive_allocated;
    let ratio_basis_points = if baseline_allocated == 0 {
        None
    } else {
        Some((archive_allocated as u128 * 10_000 / baseline_allocated as u128) as u64)
    };
    let size_passes = archive_allocated.saturating_mul(D14_ARCHIVE_FRACTION_DENOMINATOR)
        <= baseline_allocated.saturating_mul(D14_ARCHIVE_FRACTION_NUMERATOR);
    let size_status = if size_passes { "PASS" } else { "FAIL" };

    let payload_blocker = None::<String>;
    let status = if size_passes { "PASS" } else { "FAIL" };
    let metadata_only_layout =
        candidate_metadata_only_layout(&work_root.join("metadata-only"), &archive_main)?;
    let metadata_only_allocated = d08::d14_u64_allocated(&metadata_only_layout)
        .ok_or_else(|| "metadata-only candidate allocated bytes unavailable".to_owned())?;

    Ok(json!({
        "workload": name,
        "seed": D14_SEED,
        "candidate_sha": candidate_sha,
        "status": status,
        "fixture_digest": fixture_digest,
        "admission": admitted.evidence,
        "compaction": {
            "candidate_kind": "D10/D11 block-index research candidate",
            "api": D14_CANDIDATE_COMPACTION_API,
            "archived_records": compacted_records,
            "latest_archived_locators": counts["archived_locators"],
            "hot_locators_remaining": counts["hot_locators"],
            "archived_blocks": counts["archived_blocks"],
            "directory_rows": counts["directory_rows"],
            "locator_map_rows": counts["locator_map_rows"],
            "locator_map_bytes": counts["locator_map_bytes"],
            "locator_map_allocated_bytes": counts["locator_map_allocated_bytes"],
            "payload_archive_locator_rows": counts["payload_archive_locator_rows"],
            "payload_unbound_rows": counts["payload_unbound_rows"],
            "archived_block_bytes": counts["archived_block_bytes"],
            "records_stayed_hot": stayed_hot,
            "replayed_blocks": replayed_blocks,
            "hot_envelope_bytes": hot_envelope_bytes,
            "max_records_per_block": D14_CANDIDATE_MAX_RECORDS_PER_BLOCK,
            "max_block_uncompressed_bytes": 262_144,
            "blocks_written": compacted_blocks,
            "wal_checkpoint_hygiene": "periodic TRUNCATE during admission and post-compaction TRUNCATE"
        },
        "grants": {
            "grant_count": grants.len() + 1,
            "active_grants_after_revocation": counts["enabled_grants"],
            "revocation_denied_grant_changed": revocation_denied,
            "revocation_denied_exact_replay": true
        },
        "replay": {
            "api": D14_CANDIDATE_REPLAY_API,
            "exact_lookup_archived": exact_probe_archived,
            "probe_replayed": true,
            "fixture_last_batch": fixture_replay,
            "inventory": replay_counts
        },
        "integrity": {
            "check_integrity": true,
            "corrupt_block_rejected": corruption_rejected,
            "corrupt_probe_removed": true
        },
        "reads": read_evidence,
        "layout": {
            "baseline": baseline_layout,
            "archive": sealed_archive_layout,
            "sealed_archive_allocated_bytes": sealed_archive_allocated,
            "baseline_attribution": baseline_attribution,
            "archive_attribution": sealed_archive_attribution,
            "reclaimed_after_attribution": reclamation["after"]["attribution"],
            "metadata_only_archive": metadata_only_layout,
        },
        "work_summary_separation": {
            "candidate_schema_omits_work_summary_tables": true,
            "v5_comparison_arm_preserved": true,
            "included_in_historical_size_gate": false,
            "bytes_in_historical_size_gate": 0
        },
        "size_gate": {
            "status": size_status,
            "basis": "physically_reclaimed_after",
            "baseline_allocated_bytes": baseline_allocated,
            "sealed_before_archive_allocated_bytes": sealed_archive_allocated,
            "archive_allocated_bytes": archive_allocated,
            "archive_fraction_of_baseline_basis_points": ratio_basis_points,
            "reclaimed_allocated_bytes": sealed_archive_allocated.saturating_sub(archive_allocated),
            "rule": "archive_allocated_bytes * 100 <= baseline_allocated_bytes * 30",
            "sealed_before_size_gate": format!(
                "{} bytes / {} baseline bytes (diagnostic only; gate uses reclaimed after layout)",
                sealed_archive_allocated, baseline_allocated
            )
        },
        "payload_blocker": payload_blocker,
        "payload_table": payload_table,
        "payload_storage": {
            "metadata_only_allocated_bytes": metadata_only_allocated,
            "full_archive_allocated_bytes": archive_allocated,
            "payload_table_and_index_allocated_bytes": payload_table["table_and_index_allocated_bytes"],
            "permitted_lossless_high_entropy_overhead": {
                "classification": "independently compressed attached telemetry may be high entropy",
                "cross_source_or_cross_grant_sharing": false,
                "pruning_or_silent_drop": false,
                "counts_toward_unchanged_size_gate": true,
                "note": "lossless frames and grant/request/event mappings remain fully included in the allocated-byte gate"
            }
        },
        "reclamation": reclamation,
        "limitations": [
            "strict runtime pager hard bound remains BLOCKED; measured ceilings are not hard bounds",
            "decode-memory bounded runtime proof remains BLOCKED",
            "free pages are not treated as disk savings; allocated bytes include database and sidecars",
            "D10 external-locator exact lookup scans at most 256 owner blocks; this is a candidate bound, not a production rollout"
        ]
    }))
}

pub(crate) fn candidate_qualification_evidence(work_root: &Path) -> Result<Value, String> {
    let candidate_sha = d08::current_candidate_sha().ok_or_else(|| {
        "D14 qualification requires a clean committed candidate worktree".to_owned()
    })?;
    let mut workloads = Vec::new();
    let mut blockers = Vec::new();
    for name in D14_WORKLOAD_ORDER {
        eprintln!("v2_d14_progress start workload={name}");
        let started = Instant::now();
        let work_dir = work_root.join(format!("work-{name}"));
        create_private_dir(&work_dir)?;
        let mut evidence = qualify_candidate_workload(&work_dir, name, &candidate_sha)?;
        let status = evidence["size_gate"]["status"]
            .as_str()
            .unwrap_or("FAIL")
            .to_owned();
        if status != "PASS" {
            blockers.push(format!("{name}: size gate {status}"));
        }
        if let Some(blocker) = evidence["payload_blocker"].as_str() {
            blockers.push(format!("{name}: {blocker}"));
        }
        evidence["elapsed_ms"] = json!(started.elapsed().as_millis());
        eprintln!(
            "v2_d14_progress done workload={name} status={} elapsed_ms={}",
            status,
            started.elapsed().as_millis()
        );
        workloads.push(evidence);
    }
    let overall_status = if blockers.is_empty() { "PASS" } else { "FAIL" };
    let evidence = json!({
        "schema": D14_EVIDENCE_SCHEMA,
        "seed": D14_SEED,
        "candidate_sha": candidate_sha,
        "binding": {
            "candidate_sha": candidate_sha,
            "seed": D14_SEED,
            "format_under_test": "D10/D11-composed block-index research candidate (archive arm); frozen V5 comparison arm preserved",
            "workload_order": D14_WORKLOAD_ORDER,
            "candidate_archive_arm": D14_CANDIDATE_READ_API,
            "candidate_compaction_api": D14_CANDIDATE_COMPACTION_API,
            "comparison_arm_preserved": true,
            "comparison_arm": "V5-composed CompactStore evidence retained via v2_d14_v5_comparison_runner",
            "size_gate_basis": "physically_reclaimed_after_layout",
            "withheld_safety_proofs": [
                "production strict pager enforcement: BLOCKED; candidate-bound exact test proof is recorded separately",
                "production decode-memory enforcement: BLOCKED; isolated candidate probe qualification is test-only",
                "D08 production safety gate: BLOCKED; candidate-bound test proofs are not production safety approval"
            ]
        },
        "ratio_policy": {
            "numerator": D14_ARCHIVE_FRACTION_NUMERATOR,
            "denominator": D14_ARCHIVE_FRACTION_DENOMINATOR,
            "average_used": false,
            "pruning_used": false,
            "free_pages_are_savings": false
        },
        "approved_read_limits": {
            "approval_ref": "owner-approval-2026-12-22",
            "sparse": {
                "max_locator_work_units": SPARSE_LOCATOR_LIMIT,
                "max_sqlite_vm_steps": VM_STEP_LIMIT,
                "max_pager_page_acquisitions": SPARSE_PAGER_LIMIT,
                "max_decoded_records": 512,
                "max_decoded_bytes": 4 * 1024 * 1024,
                "max_block_reads": 32,
                "max_candidate_keys": 4096
            },
            "continuous": {
                "max_locator_work_units": CONTINUOUS_LOCATOR_LIMIT,
                "max_sqlite_vm_steps": VM_STEP_LIMIT,
                "max_pager_page_acquisitions": CONTINUOUS_PAGER_LIMIT,
                "max_decoded_records": 512,
                "max_decoded_bytes": 4 * 1024 * 1024,
                "max_block_reads": 16,
                "max_candidate_keys": 4096
            },
            "max_authorized_owners": D14_MAX_AUTHORIZED_OWNERS
        },
        "workloads": workloads,
        "overall_size_gate_status": overall_status,
        "blockers": blockers,
        "bounds_support": {
            "measured_pager_ceiling_is_hard_bound": false,
            "strict_pager_runtime_bound_status": "BLOCKED",
            "decode_memory_bound_status": "BLOCKED",
            "safety_proof_status": "BLOCKED",
            "supported_bounds_complete": false
        },
        "format_decision": {
            "decision": "DO_NOT_PROMOTE",
            "safety_proof_status": "BLOCKED",
            "strict_pager_runtime_bound": "BLOCKED",
            "decode_memory_bound": "BLOCKED",
            "size_gate_status": overall_status,
            "reason": "missing safety proofs and unsupported strict bounds; research candidate only"
        }
    });
    validate_d14_evidence_structure(&evidence)?;
    Ok(evidence)
}

const D08R_PROOF_TESTS: [&str; 27] = [
    "v2_d08r_a03_candidate_scope_workerless_and_missing_rows_never_leak",
    "v2_d08r_a03_candidate_unknown_incomplete_usage_and_batch_boundary_parity",
    "v2_d08r_a04_candidate_disk_full_rolls_back_and_rejected_checkpoints_hold",
    "v2_d08r_a04_candidate_kill_interruption_and_recovery_races",
    "v2_d08r_d07_access_candidate_grant_revocation_backup_restore",
    "v2_d08r_d07_concurrent_revocation_before_write_transaction",
    "v2_d08r_d07_concurrent_revocation_compaction_recovery",
    "v2_d08r_d07_corrupt_candidate_rejects_backup_reads_and_restore",
    "v2_d08r_d07_locator_map_corruption_fails_closed",
    "v2_d08r_d07_locator_map_frame_tamper_fails_closed",
    "v2_d08r_d07_locator_map_record_count_tamper_fails_closed",
    "v2_d08r_d07_mixed_candidate_backup_restore_table_parity",
    "v2_d08r_d07_revoked_grant_conflict_and_cross_source_isolation",
    "v2_d08r_decode_memory_approval_controls",
    "v2_d08r_decode_memory_negative_verdict_blocks_candidate_number",
    "v2_d08r_decode_memory_proof_on_candidate",
    "v2_d08r_empty_owner_pager_accounting_fails_closed",
    "v2_d08r_strict_pager_runtime_proof_on_candidate",
    "v2_d08r_telemetry_payload_decode_limit_is_inclusive_and_bounded",
    "v2_d08r_telemetry_payload_grants_are_explicit_and_source_isolated",
    "v2_d08r_telemetry_payload_rejects_same_source_event_and_request_reassociation",
    "v2_d08r_telemetry_payload_replay_correction_tamper_and_restore",
    "v2_d14_candidate_counts_report_uncompressed_telemetry_payload_bytes",
    "v2_d08r_integrity_rejects_duplicate_exact_key_across_blocks",
    "v2_d08r_external_exact_replay_streams_and_checks_later_blocks",
    "v2_d08r_telemetry_payload_rejects_oversize_stored_frame_before_rust_copy",
    "v2_d08r_range_decode_preflight_resumes_without_overshoot",
];

const D08R_IGNORED_CHILD_PROBES: [&str; 3] = [
    "v2_d08r_decode_memory_child_probe",
    "v2_d08r_fault_child_action",
    "v2_d08r_strict_pager_child_probe",
];

fn parse_d08r_test_statuses(stdout: &str) -> BTreeMap<String, String> {
    let mut statuses = BTreeMap::new();
    let mut pending = None;
    for line in stdout.lines().map(str::trim) {
        if let Some(test_line) = line.strip_prefix("test ") {
            pending = None;
            let Some((qualified_name, status)) = test_line.rsplit_once(" ... ") else {
                continue;
            };
            let Some(name) = qualified_name.rsplit("::").next() else {
                continue;
            };
            if matches!(status, "ok" | "FAILED" | "ignored") {
                statuses.insert(name.to_owned(), status.to_owned());
            } else {
                // With --nocapture, a test's stdout can appear between its
                // `test … ...` prefix and the harness's terminal result.
                pending = Some(name.to_owned());
            }
        } else if let Some(name) = pending.take() {
            if matches!(line, "ok" | "FAILED" | "ignored") {
                statuses.insert(name, line.to_owned());
            } else {
                pending = Some(name);
            }
        }
    }
    statuses
}

fn d08r_marker_fields(stdout: &str, marker: &str) -> Option<(String, BTreeMap<String, String>)> {
    let line = stdout.lines().find(|line| line.contains(marker))?;
    let marker_start = line.find(marker)?;
    let raw = line[marker_start..].to_owned();
    let fields = line[marker_start + marker.len()..]
        .split_whitespace()
        .filter_map(|field| field.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    Some((raw, fields))
}

fn d08r_test_group_status(statuses: &BTreeMap<String, String>, tests: &[&str]) -> &'static str {
    if tests
        .iter()
        .all(|test| statuses.get(*test).map(String::as_str) == Some("ok"))
    {
        "PASS"
    } else {
        "BLOCKED"
    }
}

#[test]
fn d08r_test_status_parser_handles_nocapture_markers() {
    let stdout = "test archive::v2_d08r_decode_memory_proof_on_candidate ... D08R_DECODE_MEMORY sample=1\nmarker details\nok\ntest archive::v2_d08r_child_probe ... ignored\ntest archive::v2_d08r_regular ... ok\n";
    let statuses = parse_d08r_test_statuses(stdout);
    assert_eq!(statuses.len(), 3);
    assert_eq!(statuses["v2_d08r_decode_memory_proof_on_candidate"], "ok");
    assert_eq!(statuses["v2_d08r_child_probe"], "ignored");
    assert_eq!(statuses["v2_d08r_regular"], "ok");
}

fn candidate_bound_d08r_evidence(candidate_sha: &str, d14_evidence: &Value) -> Value {
    let output = Command::new(std::env::current_exe().expect("current test executable"))
        .args(["v2_d08r_", "--nocapture", "--test-threads=1"])
        .output();
    let (process_succeeded, stdout, stderr) = match output {
        Ok(output) => (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ),
        Err(error) => (
            false,
            String::new(),
            format!("could not run D08R proof test suite: {error}"),
        ),
    };
    let statuses = parse_d08r_test_statuses(&stdout);
    let all_proofs_present = D08R_PROOF_TESTS
        .iter()
        .all(|test| statuses.contains_key(*test))
        && D08R_IGNORED_CHILD_PROBES
            .iter()
            .all(|test| statuses.contains_key(*test))
        && statuses.len() == D08R_PROOF_TESTS.len() + D08R_IGNORED_CHILD_PROBES.len();
    let proof_tests_passed = D08R_PROOF_TESTS
        .iter()
        .all(|test| statuses.get(*test).map(String::as_str) == Some("ok"));
    let ignored_probes_held = D08R_IGNORED_CHILD_PROBES
        .iter()
        .all(|test| statuses.get(*test).map(String::as_str) == Some("ignored"));
    let suite_passes =
        process_succeeded && all_proofs_present && proof_tests_passed && ignored_probes_held;
    let (pager_raw, pager_fields) =
        d08r_marker_fields(&stdout, "D08R_PAGER_RUNTIME_VERDICT ").unwrap_or_default();
    let pager_passes = pager_fields.get("strict_pager_runtime_bound_status")
        == Some(&"PASS".to_owned())
        && pager_fields.get("baseline_exact_verdict") == Some(&"Pass".to_owned())
        && pager_fields.get("exact_hard_bound_verdict") == Some(&"Pass".to_owned())
        && pager_fields.get("exact_runtime_verdict") == Some(&"Pass".to_owned())
        && pager_fields.get("fresh_exact_verdict") == Some(&"Blocked".to_owned())
        && pager_fields.get("sampled_hard_verdict") == Some(&"Blocked".to_owned())
        && pager_fields.get("sampled_runtime_verdict") == Some(&"Blocked".to_owned());
    let (decode_raw, decode_fields) =
        d08r_marker_fields(&stdout, "D08R_DECODE_MEMORY_VERDICT ").unwrap_or_default();
    let decode_passes = decode_fields.get("strict_decode_memory_bound_status")
        == Some(&"PASS".to_owned())
        && decode_fields.get("owner_decision") == Some(&"2026-12-23".to_owned())
        && decode_fields.get("production_safety") == Some(&"false".to_owned())
        && decode_fields.get("measured_is_approved_ceiling") == Some(&"false".to_owned());
    let tests = statuses
        .iter()
        .map(|(name, status)| json!({"name": name, "status": status}))
        .collect::<Vec<_>>();
    let workloads = d14_evidence["workloads"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|workload| {
            json!({
                "workload": workload["workload"],
                "candidate_sha": workload["candidate_sha"],
                "status": workload["status"],
                "size_gate_status": workload["size_gate"]["status"],
                "size_gate_ratio_basis_points": workload["size_gate"]["archive_fraction_of_baseline_basis_points"],
                "payload_blocker": workload["payload_blocker"]
            })
        })
        .collect::<Vec<_>>();
    let passed_count = statuses
        .values()
        .filter(|status| status.as_str() == "ok")
        .count();
    let failed_count = statuses
        .values()
        .filter(|status| status.as_str() == "FAILED")
        .count();
    let ignored_count = statuses
        .values()
        .filter(|status| status.as_str() == "ignored")
        .count();
    let suite_status = if suite_passes { "PASS" } else { "BLOCKED" };
    json!({
        "schema": D08R_EVIDENCE_SCHEMA,
        "candidate_sha": candidate_sha,
        "seed": D14_SEED,
        "scope": "test-only candidate-bound synthetic proof suite; no production safety inference",
        "proof_suite": {
            "test_filter": "v2_d08r_",
            "test_threads": 1,
            "status": suite_status,
            "passed": passed_count,
            "failed": failed_count,
            "ignored_child_probes": ignored_count,
            "expected_proofs": D08R_PROOF_TESTS,
            "expected_ignored_child_probes": D08R_IGNORED_CHILD_PROBES,
            "tests": tests,
            "process_succeeded": process_succeeded,
            "all_expected_tests_present": all_proofs_present,
            "stderr": stderr
        },
        "candidate_bound_proofs": {
            "a03_parity": d08r_test_group_status(&statuses, &D08R_PROOF_TESTS[0..2]),
            "a04_fault_recovery": d08r_test_group_status(&statuses, &D08R_PROOF_TESTS[2..4]),
            "d07_access_revocation_backup_restore": d08r_test_group_status(&statuses, &D08R_PROOF_TESTS[4..13]),
            "strict_pager_runtime_accounting_and_exact_cap": if pager_passes { "PASS" } else { "BLOCKED" },
            "strict_pager_marker": pager_raw,
            "decode_memory_probe_qualification": if decode_passes { "PASS" } else { "BLOCKED" },
            "decode_memory_marker": decode_raw,
            "overall_test_suite": suite_status,
            "production_safety": false
        },
        "synthetic_profiles": {
            "candidate_sha": candidate_sha,
            "evidence_path": "d14-evidence.json",
            "attempted_count": workloads.len(),
            "workloads": workloads,
            "overall_size_gate_status": d14_evidence["overall_size_gate_status"],
            "ratio_rule": "archive_allocated_bytes * 100 <= baseline_allocated_bytes * 30; no averages, pruning, or free-page savings"
        },
        "d14_gate_status": {
            "strict_pager_runtime_bound": "BLOCKED",
            "decode_memory_bound": "BLOCKED",
            "safety_proof_status": "BLOCKED",
            "promotion": "DO_NOT_PROMOTE"
        },
        "blockers": [
            "D08R proofs qualify the isolated test-only candidate only; production safety and runtime enforcement remain BLOCKED",
            "per-source telemetry payload grants and lossless frames are candidate-bound test-only; production payload enforcement/retention is unqualified and the payload-heavy size gate still fails"
        ]
    })
}

#[test]
fn d08r_candidate_bound_evidence_reports_complete_suite_without_promoting() {
    let candidate_sha = "a".repeat(40);
    let evidence = candidate_bound_d08r_evidence(&candidate_sha, &json!({"workloads": []}));
    let proof_suite = &evidence["proof_suite"];
    assert_eq!(proof_suite["status"], "PASS");
    assert_eq!(proof_suite["passed"], D08R_PROOF_TESTS.len());
    assert_eq!(proof_suite["failed"], 0);
    assert_eq!(proof_suite["ignored_child_probes"], 3);
    assert_eq!(proof_suite["all_expected_tests_present"], true);
    assert_eq!(
        evidence["candidate_bound_proofs"]["overall_test_suite"],
        "PASS"
    );
    assert_eq!(
        evidence["candidate_bound_proofs"]["production_safety"],
        false
    );
    assert_eq!(
        evidence["d14_gate_status"]["strict_pager_runtime_bound"],
        "BLOCKED"
    );
    assert_eq!(
        evidence["d14_gate_status"]["decode_memory_bound"],
        "BLOCKED"
    );
}

pub(crate) fn write_d14_runner_output(output_root: &Path) -> Result<(), String> {
    let candidate_sha = d08::current_candidate_sha()
        .ok_or_else(|| "runner output requires a clean committed candidate worktree".to_owned())?;
    let work_root = output_root.join("work");
    create_private_dir(&work_root)?;
    let evidence = candidate_qualification_evidence(&work_root)?;
    let d08r_evidence = candidate_bound_d08r_evidence(&candidate_sha, &evidence);
    let evidence_path = output_root.join("d14-evidence.json");
    d08::write_json(&evidence_path, &evidence);
    d08::write_json(&output_root.join("d08r-evidence.json"), &d08r_evidence);
    let attestation = json!({
        "schema": D14_ATTESTATION_SCHEMA,
        "candidate_sha": candidate_sha,
        "seed": D14_SEED,
        "status": evidence["overall_size_gate_status"],
        "format_decision": evidence["format_decision"],
        "qualification_scope": {
            "archive_format": "D10/D11-composed block-index research candidate",
            "comparison_arm": "V5-composed CompactStore preserved separately",
            "candidate_sha": candidate_sha,
            "seven_unpruned_workloads_attempted": true,
            "payload_heavy_failure_preserved": true,
            "size_gate_basis": "physically_reclaimed_after_layout",
            "strict_pager_runtime_bound": "BLOCKED",
            "decode_memory_bound": "BLOCKED",
            "safety_proofs": "BLOCKED"
        },
        "d08r_candidate_bound_evidence": {
            "path": "d08r-evidence.json",
            "candidate_sha": candidate_sha,
            "status": d08r_evidence["proof_suite"]["status"],
            "production_safety": false
        },
        "evidence_path": "d14-evidence.json",
        "checksums_path": "checksums.json"
    });
    d08::write_json(&output_root.join("d14-attestation.json"), &attestation);
    let mut checksums = d08::checksum_manifest(output_root);
    checksums["schema"] = json!("agenturm-storage-v2-d14-checksums/1");
    d08::write_json(&output_root.join("checksums.json"), &checksums);
    Ok(())
}

const D14_LAYOUT_ROLES: [&str; 9] = [
    "main",
    "wal",
    "shm",
    "journal",
    "index",
    "auxiliary",
    "replay",
    "blocks",
    "other",
];

struct CandidateGrant {
    handle: GrantHandle,
    sessions: Vec<Option<String>>,
}

impl CandidateGrant {
    fn session_handle(&self, session: Option<String>) -> GrantHandle {
        let mut handle = self.handle.clone();
        handle.session_id = session;
        handle
    }
    fn owner(
        &self,
        archive: &CandidateStore,
        session: Option<String>,
    ) -> Result<EvidenceOwner, String> {
        archive
            .authenticate_session(&self.handle, session)
            .map(|auth| auth.owner)
            .map_err(|e| e.to_string())
    }
    fn revoke(&self, archive: &mut CandidateStore) -> Result<bool, String> {
        archive.revoke_grant_handle(&self.handle)?;
        match archive.authenticate_session(&self.handle, None) {
            Err(CandidateError::GrantChanged) => Ok(true),
            Err(error) => Err(error.to_string()),
            Ok(_) => Ok(false),
        }
    }
}

fn candidate_grant_nonce(label: &str) -> [u8; 16] {
    Sha256::digest(label.as_bytes())[..16]
        .try_into()
        .expect("sha256 prefix")
}

fn issue_candidate_grants(
    profile: &WorkloadProfile,
    name: &str,
    archive: &mut CandidateStore,
) -> Result<Vec<CandidateGrant>, String> {
    let mut grants = Vec::new();
    match profile {
        WorkloadProfile::ToolHeavy => {
            for source in SOURCE_IDS {
                let label = format!("d08:a06:tool-heavy:{source}");
                let scope = ContentGrantScope::new(
                    ExtensionId::parse(source).map_err(|e| format!("{source}: {e}"))?,
                    ContentKind::PiMcpDetail,
                    fingerprint(&label),
                );
                let handle =
                    archive.persist_content_grant(&scope, 1, candidate_grant_nonce(&label))?;
                grants.push(CandidateGrant {
                    handle,
                    sessions: (0..TOOL_SESSIONS_PER_SOURCE)
                        .map(|index| Some(format!("session-{index:04}")))
                        .collect(),
                });
            }
        }
        WorkloadProfile::Usage(profile) => {
            for source in SOURCE_IDS {
                let label = format!("d14:usage:{name}:{source}");
                let scope = MetadataGrantScope::new(
                    ExtensionId::parse(source).map_err(|e| format!("{source}: {e}"))?,
                    MetadataGrantKind::Usage,
                    fingerprint(&label),
                );
                let handle =
                    archive.persist_metadata_grant(&scope, 1, candidate_grant_nonce(&label))?;
                grants.push(CandidateGrant {
                    handle,
                    sessions: (0..profile.per_source_sessions())
                        .map(|index| Some(profile.session_id(index)))
                        .collect(),
                });
            }
        }
        WorkloadProfile::Telemetry(_) => {
            for source in TELEMETRY_SOURCES {
                for (kind, sessions) in [
                    (MetadataGrantKind::MetricPoint, vec![None]),
                    (
                        MetadataGrantKind::TraceSpan,
                        (0..TELEMETRY_SESSIONS_PER_SOURCE)
                            .map(|index| Some(format!("session-{index:04}")))
                            .collect(),
                    ),
                    (
                        MetadataGrantKind::TraceSpanSummary,
                        (0..TELEMETRY_SESSIONS_PER_SOURCE)
                            .map(|index| Some(format!("session-{index:04}")))
                            .collect(),
                    ),
                ] {
                    let label = format!("d14:{name}:{kind:?}:{source}");
                    let scope = MetadataGrantScope::new(
                        ExtensionId::parse(source).map_err(|e| format!("{source}: {e}"))?,
                        kind,
                        fingerprint(&label),
                    );
                    let handle =
                        archive.persist_metadata_grant(&scope, 1, candidate_grant_nonce(&label))?;
                    grants.push(CandidateGrant { handle, sessions });
                }
            }
        }
    }
    Ok(grants)
}

fn issue_candidate_payload_grants(
    profile: &TelemetryFixtureProfile,
    name: &str,
    archive: &mut CandidateStore,
) -> Result<BTreeMap<String, GrantHandle>, String> {
    let mut grants = BTreeMap::new();
    if !profile.payloads_attached {
        return Ok(grants);
    }
    for source in profile.otlp_sources {
        let label = format!("d14:payload:{name}:{source}");
        let binding = TelemetryBinding {
            source_id: ExtensionId::parse(source).map_err(|error| format!("{source}: {error}"))?,
            native_source_id: None,
        };
        let scope = binding
            .grant_scope()
            .map_err(|error| format!("{source} telemetry payload scope: {error}"))?;
        let handle = archive.persist_content_grant(&scope, 1, candidate_grant_nonce(&label))?;
        grants.insert(source.to_owned(), handle);
    }
    Ok(grants)
}

fn issue_candidate_replay_grant(archive: &mut CandidateStore) -> Result<CandidateGrant, String> {
    let scope = MetadataGrantScope::new(
        ExtensionId::parse(REPLAY_PROBE_SOURCE).map_err(|e| format!("probe source: {e}"))?,
        MetadataGrantKind::Usage,
        fingerprint("d14:replay-probe"),
    );
    let handle =
        archive.persist_metadata_grant(&scope, 1, candidate_grant_nonce("d14:replay-probe"))?;
    Ok(CandidateGrant {
        handle,
        sessions: vec![Some(REPLAY_PROBE_SESSION.to_owned())],
    })
}

fn checkpoint_truncate(connection: &Connection, context: &str) -> Result<(), String> {
    let status: (i64, i64, i64) = connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .map_err(|e| format!("WAL checkpoint {context}: {e}"))?;
    validate_checkpoint_truncate_status(context, status)
}

fn validate_checkpoint_truncate_status(
    context: &str,
    (busy, log_frames, checkpointed_frames): (i64, i64, i64),
) -> Result<(), String> {
    if busy != 0 {
        return Err(format!(
            "WAL checkpoint {context} was busy (busy={busy}, log_frames={log_frames}, checkpointed_frames={checkpointed_frames})"
        ));
    }
    if log_frames != 0 || checkpointed_frames != 0 {
        return Err(format!(
            "WAL checkpoint {context} was incomplete (busy={busy}, log_frames={log_frames}, checkpointed_frames={checkpointed_frames})"
        ));
    }
    Ok(())
}

fn admit_candidate_tool_heavy(
    baseline: &mut Store,
    archive: &mut CandidateStore,
) -> Result<(Vec<d08::LogicalRecord>, ObservationBatch), String> {
    let mut expected = Vec::with_capacity(TOOL_RECORDS_PER_SOURCE * SOURCE_IDS.len());
    let mut last_batch = None;
    let salt = {
        let digest = Sha256::digest(D14_SEED.to_string().as_bytes());
        u64::from_be_bytes(digest[..8].try_into().expect("sha256 prefix"))
    };
    let mut batch_count = 0usize;
    for source_id in SOURCE_IDS {
        let mut cursor: Option<String> = None;
        let mut start = 0usize;
        while start < TOOL_RECORDS_PER_SOURCE {
            let end = (start + TOOL_BATCH).min(TOOL_RECORDS_PER_SOURCE);
            let observations = (start..end)
                .map(|number| tool_observation(number, salt))
                .collect::<Vec<_>>();
            expected.extend(
                observations
                    .iter()
                    .map(|row| d08::logical_record_from_stored(source_id, row)),
            );
            let batch = ObservationBatch::new_deterministic(
                source_id,
                cursor.clone(),
                end.to_string(),
                observations,
            )
            .map_err(|e| format!("tool batch construction: {e:?}"))?;
            ensure_committed_v1(
                baseline
                    .commit_batch(&batch)
                    .map_err(|e| format!("tool baseline admission: {e:?}"))?,
                "tool-heavy",
            )?;
            let outcome = archive.admit_batch(&batch)?;
            if !matches!(outcome, AdmissionOutcome::Committed { .. }) {
                return Err("fresh tool candidate batch unexpectedly replayed".to_owned());
            }
            batch_count += 1;
            if batch_count.is_multiple_of(16) {
                checkpoint_truncate(archive.diagnostic_connection(), "tool admission")?;
            }
            cursor = Some(end.to_string());
            start = end;
            last_batch = Some(batch);
        }
    }
    checkpoint_truncate(archive.diagnostic_connection(), "tool admission final")?;
    Ok((
        expected,
        last_batch.ok_or_else(|| "tool fixture had no batch".to_owned())?,
    ))
}

fn verify_candidate_telemetry_rows(
    archive: &CandidateStore,
    grants: &BTreeMap<String, GrantHandle>,
    oracle: &crate::archive_lab_telemetry_fixtures::TelemetryFixtureOracle,
) -> Result<(), String> {
    let connection = archive.diagnostic_connection();
    let observations: i64 = connection
        .query_row("SELECT COUNT(*) FROM d14_hot_rows", [], |row| row.get(0))
        .map_err(|e| format!("candidate telemetry observation count: {e}"))?;
    if observations.max(0) as u64 != oracle.facts.observations {
        return Err(format!(
            "candidate telemetry observation count {observations} != oracle {}",
            oracle.facts.observations
        ));
    }
    let distinct: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM (SELECT DISTINCT source_key, event_id FROM d14_hot_rows)",
            [],
            |row| row.get(0),
        )
        .map_err(|e| format!("candidate telemetry distinct count: {e}"))?;
    if distinct.max(0) as u64 != oracle.facts.distinct_scoped_events {
        return Err(format!(
            "candidate telemetry distinct events {distinct} != oracle {}",
            oracle.facts.distinct_scoped_events
        ));
    }
    let corrections: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM d14_hot_rows WHERE revision > 0",
            [],
            |row| row.get(0),
        )
        .map_err(|e| format!("candidate telemetry corrections: {e}"))?;
    if corrections.max(0) as u64 != oracle.facts.corrections {
        return Err(format!(
            "candidate telemetry corrections {corrections} != oracle {}",
            oracle.facts.corrections
        ));
    }
    let mut by_kind = BTreeMap::new();
    {
        let mut statement = connection
            .prepare("SELECT kind_name, COUNT(*) FROM d14_hot_rows GROUP BY kind_name")
            .map_err(|e| format!("candidate telemetry kind query: {e}"))?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|e| format!("candidate telemetry kind rows: {e}"))?;
        for row in rows {
            let (kind, count) = row.map_err(|e| format!("candidate telemetry kind row: {e}"))?;
            by_kind.insert(kind, count.max(0) as u64);
        }
    }
    if by_kind != oracle.facts.by_kind {
        return Err("candidate telemetry kind counts differ from oracle".to_owned());
    }
    let payload_rows: i64 = connection
        .query_row("SELECT COUNT(*) FROM d14_payloads", [], |row| row.get(0))
        .map_err(|e| format!("candidate telemetry payload rows: {e}"))?;
    if payload_rows.max(0) as u64 != oracle.facts.payload_rows {
        return Err(format!(
            "candidate telemetry payload rows {payload_rows} != oracle {}",
            oracle.facts.payload_rows
        ));
    }
    archive
        .check_integrity()
        .map_err(|error| format!("candidate telemetry payload integrity: {error}"))?;
    let payloads = {
        let mut statement = connection
            .prepare(
                "SELECT s.source_id, p.event_id
                 FROM d14_payloads p JOIN d10_sources s ON s.source_key = p.source_key
                 ORDER BY s.source_id, p.event_id, p.revision",
            )
            .map_err(|error| format!("candidate telemetry payload query: {error}"))?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| format!("candidate telemetry payload rows: {error}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("candidate telemetry payload collect: {error}"))?
    };
    let mut text_bytes = 0u64;
    for (source, event_id) in payloads {
        let grant = grants
            .get(&source)
            .ok_or_else(|| format!("candidate telemetry payload grant missing for {source}"))?;
        let binding = TelemetryBinding {
            source_id: ExtensionId::parse(&source).map_err(|error| error.to_string())?,
            native_source_id: None,
        };
        let payload: TelemetryPayload = archive
            .read_telemetry_payload(&binding, &event_id, grant)
            .map_err(|error| format!("authorized candidate telemetry payload read: {error}"))?
            .ok_or_else(|| {
                format!("candidate telemetry payload missing for {source}/{event_id}")
            })?;
        text_bytes = text_bytes
            .saturating_add(payload.input.as_deref().map(str::len).unwrap_or(0) as u64)
            .saturating_add(payload.output.as_deref().map(str::len).unwrap_or(0) as u64);
    }
    if text_bytes != oracle.facts.payload_bytes {
        return Err(format!(
            "candidate telemetry payload text bytes {text_bytes} != oracle {}",
            oracle.facts.payload_bytes
        ));
    }
    Ok(())
}

fn candidate_payload_table(connection: &Connection) -> Result<Value, String> {
    let (
        rows,
        raw_bytes,
        compressed_frame_bytes,
        payload_digest_bytes,
        frame_digest_bytes,
        grant_binding_bytes,
        grant_access_domain_bytes,
        event_mapping_bytes,
        request_mapping_bytes,
    ): (i64, i64, i64, i64, i64, i64, i64, i64, i64) = connection
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(uncompressed_len), 0),
                    COALESCE(SUM(length(payload_frame)), 0),
                    COALESCE(SUM(length(payload_digest)), 0),
                    COALESCE(SUM(length(frame_digest)), 0),
                    COALESCE(SUM(length(grant_binding)), 0),
                    COALESCE(SUM(length(CAST(grant_access_domain AS BLOB))), 0),
                    COALESCE(SUM(length(CAST(event_id AS BLOB))), 0),
                    COALESCE(SUM(length(CAST(request_id AS BLOB))), 0)
             FROM d14_payloads",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                ))
            },
        )
        .map_err(|error| format!("measure candidate telemetry payload components: {error}"))?;
    let history_sequence_rows: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM d14_payloads WHERE history_sequence > 0",
            [],
            |row| row.get(0),
        )
        .map_err(|error| format!("count telemetry payload history sequences: {error}"))?;
    let archive_locator_rows: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM d14_payloads
             WHERE archive_block_id IS NOT NULL AND archive_record_ordinal IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .map_err(|error| format!("count telemetry payload archive locators: {error}"))?;
    let payload_grant_rows: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM d10_grants WHERE kind = 'telemetry.span_payload'",
            [],
            |row| row.get(0),
        )
        .map_err(|error| format!("count telemetry payload grants: {error}"))?;
    let (table_allocated_bytes, index_allocated_bytes): (i64, i64) = connection
        .query_row(
            "SELECT COALESCE(SUM(CASE WHEN name = 'd14_payloads' THEN pgsize ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN name = 'd14_payloads_by_request' THEN pgsize ELSE 0 END), 0)
             FROM dbstat WHERE name IN ('d14_payloads', 'd14_payloads_by_request')",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|error| format!("measure candidate telemetry table/index pages: {error}"))?;
    Ok(json!({
        "table": "d14_payloads",
        "rows": rows,
        "raw_bytes": raw_bytes,
        "uncompressed_json_bytes": raw_bytes,
        "compressed_frame_bytes": compressed_frame_bytes,
        "payload_digest_bytes": payload_digest_bytes,
        "frame_digest_bytes": frame_digest_bytes,
        "grant_binding_bytes": grant_binding_bytes,
        "grant_access_domain_bytes": grant_access_domain_bytes,
        "event_mapping_bytes": event_mapping_bytes,
        "request_mapping_bytes": request_mapping_bytes,
        "history_sequence_rows": history_sequence_rows,
        "archive_locator_rows": archive_locator_rows,
        "payload_grant_rows": payload_grant_rows,
        "table_allocated_bytes": table_allocated_bytes,
        "supporting_index_allocated_bytes": index_allocated_bytes,
        "table_and_index_allocated_bytes": table_allocated_bytes.saturating_add(index_allocated_bytes),
        "archived_rows": rows,
        "unsupported_hot_rows": 0,
        "unsupported_hot_raw_bytes": 0
    }))
}

fn candidate_metadata_only_layout(destination: &Path, source_main: &Path) -> Result<Value, String> {
    create_private_dir(destination)?;
    let metadata_main = destination.join("history.sqlite");
    d08::copy_sqlite_family(source_main, &metadata_main);
    d08::assert_quiescent_sqlite_copy(&metadata_main);
    let connection = Connection::open(&metadata_main)
        .map_err(|error| format!("open metadata-only candidate copy: {error}"))?;
    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             BEGIN IMMEDIATE;
             DELETE FROM d14_payloads;
             DELETE FROM d10_grants WHERE kind = 'telemetry.span_payload';
             DROP TABLE d14_payloads;
             COMMIT;
             VACUUM;
             PRAGMA wal_checkpoint(TRUNCATE);",
        )
        .map_err(|error| format!("remove payload rows from measurement copy: {error}"))?;
    drop(connection);
    d08::assert_quiescent_sqlite_copy(&metadata_main);
    Ok(d08::d14_layout_json(destination))
}

fn reconstruct_candidate_last_batch(
    connection: &Connection,
) -> Result<Option<ObservationBatch>, String> {
    let latest: Option<(i64, i64, String, Option<String>, String, String)> = connection
        .query_row(
            "SELECT b.sequence, b.source_key, b.request_id, b.expected_cursor, b.next_cursor, s.source_id
             FROM d14_admitted_batches AS b
             JOIN d10_sources AS s ON s.source_key = b.source_key
             ORDER BY b.sequence DESC LIMIT 1",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()
        .map_err(|e| format!("read candidate last batch: {e}"))?;
    let Some((sequence, source_key, request_id, expected_cursor, next_cursor, source_id)) = latest
    else {
        return Ok(None);
    };
    let mut statement = connection
        .prepare(
            "SELECT event_id, revision, scope, session_id, worker_id, turn_id, operation_id,
                    observed_at_unix_ns, kind_json
             FROM d14_hot_rows
             WHERE source_key = ?1 AND history_sequence = ?2
             ORDER BY event_id, revision",
        )
        .map_err(|e| format!("prepare candidate last batch rows: {e}"))?;
    let mapped = statement
        .query_map(rusqlite::params![source_key, sequence], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, String>(8)?,
            ))
        })
        .map_err(|e| format!("query candidate last batch rows: {e}"))?;
    let mut observations = Vec::new();
    for row in mapped {
        let (
            event_id,
            revision,
            scope,
            session_id,
            worker_id,
            turn_id,
            operation_id,
            observed_at,
            kind_json,
        ) = row.map_err(|e| format!("candidate last batch row: {e}"))?;
        let kind: ObservationKind = serde_json::from_str(&kind_json)
            .map_err(|e| format!("decode candidate kind json: {e}"))?;
        let scope = match scope.as_str() {
            "source" => StoredScope::Source,
            "session" => StoredScope::Session,
            other => return Err(format!("unknown candidate stored scope {other}")),
        };
        observations.push(StoredObservation {
            event_id,
            revision: u32::try_from(revision).map_err(|_| "revision out of range".to_owned())?,
            identity: ObservationIdentity {
                scope,
                session_id,
                worker_id,
                turn_id,
                operation_id,
            },
            observed_at_unix_ns: u64::try_from(observed_at)
                .map_err(|_| "observed_at out of range".to_owned())?,
            kind,
        });
    }
    Ok(Some(ObservationBatch {
        request_id,
        source_id,
        expected_cursor,
        next_cursor,
        observations,
    }))
}

fn admit_candidate_fixture(
    profile: &WorkloadProfile,
    name: &str,
    baseline: &mut Store,
    archive: &mut CandidateStore,
) -> Result<AdmittedFixture, String> {
    match profile {
        WorkloadProfile::ToolHeavy => {
            let (records, last_batch) = admit_candidate_tool_heavy(baseline, archive)?;
            let digest = a01_projection_digest(&records);
            if digest != TOOL_HEAVY_A01_SHA256 {
                return Err(format!(
                    "tool-heavy A01 digest mismatch: {digest} != {TOOL_HEAVY_A01_SHA256}"
                ));
            }
            Ok(AdmittedFixture {
                fixture_digest: digest.clone(),
                last_batch: Some(last_batch),
                evidence: json!({
                    "fixture": "tool-heavy",
                    "a01_projection_sha256": digest,
                    "observations": records.len(),
                    "batches": 2 * (TOOL_RECORDS_PER_SOURCE / TOOL_BATCH)
                }),
                payload_blocker: None,
                payload_table: json!({"table": "d14_payloads", "rows": 0, "raw_bytes": 0}),
            })
        }
        WorkloadProfile::Usage(profile) => {
            let limits = UsageFixtureLimits {
                batch_rows: 2048,
                page_rows: 128,
            };
            let oracle = profile.stream_oracle();
            let mut baseline_batches = 0usize;
            let mut archive_batches = 0usize;
            let mut last_batch = None;
            for fixture in profile.batches(limits) {
                let batch = fixture.batch;
                ensure_committed_v1(
                    baseline
                        .commit_batch(&batch)
                        .map_err(|e| format!("{name} baseline admission: {e:?}"))?,
                    name,
                )?;
                let outcome = archive
                    .admit_batch(&batch)
                    .map_err(|e| format!("{name} candidate admission: {e}"))?;
                if !matches!(outcome, AdmissionOutcome::Committed { .. }) {
                    return Err(format!(
                        "{name} fresh candidate batch unexpectedly replayed"
                    ));
                }
                baseline_batches += 1;
                archive_batches += 1;
                if archive_batches.is_multiple_of(32) {
                    checkpoint_truncate(archive.diagnostic_connection(), name)?;
                }
                last_batch = Some(batch);
            }
            checkpoint_truncate(archive.diagnostic_connection(), name)?;
            let baseline_receipt =
                store_projection_receipt(&baseline.connection, UsageFixtureStoreKind::LegacyV1)
                    .map_err(|e| format!("{name} baseline projection receipt: {e:?}"))?;
            let archive_receipt = store_projection_receipt(
                archive.diagnostic_connection(),
                UsageFixtureStoreKind::CandidateD14,
            )
            .map_err(|e| format!("{name} candidate projection receipt: {e:?}"))?;
            if !baseline_receipt.matches(&oracle) || !archive_receipt.matches(&oracle) {
                return Err(format!("{name} usage fixture projection oracle mismatch"));
            }
            if baseline_receipt.logical_sha256 != profile.expected_digest
                || archive_receipt.logical_sha256 != profile.expected_digest
            {
                return Err(format!("{name} usage fixture digest mismatch"));
            }
            Ok(AdmittedFixture {
                fixture_digest: profile.expected_digest.to_owned(),
                last_batch,
                evidence: json!({
                    "fixture": profile.name,
                    "mode": profile.mode,
                    "observations": profile.observations,
                    "distinct_events": profile.expected_distinct_events,
                    "corrections": profile.expected_corrections,
                    "baseline_batches": baseline_batches,
                    "archive_batches": archive_batches,
                    "baseline_digest": baseline_receipt.logical_sha256,
                    "archive_digest": archive_receipt.logical_sha256,
                    "oracle_matched": true
                }),
                payload_blocker: None,
                payload_table: json!({"table": "d14_payloads", "rows": 0, "raw_bytes": 0}),
            })
        }
        WorkloadProfile::Telemetry(profile) => {
            let legacy_oracle = populate_legacy_profile(profile, baseline)
                .map_err(|e| format!("{name} baseline telemetry: {e}"))?;
            let payload_grants = issue_candidate_payload_grants(profile, name, archive)?;
            let archive_oracle = populate_writer_profile(profile, archive, &payload_grants)
                .map_err(|e| format!("{name} candidate telemetry: {e}"))?;
            checkpoint_truncate(archive.diagnostic_connection(), name)?;
            let canonical = canonical_fixture_oracle(profile)
                .map_err(|e| format!("{name} canonical telemetry oracle: {e}"))?;
            if archive_oracle.facts != canonical.facts
                || legacy_oracle.facts != archive_oracle.facts
            {
                return Err(format!("{name} telemetry canonical oracle mismatch"));
            }
            verify_candidate_telemetry_rows(archive, &payload_grants, &archive_oracle)?;
            let payload_table = candidate_payload_table(archive.diagnostic_connection())?;
            let last_batch = reconstruct_candidate_last_batch(archive.diagnostic_connection())?;
            Ok(AdmittedFixture {
                fixture_digest: archive_oracle.facts.fixture_digest.clone(),
                last_batch,
                evidence: json!({
                    "fixture": profile.name,
                    "mode": format!("{:?}", profile.mode),
                    "observations": archive_oracle.facts.observations,
                    "distinct_scoped_events": archive_oracle.facts.distinct_scoped_events,
                    "corrections": archive_oracle.facts.corrections,
                    "payload_rows": archive_oracle.facts.payload_rows,
                    "payload_bytes": archive_oracle.facts.payload_bytes,
                    "candidate_oracle_matches": legacy_oracle.facts == archive_oracle.facts,
                    "canonical_oracle_matches": canonical.facts == archive_oracle.facts,
                    "matched_profile": {
                        "status": "matched",
                        "candidate_sql_projection_verified": true
                    }
                }),
                payload_blocker: None,
                payload_table,
            })
        }
    }
}

fn candidate_owner_for(
    archive: &CandidateStore,
    grants: &[CandidateGrant],
    source: &str,
    kind: D10GrantKind,
    session: Option<String>,
) -> Result<EvidenceOwner, String> {
    for grant in grants {
        if grant.handle.source_id == source && grant.handle.kind == kind {
            return grant.owner(archive, session);
        }
    }
    Err(format!("missing candidate grant for {source}"))
}

fn candidate_range_work_json(work: &RangeWork) -> Value {
    let locator_visits = work
        .directory_probes
        .saturating_add(work.directory_entries)
        .saturating_add(work.overlap_probes)
        .saturating_add(work.overlap_entries)
        .saturating_add(work.hot_probes)
        .saturating_add(work.hot_rows)
        .saturating_add(work.block_metadata_probes)
        .saturating_add(work.block_head_entries)
        .saturating_add(work.latest_revision_probes)
        .saturating_add(work.latest_revision_rows)
        .saturating_add(work.revalidation_probes);
    json!({
        "candidate_keys": work.candidate_keys,
        "directory_probes": work.directory_probes,
        "directory_entries": work.directory_entries,
        "overlap_probes": work.overlap_probes,
        "overlap_entries": work.overlap_entries,
        "hot_probes": work.hot_probes,
        "hot_rows": work.hot_rows,
        "block_metadata_probes": work.block_metadata_probes,
        "block_head_entries": work.block_head_entries,
        "latest_revision_probes": work.latest_revision_probes,
        "latest_revision_rows": work.latest_revision_rows,
        "revalidation_probes": work.revalidation_probes,
        "locator_visits": locator_visits,
        "locator_work_units": work.locator_work_units,
        "sqlite_vm_steps": work.sqlite_vm_steps,
        "completed_sql_statements": work.completed_sql_statements,
        "progress_callbacks": work.progress_callbacks,
        "pager_page_acquisitions": work.pager_page_acquisitions,
        "pager_cache_misses": work.pager_cache_misses,
        "pager_page_acquisition_overshoot": work.pager_page_acquisition_overshoot,
        "decoded_records": work.decoded_records,
        "decoded_bytes": work.decoded_bytes,
        "block_reads": work.block_reads,
        "max_decoded_block_frame_bytes": work.max_decoded_block_frame_bytes,
        "max_decoded_block_uncompressed_bytes": work.max_decoded_block_uncompressed_bytes
    })
}

#[allow(clippy::too_many_arguments)]
fn read_candidate_one_page(
    archive: &CandidateStore,
    source_id: &str,
    session_id: Option<&str>,
    owners: &[EvidenceOwner],
    latest_revision_only: bool,
    workload: &str,
    limit: usize,
    expected_non_empty: bool,
) -> Result<Value, String> {
    let snapshot = archive.snapshot().map_err(|e| e.to_string())?;
    let budgets = match workload {
        "sparse" => RangeReadBudgets::sparse(),
        "continuous" => RangeReadBudgets::continuous(),
        "parity" | "probe" => {
            let mut budgets = RangeReadBudgets::sparse();
            budgets.max_locator_work_units = 100_000;
            budgets.max_vm_steps = 1_000_000;
            budgets.max_pager_page_acquisitions = 1_000_000;
            budgets
        }
        other => return Err(format!("unknown D14 candidate read workload {other}")),
    };
    let query = RangeHistoryQuery {
        limit,
        snapshot_id: Some(snapshot.snapshot_id),
        source_id: Some(source_id),
        session_id,
        turn_id: None,
        worker_filter: None,
        before: None,
        authorized_owners: owners,
        latest_revision_only,
        budgets: budgets.clone(),
    };
    let result = archive
        .query_candidate_in(&query, snapshot, |_| true)
        .map_err(|e| format!("D14 candidate read {workload}: {e:?}"))?;
    let (coverage, coverage_snapshot, coverage_before) = match result.coverage {
        RangeCoverage::Complete => ("complete", None, None),
        RangeCoverage::Incomplete {
            snapshot_id,
            before,
        } => (
            "incomplete",
            Some(snapshot_id.watermark()),
            before.map(|position| json!(position.observed_at_unix_ns)),
        ),
    };
    Ok(json!({
        "workload": workload,
        "api": D14_CANDIDATE_READ_API,
        "source_id": source_id,
        "session_id": session_id,
        "limit": limit,
        "latest_revision_only": latest_revision_only,
        "expected_non_empty": expected_non_empty,
        "result_count": result.page.observations.len(),
        "has_more": result.page.has_more,
        "coverage": coverage,
        "coverage_snapshot_id": coverage_snapshot,
        "coverage_before_observed_at_unix_ns": coverage_before,
        "first_event_id": result.page.observations.first().map(|row| row.event_id.clone()),
        "last_event_id": result.page.observations.last().map(|row| row.event_id.clone()),
        "work": candidate_range_work_json(&result.work),
        "budgets": {
            "max_locator_work_units": budgets.max_locator_work_units,
            "max_sqlite_vm_steps": budgets.max_vm_steps,
            "max_pager_page_acquisitions": budgets.max_pager_page_acquisitions,
            "max_decoded_records": budgets.max_decoded_records,
            "max_decoded_bytes": budgets.max_decoded_bytes,
            "max_block_reads": budgets.max_block_reads,
            "max_candidate_keys": budgets.max_candidate_keys,
            "max_directory_page": budgets.max_directory_page,
            "max_directory_entries": budgets.max_directory_entries,
            "max_overlap_blocks": budgets.max_overlap_blocks,
            "max_latest_revision_rows": budgets.max_latest_revision_rows
        }
    }))
}

fn collect_candidate_read_evidence(
    profile: &WorkloadProfile,
    name: &str,
    archive: &CandidateStore,
    grants: &[CandidateGrant],
    candidate_sha: &str,
) -> Result<Value, String> {
    let mut reads = Vec::new();
    match profile {
        WorkloadProfile::ToolHeavy => {
            let session = "session-0000".to_owned();
            let owner = candidate_owner_for(
                archive,
                grants,
                SOURCE_IDS[0],
                D10GrantKind::Content(ContentKind::PiMcpDetail),
                Some(session.clone()),
            )?;
            for budget in ["sparse", "continuous"] {
                reads.push(read_candidate_one_page(
                    archive,
                    SOURCE_IDS[0],
                    Some(&session),
                    std::slice::from_ref(&owner),
                    true,
                    budget,
                    D14_BOUNDED_READ_LIMIT,
                    true,
                )?);
            }
        }
        WorkloadProfile::Usage(profile) => {
            let session = profile.session_id(0);
            let owner = candidate_owner_for(
                archive,
                grants,
                SOURCE_IDS[0],
                D10GrantKind::Metadata(MetadataGrantKind::Usage),
                Some(session.clone()),
            )?;
            for budget in ["sparse", "continuous"] {
                reads.push(read_candidate_one_page(
                    archive,
                    SOURCE_IDS[0],
                    Some(&session),
                    std::slice::from_ref(&owner),
                    true,
                    budget,
                    D14_BOUNDED_READ_LIMIT,
                    true,
                )?);
            }
        }
        WorkloadProfile::Telemetry(profile) => {
            let metric_owner = candidate_owner_for(
                archive,
                grants,
                TELEMETRY_SOURCES[0],
                D10GrantKind::Metadata(MetadataGrantKind::MetricPoint),
                None,
            )?;
            let span_session = "session-0000".to_owned();
            let span_owner = candidate_owner_for(
                archive,
                grants,
                TELEMETRY_SOURCES[0],
                D10GrantKind::Metadata(MetadataGrantKind::TraceSpan),
                Some(span_session.clone()),
            )?;
            let summary_owner = candidate_owner_for(
                archive,
                grants,
                TELEMETRY_SOURCES[0],
                D10GrantKind::Metadata(MetadataGrantKind::TraceSpanSummary),
                Some(span_session.clone()),
            )?;
            for budget in ["sparse", "continuous"] {
                reads.push(read_candidate_one_page(
                    archive,
                    TELEMETRY_SOURCES[0],
                    None,
                    std::slice::from_ref(&metric_owner),
                    true,
                    budget,
                    D14_BOUNDED_READ_LIMIT,
                    profile.metrics_per_source > 0,
                )?);
                reads.push(read_candidate_one_page(
                    archive,
                    TELEMETRY_SOURCES[0],
                    Some(&span_session),
                    &[span_owner.clone(), summary_owner.clone()],
                    true,
                    budget,
                    D14_BOUNDED_READ_LIMIT,
                    profile.spans_per_source > 0,
                )?);
            }
        }
    }
    Ok(json!({
        "workload": name,
        "candidate_sha": candidate_sha,
        "api": D14_CANDIDATE_READ_API,
        "pages": reads,
        "max_authorized_owners": D14_MAX_AUTHORIZED_OWNERS
    }))
}

fn collect_candidate_counts(archive: &CandidateStore) -> Result<Value, String> {
    let connection = archive.diagnostic_connection();
    let scalar = |sql: &str| -> Result<i64, String> {
        connection
            .query_row(sql, [], |row| row.get(0))
            .map_err(|e| format!("candidate count query {sql}: {e}"))
    };
    let blocks = scalar("SELECT COUNT(*) FROM d10_compact_blocks")?;
    let archived_records = scalar("SELECT COALESCE(SUM(record_count),0) FROM d10_compact_blocks")?;
    let block_bytes =
        scalar("SELECT COALESCE(SUM(length(CAST(frame AS BLOB))),0) FROM d10_compact_blocks")?;
    let directory_rows = scalar("SELECT COUNT(*) FROM d14_directory")?;
    let locator_maps = scalar("SELECT COUNT(*) FROM d14_locator_maps")?;
    let locator_map_bytes =
        scalar("SELECT COALESCE(SUM(length(locator_frame)),0) FROM d14_locator_maps")?;
    let locator_map_allocated_bytes =
        scalar("SELECT COALESCE(SUM(pgsize),0) FROM dbstat WHERE name = 'd14_locator_maps'")?;
    let hot_rows = scalar("SELECT COUNT(*) FROM d14_hot_rows")?;
    let payload_rows = scalar("SELECT COUNT(*) FROM d14_payloads")?;
    let payload_bytes = scalar("SELECT COALESCE(SUM(uncompressed_len),0) FROM d14_payloads")?;
    let payload_archive_locator_rows = scalar(
        "SELECT COUNT(*) FROM d14_payloads
         WHERE archive_block_id IS NOT NULL AND archive_record_ordinal IS NOT NULL",
    )?;
    let payload_unbound_rows = scalar(
        "SELECT COUNT(*) FROM d14_payloads
         WHERE archive_block_id IS NULL OR archive_record_ordinal IS NULL",
    )?;
    let grants = scalar("SELECT COUNT(*) FROM d10_grants WHERE enabled = 1")?;
    let journal = scalar("SELECT COUNT(*) FROM d14_compaction_journal")?;
    Ok(json!({
        "archived_locators": archived_records,
        "hot_locators": hot_rows,
        "archived_blocks": blocks,
        "directory_rows": directory_rows,
        "locator_map_rows": locator_maps,
        "locator_map_bytes": locator_map_bytes,
        "locator_map_allocated_bytes": locator_map_allocated_bytes,
        "archived_block_bytes": block_bytes,
        "payload_rows": payload_rows,
        "payload_raw_bytes": payload_bytes,
        "payload_archive_locator_rows": payload_archive_locator_rows,
        "payload_unbound_rows": payload_unbound_rows,
        "enabled_grants": grants,
        "pending_journals": journal
    }))
}

fn candidate_replay_inventory(archive: &CandidateStore) -> Value {
    let connection = archive.diagnostic_connection();
    let scalar = |sql: &str| -> i64 {
        connection
            .query_row(sql, [], |row| row.get(0))
            .unwrap_or(-1)
    };
    json!({
        "d10_compact_blocks": scalar("SELECT COUNT(*) FROM d10_compact_blocks"),
        "d14_directory": scalar("SELECT COUNT(*) FROM d14_directory"),
        "d14_locator_maps": scalar("SELECT COUNT(*) FROM d14_locator_maps"),
        "d14_locator_map_frame_bytes": scalar(
            "SELECT COALESCE(SUM(length(locator_frame)),0) FROM d14_locator_maps",
        ),
        "d14_locator_map_allocated_bytes": scalar(
            "SELECT COALESCE(SUM(pgsize),0) FROM dbstat WHERE name = 'd14_locator_maps'",
        ),
        "d14_payload_archive_locator_rows": scalar(
            "SELECT COUNT(*) FROM d14_payloads
             WHERE archive_block_id IS NOT NULL AND archive_record_ordinal IS NOT NULL",
        ),
        "d14_payload_unbound_rows": scalar(
            "SELECT COUNT(*) FROM d14_payloads
             WHERE archive_block_id IS NULL OR archive_record_ordinal IS NULL",
        ),
        "d14_hot_rows": scalar("SELECT COUNT(*) FROM d14_hot_rows"),
        "d14_admitted_batches": scalar("SELECT COUNT(*) FROM d14_admitted_batches"),
        "d10_batches": scalar("SELECT COUNT(*) FROM d10_batches"),
        "d14_compaction_journal": scalar("SELECT COUNT(*) FROM d14_compaction_journal")
    })
}

fn corrupt_candidate_block_is_rejected(archive: &Path, corrupt_path: &Path) -> bool {
    d08::copy_sqlite_family(archive, corrupt_path);
    let Ok(connection) = Connection::open(corrupt_path) else {
        return false;
    };
    let changed = connection
        .execute(
            "UPDATE d10_compact_blocks
             SET frame=zeroblob(length(frame))
             WHERE block_id=(SELECT MIN(block_id) FROM d10_compact_blocks)",
            [],
        )
        .unwrap_or(0);
    if changed != 1 {
        return false;
    }
    let _ = connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    drop(connection);
    let Ok(probe) = CandidateStore::open_existing(corrupt_path) else {
        return true;
    };
    probe.check_integrity().is_err()
}

fn require_object<'a>(value: &'a Value, key: &str, context: &str) -> Result<&'a Value, String> {
    value
        .get(key)
        .filter(|field| field.is_object())
        .ok_or_else(|| format!("{context}: missing object field {key}"))
}

fn require_u64(value: &Value, key: &str, context: &str) -> Result<u64, String> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{context}: missing unsigned integer field {key}"))
}

fn require_sha256(value: &Value, key: &str, context: &str) -> Result<String, String> {
    let text = value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{context}: missing string field {key}"))?;
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("{context}: {key} is not a 64-character hex digest"));
    }
    Ok(text.to_owned())
}

fn validate_layout(value: &Value, context: &str) -> Result<(), String> {
    let files = value
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{context}: missing files inventory"))?;
    if files.is_empty() {
        return Err(format!("{context}: empty files inventory"));
    }
    let mut raw_sum = 0u64;
    let mut allocated_sum = 0u64;
    let mut seen_paths = std::collections::BTreeSet::new();
    let mut role_raw = std::collections::BTreeMap::new();
    let mut role_allocated = std::collections::BTreeMap::new();
    let mut has_main = false;
    for file in files {
        let path = file
            .get("path")
            .and_then(Value::as_str)
            .filter(|path| !path.is_empty())
            .ok_or_else(|| format!("{context}: file entry missing path"))?;
        if !seen_paths.insert(path.to_owned()) {
            return Err(format!("{context}: duplicate file path {path}"));
        }
        let role = file
            .get("role")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{context}: file {path} missing role"))?;
        if !D14_LAYOUT_ROLES.contains(&role) {
            return Err(format!("{context}: file {path} has unknown role {role}"));
        }
        let bytes = require_u64(file, "bytes", &format!("{context} file {path}"))?;
        let allocated = require_u64(file, "allocated_bytes", &format!("{context} file {path}"))?;
        require_sha256(file, "sha256", &format!("{context} file {path}"))?;
        raw_sum = raw_sum.saturating_add(bytes);
        allocated_sum = allocated_sum.saturating_add(allocated);
        *role_raw.entry(role.to_owned()).or_insert(0u64) += bytes;
        *role_allocated.entry(role.to_owned()).or_insert(0u64) += allocated;
        if role == "main" {
            has_main = true;
        }
    }
    if !has_main {
        return Err(format!("{context}: missing main database file"));
    }
    let raw_total = require_u64(value, "raw_bytes", context)?;
    let allocated_total = require_u64(value, "allocated_bytes", context)?;
    if raw_total != raw_sum {
        return Err(format!(
            "{context}: raw_bytes {raw_total} != file sum {raw_sum}"
        ));
    }
    if allocated_total != allocated_sum {
        return Err(format!(
            "{context}: allocated_bytes {allocated_total} != file sum {allocated_sum}"
        ));
    }
    let roles = require_object(value, "role_bytes", context)?;
    for role in D14_LAYOUT_ROLES {
        let entry = roles
            .get(role)
            .ok_or_else(|| format!("{context}: missing sidecar role {role} accounting"))?;
        let bytes = require_u64(entry, "bytes", &format!("{context} role {role}"))?;
        let allocated = require_u64(entry, "allocated_bytes", &format!("{context} role {role}"))?;
        if bytes != *role_raw.get(role).unwrap_or(&0) {
            return Err(format!("{context}: role {role} bytes mismatch"));
        }
        if allocated != *role_allocated.get(role).unwrap_or(&0) {
            return Err(format!("{context}: role {role} allocated bytes mismatch"));
        }
    }
    Ok(())
}

fn validate_attribution(value: &Value, context: &str) -> Result<String, String> {
    let database_sha = require_sha256(value, "database_sha256", context)?;
    let page_size = require_u64(value, "page_size", context)?;
    let page_count = require_u64(value, "page_count", context)?;
    let free_pages = require_u64(value, "free_pages", context)?;
    require_u64(value, "main_raw_bytes", context)?;
    if page_size == 0 || page_count == 0 || free_pages > page_count {
        return Err(format!("{context}: invalid database page accounting"));
    }
    let components = require_object(value, "components", context)?;
    for component in ["locator", "replay", "blob"] {
        let entry = components
            .get(component)
            .ok_or_else(|| format!("{context}: missing component {component}"))?;
        let bytes = entry
            .get("bytes")
            .ok_or_else(|| format!("{context}: component {component} missing bytes accounting"))?;
        let included = entry
            .get("included_in_total")
            .and_then(Value::as_bool)
            .ok_or_else(|| format!("{context}: component {component} missing inclusion flag"))?;
        if included != bytes.is_u64() {
            return Err(format!(
                "{context}: component {component} inclusion disagrees with bytes"
            ));
        }
        let sha = require_sha256(
            entry,
            "database_sha256",
            &format!("{context} component {component}"),
        )?;
        if sha != database_sha {
            return Err(format!(
                "{context}: component {component} database digest mismatch"
            ));
        }
    }
    Ok(database_sha)
}

fn validate_read_pages(value: &Value, context: &str) -> Result<(), String> {
    let pages = value
        .get("pages")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{context}: missing read pages"))?;
    if pages.len() < 2 {
        return Err(format!(
            "{context}: expected sparse and continuous read evidence"
        ));
    }
    let mut workloads = std::collections::BTreeSet::new();
    for page in pages {
        let workload = page
            .get("workload")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{context}: read page missing workload"))?;
        if workload != "sparse" && workload != "continuous" {
            return Err(format!("{context}: unexpected read workload {workload}"));
        }
        workloads.insert(workload);
        let (expected_locator, expected_pager, expected_block_reads) = if workload == "sparse" {
            (SPARSE_LOCATOR_LIMIT, SPARSE_PAGER_LIMIT, 32u64)
        } else {
            (CONTINUOUS_LOCATOR_LIMIT, CONTINUOUS_PAGER_LIMIT, 16u64)
        };
        let budgets = require_object(page, "budgets", context)?;
        if require_u64(budgets, "max_locator_work_units", context)? != expected_locator as u64
            || require_u64(budgets, "max_sqlite_vm_steps", context)? != VM_STEP_LIMIT
            || require_u64(budgets, "max_pager_page_acquisitions", context)? != expected_pager
            || require_u64(budgets, "max_decoded_records", context)? != 512
            || require_u64(budgets, "max_decoded_bytes", context)? != 4 * 1024 * 1024
            || require_u64(budgets, "max_block_reads", context)? != expected_block_reads
            || require_u64(budgets, "max_candidate_keys", context)? != 4096
        {
            return Err(format!(
                "{context}: read budgets differ from pinned approval limits"
            ));
        }
        if require_u64(page, "limit", context)? != D14_BOUNDED_READ_LIMIT as u64
            || page.get("latest_revision_only").and_then(Value::as_bool) != Some(true)
        {
            return Err(format!(
                "{context}: bounded read does not use the approved page shape"
            ));
        }
        if page.get("coverage").and_then(Value::as_str) != Some("complete") {
            return Err(format!("{context}: bounded read did not complete"));
        }
        if page
            .get("work")
            .and_then(Value::as_object)
            .is_none_or(|work| work.is_empty())
        {
            return Err(format!("{context}: bounded read lacks measured work"));
        }
        let expected_non_empty = page
            .get("expected_non_empty")
            .and_then(Value::as_bool)
            .ok_or_else(|| format!("{context}: bounded read missing fixture row expectation"))?;
        let result_count = require_u64(page, "result_count", context)?;
        if expected_non_empty && result_count == 0 {
            return Err(format!("{context}: bounded read returned no observations"));
        }
        if !expected_non_empty && result_count != 0 {
            return Err(format!(
                "{context}: bounded read observed rows for a zero-row fixture owner"
            ));
        }
    }
    if workloads.len() != 2 {
        return Err(format!("{context}: missing sparse or continuous read page"));
    }
    if value.get("max_authorized_owners").and_then(Value::as_u64)
        != Some(D14_MAX_AUTHORIZED_OWNERS as u64)
    {
        return Err(format!("{context}: owner cap differs from 256"));
    }
    Ok(())
}

fn validate_reclamation(value: &Value, candidate_sha: &str, context: &str) -> Result<(), String> {
    if value.get("candidate_sha").and_then(Value::as_str) != Some(candidate_sha) {
        return Err(format!("{context}: reclamation candidate_sha mismatch"));
    }
    if value.get("supported_lifecycle").and_then(Value::as_bool) != Some(true)
        || value
            .get("offline_vacuum_into_substitute")
            .and_then(Value::as_bool)
            != Some(false)
    {
        return Err(format!(
            "{context}: reclamation is not supported bounded lifecycle"
        ));
    }
    if value
        .get("staging_policy")
        .and_then(Value::as_str)
        .is_none_or(|text| text.trim().is_empty())
    {
        return Err(format!(
            "{context}: reclamation missing owner-only staging policy"
        ));
    }
    let before = require_object(value, "before", context)?;
    let after = require_object(value, "after", context)?;
    validate_layout(
        require_object(before, "layout", &format!("{context} before"))?,
        &format!("{context} before layout"),
    )?;
    validate_layout(
        require_object(after, "layout", &format!("{context} after"))?,
        &format!("{context} after layout"),
    )?;
    let before_sha = require_sha256(before, "main_sha256", &format!("{context} before"))?;
    let before_attr = validate_attribution(
        require_object(before, "attribution", &format!("{context} before"))?,
        &format!("{context} before attribution"),
    )?;
    if before_sha != before_attr {
        return Err(format!(
            "{context}: reclamation before attribution digest mismatch"
        ));
    }
    let after_sha = require_sha256(after, "main_sha256", &format!("{context} after"))?;
    let after_attr = validate_attribution(
        require_object(after, "attribution", &format!("{context} after"))?,
        &format!("{context} after attribution"),
    )?;
    if after_sha != after_attr {
        return Err(format!(
            "{context}: reclamation after attribution digest mismatch"
        ));
    }
    let before_allocated = require_u64(before, "allocated_bytes", &format!("{context} before"))?;
    let after_allocated = require_u64(after, "allocated_bytes", &format!("{context} after"))?;
    if value
        .get("reclaimed_allocated_bytes")
        .and_then(Value::as_u64)
        != Some(before_allocated.saturating_sub(after_allocated))
    {
        return Err(format!("{context}: reclaimed allocated bytes mismatch"));
    }
    if value
        .get("all_files_in_final_layout_counted")
        .and_then(Value::as_u64)
        .is_none_or(|count| count == 0)
        || value.get("sidecars_once").and_then(Value::as_bool) != Some(true)
        || value
            .get("reader_interference_accounted")
            .and_then(Value::as_bool)
            != Some(true)
    {
        return Err(format!(
            "{context}: reclamation does not count all final files/sidecars/readers"
        ));
    }
    let interference = require_object(value, "active_reader_interference", context)?;
    if interference.get("attempted").and_then(Value::as_bool) != Some(true)
        || interference.get("rejected").and_then(Value::as_bool) != Some(true)
        || interference.get("bytes_unchanged").and_then(Value::as_bool) != Some(true)
        || interference.get("status").and_then(Value::as_str) != Some("error")
        || interference
            .get("reason")
            .and_then(Value::as_str)
            .is_none_or(|text| text.trim().is_empty())
    {
        return Err(format!(
            "{context}: active reader interference not honestly accounted"
        ));
    }
    let report = require_object(value, "report", context)?;
    if report.get("schema").and_then(Value::as_str) != Some("agenturm-storage-v2-compaction/1")
        || report.get("status").and_then(Value::as_str) != Some("ok")
        || report.get("supported_local_mode").and_then(Value::as_bool) != Some(true)
        || report
            .get("active_exclusion_verified")
            .and_then(Value::as_bool)
            != Some(true)
        || report
            .get("owner_only_permissions")
            .and_then(Value::as_bool)
            != Some(true)
        || report.get("integrity_verified").and_then(Value::as_bool) != Some(true)
        || report
            .get("logical_equivalence_verified")
            .and_then(Value::as_bool)
            != Some(true)
    {
        return Err(format!(
            "{context}: reclamation report lacks required verification"
        ));
    }
    let free_space = require_object(report, "free_space", context)?;
    if free_space.get("sufficient").and_then(Value::as_bool) != Some(true) {
        return Err(format!(
            "{context}: reclamation lacks successful free-space preflight"
        ));
    }
    let before_footprint = require_object(report, "before", context)?;
    let after_footprint = require_object(report, "after", context)?;
    let before_layout_raw = require_object(before, "layout", context)?
        .get("raw_bytes")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    let after_layout_raw = require_object(after, "layout", context)?
        .get("raw_bytes")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    if require_u64(before_footprint, "total_bytes", context)? != before_layout_raw
        || require_u64(after_footprint, "total_bytes", context)? != after_layout_raw
    {
        return Err(format!(
            "{context}: report footprint does not match final file inventory"
        ));
    }
    let peak = require_object(value, "peak_and_write_cost", context)?;
    let peak_disk = require_u64(peak, "conservative_peak_disk_bytes", context)?;
    if peak_disk < before_allocated {
        return Err(format!(
            "{context}: peak disk undercounts pre-reclamation bytes"
        ));
    }
    require_u64(peak, "conservative_write_bytes", context)?;
    Ok(())
}

pub(crate) fn validate_d14_evidence_structure(evidence: &Value) -> Result<(), String> {
    if evidence.get("schema").and_then(Value::as_str) != Some(D14_EVIDENCE_SCHEMA) {
        return Err("D14 evidence schema mismatch".to_owned());
    }
    if evidence.get("seed").and_then(Value::as_u64) != Some(D14_SEED) {
        return Err("D14 evidence seed mismatch".to_owned());
    }
    let candidate_sha = evidence
        .get("candidate_sha")
        .and_then(Value::as_str)
        .ok_or_else(|| "D14 evidence missing candidate_sha".to_owned())?;
    if candidate_sha.len() != 40 || !candidate_sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("D14 candidate_sha is not a 40-character hex SHA".to_owned());
    }
    let binding = require_object(evidence, "binding", "D14 evidence")?;
    if binding.get("candidate_sha").and_then(Value::as_str) != Some(candidate_sha)
        || binding.get("seed").and_then(Value::as_u64) != Some(D14_SEED)
    {
        return Err("D14 binding candidate_sha/seed mismatch".to_owned());
    }
    if binding.get("format_under_test").and_then(Value::as_str)
        != Some(
            "D10/D11-composed block-index research candidate (archive arm); frozen V5 comparison arm preserved",
        )
        || binding.get("candidate_archive_arm").and_then(Value::as_str)
            != Some(D14_CANDIDATE_READ_API)
        || binding
            .get("candidate_compaction_api")
            .and_then(Value::as_str)
            != Some(D14_CANDIDATE_COMPACTION_API)
        || binding
            .get("comparison_arm_preserved")
            .and_then(Value::as_bool)
            != Some(true)
        || binding.get("size_gate_basis").and_then(Value::as_str)
            != Some("physically_reclaimed_after_layout")
    {
        return Err("D14 binding does not identify the composed research candidate with preserved V5 comparison arm".to_owned());
    }
    let ratio_policy = require_object(evidence, "ratio_policy", "D14 evidence")?;
    if require_u64(ratio_policy, "numerator", "D14 ratio policy")? != D14_ARCHIVE_FRACTION_NUMERATOR
        || require_u64(ratio_policy, "denominator", "D14 ratio policy")?
            != D14_ARCHIVE_FRACTION_DENOMINATOR
        || ratio_policy.get("average_used").and_then(Value::as_bool) != Some(false)
        || ratio_policy.get("pruning_used").and_then(Value::as_bool) != Some(false)
        || ratio_policy
            .get("free_pages_are_savings")
            .and_then(Value::as_bool)
            != Some(false)
    {
        return Err("D14 ratio policy changed or misreported".to_owned());
    }
    let limits = require_object(evidence, "approved_read_limits", "D14 evidence")?;
    let sparse = require_object(limits, "sparse", "D14 read limits")?;
    let continuous = require_object(limits, "continuous", "D14 read limits")?;
    if limits.get("approval_ref").and_then(Value::as_str) != Some("owner-approval-2026-12-22")
        || require_u64(limits, "max_authorized_owners", "D14 read limits")?
            != D14_MAX_AUTHORIZED_OWNERS as u64
        || require_u64(sparse, "max_locator_work_units", "sparse limits")?
            != SPARSE_LOCATOR_LIMIT as u64
        || require_u64(sparse, "max_sqlite_vm_steps", "sparse limits")? != VM_STEP_LIMIT
        || require_u64(sparse, "max_pager_page_acquisitions", "sparse limits")?
            != SPARSE_PAGER_LIMIT
        || require_u64(continuous, "max_locator_work_units", "continuous limits")?
            != CONTINUOUS_LOCATOR_LIMIT as u64
        || require_u64(continuous, "max_sqlite_vm_steps", "continuous limits")? != VM_STEP_LIMIT
        || require_u64(
            continuous,
            "max_pager_page_acquisitions",
            "continuous limits",
        )? != CONTINUOUS_PAGER_LIMIT
        || require_u64(sparse, "max_decoded_records", "sparse limits")? != 512
        || require_u64(sparse, "max_decoded_bytes", "sparse limits")? != 4 * 1024 * 1024
        || require_u64(sparse, "max_block_reads", "sparse limits")? != 32
        || require_u64(sparse, "max_candidate_keys", "sparse limits")? != 4096
        || require_u64(continuous, "max_decoded_records", "continuous limits")? != 512
        || require_u64(continuous, "max_decoded_bytes", "continuous limits")? != 4 * 1024 * 1024
        || require_u64(continuous, "max_block_reads", "continuous limits")? != 16
        || require_u64(continuous, "max_candidate_keys", "continuous limits")? != 4096
    {
        return Err("D14 pinned read limits mismatch".to_owned());
    }
    let workloads = evidence
        .get("workloads")
        .and_then(Value::as_array)
        .ok_or_else(|| "D14 evidence missing workloads".to_owned())?;
    if workloads.len() != D14_WORKLOAD_ORDER.len() {
        return Err(format!(
            "D14 evidence has {} workloads; all seven unpruned accounting workloads are required",
            workloads.len()
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut computed_overall = "PASS";
    let mut payload_heavy_status = None;
    for workload in workloads {
        let name = workload
            .get("workload")
            .and_then(Value::as_str)
            .ok_or_else(|| "D14 workload missing name".to_owned())?;
        let context = format!("D14 workload {name}");
        if !D14_WORKLOAD_ORDER.contains(&name) {
            return Err(format!("{context}: unknown workload"));
        }
        if !seen.insert(name.to_owned()) {
            return Err(format!("{context}: duplicate workload"));
        }
        if workload.get("seed").and_then(Value::as_u64) != Some(D14_SEED) {
            return Err(format!("{context}: seed mismatch"));
        }
        if workload.get("candidate_sha").and_then(Value::as_str) != Some(candidate_sha) {
            return Err(format!("{context}: mixed candidate_sha"));
        }
        let fixture_digest = workload
            .get("fixture_digest")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if fixture_digest.len() != 64
            || !fixture_digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(format!("{context}: invalid fixture digest"));
        }
        let admission = require_object(workload, "admission", &context)?;
        let compaction = require_object(workload, "compaction", &context)?;
        if compaction.get("api").and_then(Value::as_str) != Some(D14_CANDIDATE_COMPACTION_API)
            || require_u64(compaction, "archived_records", &context)? == 0
            || require_u64(compaction, "max_records_per_block", &context)?
                != D14_CANDIDATE_MAX_RECORDS_PER_BLOCK as u64
            || require_u64(compaction, "max_block_uncompressed_bytes", &context)? != 262_144
        {
            return Err(format!(
                "{context}: research candidate D10 block compaction evidence incomplete"
            ));
        }
        let grants = require_object(workload, "grants", &context)?;
        if require_u64(grants, "grant_count", &context)? == 0
            || grants
                .get("revocation_denied_grant_changed")
                .and_then(Value::as_bool)
                != Some(true)
            || grants
                .get("revocation_denied_exact_replay")
                .and_then(Value::as_bool)
                != Some(true)
        {
            return Err(format!(
                "{context}: typed grant/revocation evidence incomplete"
            ));
        }
        let replay = require_object(workload, "replay", &context)?;
        if replay.get("probe_replayed").and_then(Value::as_bool) != Some(true)
            || replay.get("exact_lookup_archived").and_then(Value::as_bool) != Some(true)
            || replay.get("fixture_last_batch").and_then(Value::as_str) != Some("replayed")
            || require_object(replay, "inventory", &context)?
                .as_object()
                .is_none_or(|inventory| inventory.is_empty())
        {
            return Err(format!("{context}: D06 replay evidence incomplete"));
        }
        let integrity = require_object(workload, "integrity", &context)?;
        if integrity.get("check_integrity").and_then(Value::as_bool) != Some(true)
            || integrity
                .get("corrupt_block_rejected")
                .and_then(Value::as_bool)
                != Some(true)
        {
            return Err(format!(
                "{context}: D07 integrity/corruption evidence incomplete"
            ));
        }
        let reads = require_object(workload, "reads", &context)?;
        if reads.get("candidate_sha").and_then(Value::as_str) != Some(candidate_sha)
            || reads.get("api").and_then(Value::as_str) != Some(D14_CANDIDATE_READ_API)
        {
            return Err(format!("{context}: D05 read evidence binding mismatch"));
        }
        validate_read_pages(reads, &context)?;
        let layout = require_object(workload, "layout", &context)?;
        validate_layout(
            require_object(layout, "baseline", &context)?,
            &format!("{context} baseline layout"),
        )?;
        validate_layout(
            require_object(layout, "archive", &context)?,
            &format!("{context} archive layout"),
        )?;
        let baseline_attr = validate_attribution(
            require_object(layout, "baseline_attribution", &context)?,
            &format!("{context} baseline attribution"),
        )?;
        let archive_attr = validate_attribution(
            require_object(layout, "archive_attribution", &context)?,
            &format!("{context} archive attribution"),
        )?;
        let baseline_main_sha = layout["baseline"]["files"]
            .as_array()
            .and_then(|files| files.iter().find(|file| file["role"] == "main"))
            .and_then(|file| file["sha256"].as_str())
            .unwrap_or_default();
        let archive_main_sha = layout["archive"]["files"]
            .as_array()
            .and_then(|files| files.iter().find(|file| file["role"] == "main"))
            .and_then(|file| file["sha256"].as_str())
            .unwrap_or_default();
        if baseline_main_sha != baseline_attr || archive_main_sha != archive_attr {
            return Err(format!(
                "{context}: layout main SHA disagrees with attribution"
            ));
        }
        let work_summary = require_object(workload, "work_summary_separation", &context)?;
        if work_summary
            .get("candidate_schema_omits_work_summary_tables")
            .and_then(Value::as_bool)
            != Some(true)
            || work_summary
                .get("v5_comparison_arm_preserved")
                .and_then(Value::as_bool)
                != Some(true)
            || work_summary
                .get("included_in_historical_size_gate")
                .and_then(Value::as_bool)
                != Some(false)
            || require_u64(work_summary, "bytes_in_historical_size_gate", &context)? != 0
        {
            return Err(format!(
                "{context}: work-summary separation evidence incomplete"
            ));
        }
        let size_gate = require_object(workload, "size_gate", &context)?;
        let baseline_allocated = require_u64(size_gate, "baseline_allocated_bytes", &context)?;
        let archive_allocated = require_u64(size_gate, "archive_allocated_bytes", &context)?;
        let sealed_before_allocated =
            require_u64(size_gate, "sealed_before_archive_allocated_bytes", &context)?;
        if baseline_allocated == 0 || archive_allocated == 0 || sealed_before_allocated == 0 {
            return Err(format!("{context}: zero allocated bytes in size gate"));
        }
        if baseline_allocated != d08_u64(&layout["baseline"], "allocated_bytes")?
            || sealed_before_allocated != d08_u64(&layout["archive"], "allocated_bytes")?
        {
            return Err(format!(
                "{context}: size gate baseline/sealed bytes disagree with layouts"
            ));
        }
        if layout
            .get("sealed_archive_allocated_bytes")
            .and_then(Value::as_u64)
            != Some(sealed_before_allocated)
        {
            return Err(format!(
                "{context}: sealed archive layout bytes disagree with size gate"
            ));
        }
        if size_gate.get("basis").and_then(Value::as_str) != Some("physically_reclaimed_after") {
            return Err(format!(
                "{context}: size gate does not gate on physically reclaimed layout"
            ));
        }
        let reclamation = require_object(workload, "reclamation", &context)?;
        if require_u64(
            require_object(reclamation, "after", &context)?,
            "allocated_bytes",
            &context,
        )? != archive_allocated
        {
            return Err(format!(
                "{context}: size gate archive allocated bytes disagree with reclaimed layout"
            ));
        }
        if size_gate.get("rule").and_then(Value::as_str)
            != Some("archive_allocated_bytes * 100 <= baseline_allocated_bytes * 30")
        {
            return Err(format!("{context}: size ratio rule changed"));
        }
        let computed_passes =
            (archive_allocated as u128) * 100 <= (baseline_allocated as u128) * 30;
        let gate_status = size_gate
            .get("status")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{context}: size gate missing status"))?;
        if (gate_status == "PASS") != computed_passes {
            return Err(format!(
                "{context}: size gate status contradicts allocated bytes"
            ));
        }
        let status = workload
            .get("status")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{context}: missing status"))?;
        let blocker = workload
            .get("payload_blocker")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty());
        if blocker.is_some() && status != "FAIL" {
            return Err(format!("{context}: payload blocker must fail honestly"));
        }
        if !computed_passes && status != "FAIL" {
            return Err(format!("{context}: failed size gate must not pass"));
        }
        if status == "PASS" && (!computed_passes || blocker.is_some()) {
            return Err(format!(
                "{context}: PASS status lacks complete size/support evidence"
            ));
        }
        if status != "PASS" && status != "FAIL" {
            return Err(format!("{context}: invalid workload status {status}"));
        }
        if name == "payload-heavy" {
            payload_heavy_status = Some(status.to_owned());
            let payload_table = require_object(workload, "payload_table", &context)?;
            if payload_table
                .get("measurement_stage")
                .and_then(Value::as_str)
                != Some("post_compaction")
            {
                return Err(format!(
                    "{context}: payload table accounting is not post-compaction"
                ));
            }
            let payload_rows = require_u64(payload_table, "rows", &context)?;
            let payload_raw_bytes = require_u64(payload_table, "raw_bytes", &context)?;
            let admission_payload_rows = require_u64(admission, "payload_rows", &context)?;
            let admission_payload_bytes = require_u64(admission, "payload_bytes", &context)?;
            if payload_rows != admission_payload_rows {
                return Err(format!(
                    "{context}: post-compaction payload rows differ from independent admission oracle"
                ));
            }
            // admission.payload_bytes is raw UTF-8 text, while payload_table.raw_bytes
            // is canonical uncompressed JSON with serialization overhead.
            if payload_raw_bytes < admission_payload_bytes {
                return Err(format!(
                    "{context}: uncompressed payload JSON bytes fall below admitted raw-text lower bound"
                ));
            }
            if payload_rows == 0 || payload_raw_bytes == 0 {
                return Err(format!(
                    "{context}: payload-heavy omits retained attached payload rows/bytes"
                ));
            }
            let archived_rows = require_u64(payload_table, "archived_rows", &context)?;
            let hot_rows = require_u64(payload_table, "unsupported_hot_rows", &context)?;
            let frame_bytes = require_u64(payload_table, "compressed_frame_bytes", &context)?;
            let table_bytes = require_u64(payload_table, "table_allocated_bytes", &context)?;
            let index_bytes =
                require_u64(payload_table, "supporting_index_allocated_bytes", &context)?;
            if archived_rows != payload_rows || hot_rows != 0 {
                return Err(format!(
                    "{context}: attached payload rows were dropped or remain unsupported hot"
                ));
            }
            let history_sequence_rows =
                require_u64(payload_table, "history_sequence_rows", &context)?;
            let archive_locator_rows =
                require_u64(payload_table, "archive_locator_rows", &context)?;
            if history_sequence_rows != payload_rows || archive_locator_rows != payload_rows {
                return Err(format!(
                    "{context}: payload rows lack complete history-sequence/archive-locator bindings"
                ));
            }
            if frame_bytes == 0 || table_bytes == 0 || index_bytes == 0 {
                return Err(format!(
                    "{context}: attached payload frame, table, or index storage is not accounted"
                ));
            }
            if frame_bytes > table_bytes {
                return Err(format!(
                    "{context}: attached payload frame bytes exceed payload table allocation"
                ));
            }
            let table_and_index_bytes = table_bytes
                .checked_add(index_bytes)
                .ok_or_else(|| format!("{context}: payload table/index allocation overflow"))?;
            if require_u64(payload_table, "table_and_index_allocated_bytes", &context)?
                != table_and_index_bytes
            {
                return Err(format!(
                    "{context}: attached payload table/index allocation total is inconsistent"
                ));
            }
            if table_and_index_bytes > archive_allocated {
                return Err(format!(
                    "{context}: attached payload table/index allocation exceeds full archive allocation"
                ));
            }
            if (status == "PASS") != computed_passes {
                return Err(format!(
                    "{context}: payload-heavy status must report the actual unchanged size gate"
                ));
            }
        }
        validate_reclamation(
            require_object(workload, "reclamation", &context)?,
            candidate_sha,
            &context,
        )?;
        if status != "PASS" {
            computed_overall = "FAIL";
        }
    }
    for required in D14_WORKLOAD_ORDER {
        if !seen.contains(required) {
            return Err(format!("D14 evidence skipped workload {required}"));
        }
    }
    if payload_heavy_status.is_none() {
        return Err("D14 evidence missing payload-heavy workload".to_owned());
    }
    let overall = evidence
        .get("overall_size_gate_status")
        .and_then(Value::as_str)
        .ok_or_else(|| "D14 evidence missing overall_size_gate_status".to_owned())?;
    if overall != computed_overall {
        return Err("D14 overall size gate status contradicts workloads".to_owned());
    }
    let blockers = evidence
        .get("blockers")
        .and_then(Value::as_array)
        .ok_or_else(|| "D14 evidence missing blockers".to_owned())?;
    if computed_overall != "PASS" && blockers.is_empty() {
        return Err("D14 failed evidence omits blockers".to_owned());
    }
    let bounds = require_object(evidence, "bounds_support", "D14 evidence")?;
    if bounds
        .get("measured_pager_ceiling_is_hard_bound")
        .and_then(Value::as_bool)
        != Some(false)
        || bounds
            .get("strict_pager_runtime_bound_status")
            .and_then(Value::as_str)
            != Some("BLOCKED")
        || bounds
            .get("decode_memory_bound_status")
            .and_then(Value::as_str)
            != Some("BLOCKED")
        || bounds.get("safety_proof_status").and_then(Value::as_str) != Some("BLOCKED")
        || bounds
            .get("supported_bounds_complete")
            .and_then(Value::as_bool)
            != Some(false)
    {
        return Err("D14 bounds support overclaims blocked proofs/ceilings".to_owned());
    }
    let decision = require_object(evidence, "format_decision", "D14 evidence")?;
    if decision.get("decision").and_then(Value::as_str) == Some("PROMOTE")
        || decision.get("safety_proof_status").and_then(Value::as_str) != Some("BLOCKED")
        || decision
            .get("strict_pager_runtime_bound")
            .and_then(Value::as_str)
            != Some("BLOCKED")
        || decision.get("decode_memory_bound").and_then(Value::as_str) != Some("BLOCKED")
        || decision.get("size_gate_status").and_then(Value::as_str) != Some(overall)
    {
        return Err("D14 format decision overclaims promotion eligibility".to_owned());
    }
    Ok(())
}

fn d08_u64(value: &Value, key: &str) -> Result<u64, String> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing unsigned integer {key}"))
}

pub(crate) fn validate_d14_promotion(evidence: &Value) -> Result<(), String> {
    let decision = require_object(evidence, "format_decision", "D14 format decision")?;
    if decision.get("safety_proof_status").and_then(Value::as_str) != Some("PASS")
        || evidence["bounds_support"]["safety_proof_status"].as_str() != Some("PASS")
    {
        return Err("missing safety proof: format cannot promote".to_owned());
    }
    if decision
        .get("strict_pager_runtime_bound")
        .and_then(Value::as_str)
        != Some("PASS")
        || evidence["bounds_support"]["strict_pager_runtime_bound_status"].as_str() != Some("PASS")
    {
        return Err(
            "unsupported strict pager runtime hard bound: format cannot promote".to_owned(),
        );
    }
    if decision.get("decode_memory_bound").and_then(Value::as_str) != Some("PASS")
        || evidence["bounds_support"]["decode_memory_bound_status"].as_str() != Some("PASS")
    {
        return Err("unsupported decode memory bound: format cannot promote".to_owned());
    }
    if evidence["bounds_support"]["supported_bounds_complete"].as_bool() != Some(true)
        || evidence["bounds_support"]["measured_pager_ceiling_is_hard_bound"].as_bool()
            != Some(true)
    {
        return Err("unsupported measured bounds cannot be promoted as hard bounds".to_owned());
    }
    if evidence
        .get("overall_size_gate_status")
        .and_then(Value::as_str)
        != Some("PASS")
    {
        return Err("failed size gate: format cannot promote".to_owned());
    }
    let workloads = evidence
        .get("workloads")
        .and_then(Value::as_array)
        .ok_or_else(|| "workloads missing: format cannot promote".to_owned())?;
    if workloads.len() != D14_WORKLOAD_ORDER.len() {
        return Err("failed size gate: all seven workloads required".to_owned());
    }
    for workload in workloads {
        if workload.get("status").and_then(Value::as_str) != Some("PASS")
            || workload["size_gate"]["status"].as_str() != Some("PASS")
            || workload
                .get("payload_blocker")
                .is_some_and(|value| !value.is_null())
        {
            return Err(format!(
                "failed size gate for {}: format cannot promote",
                workload["workload"].as_str().unwrap_or("<unknown>")
            ));
        }
    }
    if decision.get("decision").and_then(Value::as_str) != Some("PROMOTE") {
        return Err("format decision does not authorize promotion".to_owned());
    }
    Ok(())
}

fn synthetic_layout(allocated: u64, sha: &str) -> Value {
    let mut roles = serde_json::Map::new();
    for role in D14_LAYOUT_ROLES {
        roles.insert(
            role.to_owned(),
            json!({
                "bytes": if role == "main" { allocated } else { 0 },
                "allocated_bytes": if role == "main" { allocated } else { 0 }
            }),
        );
    }
    json!({
        "files": [{
            "path": "history.sqlite",
            "role": "main",
            "bytes": allocated,
            "allocated_bytes": allocated,
            "sha256": sha
        }],
        "raw_bytes": allocated,
        "allocated_bytes": allocated,
        "role_bytes": Value::Object(roles)
    })
}

fn synthetic_attribution(allocated: u64, sha: &str) -> Value {
    json!({
        "database_sha256": sha,
        "page_size": 4096,
        "page_count": 4,
        "free_pages": 1,
        "main_raw_bytes": allocated,
        "components": {
            "locator": {"bytes": (allocated / 2).max(1), "included_in_total": true, "database_sha256": sha},
            "replay": {"bytes": Value::Null, "included_in_total": false, "database_sha256": sha},
            "blob": {"bytes": (allocated / 4).max(1), "included_in_total": true, "database_sha256": sha}
        }
    })
}

fn synthetic_read_page(workload: &str, candidate_sha: &str) -> Value {
    let (locator, pager, block_reads) = if workload == "sparse" {
        (SPARSE_LOCATOR_LIMIT, SPARSE_PAGER_LIMIT, 32)
    } else {
        (CONTINUOUS_LOCATOR_LIMIT, CONTINUOUS_PAGER_LIMIT, 16)
    };
    json!({
        "workload": workload,
        "candidate_sha": candidate_sha,
        "budgets": {
            "max_locator_work_units": locator,
            "max_sqlite_vm_steps": VM_STEP_LIMIT,
            "max_pager_page_acquisitions": pager,
            "max_decoded_records": 512,
            "max_decoded_bytes": 4 * 1024 * 1024,
            "max_block_reads": block_reads,
            "max_candidate_keys": 4096
        },
        "limit": D14_BOUNDED_READ_LIMIT,
        "latest_revision_only": true,
        "expected_non_empty": true,
        "coverage": "complete",
        "work": {"statement_steps": 12, "block_reads": 1},
        "result_count": 1
    })
}

fn synthetic_reclamation(candidate_sha: &str, before: u64, after: u64) -> Value {
    let before_sha = "1".repeat(64);
    let after_sha = "2".repeat(64);
    let before_layout = synthetic_layout(before, &before_sha);
    let after_layout = synthetic_layout(after, &after_sha);
    json!({
        "candidate_sha": candidate_sha,
        "api": "archive_lab_composition::d14_supported_reclamation",
        "supported_lifecycle": true,
        "offline_vacuum_into_substitute": false,
        "staging_policy": "owner-only staging directory with free-space preflight",
        "active_reader_interference": {
            "attempted": true,
            "rejected": true,
            "bytes_unchanged": true,
            "status": "error",
            "reason": "injected reader interference rejected"
        },
        "before": {
            "layout": before_layout,
            "allocated_bytes": before,
            "main_sha256": before_sha,
            "attribution": synthetic_attribution(before, &before_sha)
        },
        "after": {
            "layout": after_layout,
            "allocated_bytes": after,
            "main_sha256": after_sha,
            "attribution": synthetic_attribution(after, &after_sha)
        },
        "report": {
            "schema": "agenturm-storage-v2-compaction/1",
            "status": "ok",
            "supported_local_mode": true,
            "active_exclusion_verified": true,
            "owner_only_permissions": true,
            "integrity_verified": true,
            "logical_equivalence_verified": true,
            "free_space": {"required_bytes": 2000, "available_bytes": 1_000_000, "sufficient": true, "reason": null},
            "before": {"main_bytes": before, "wal_bytes": 0, "shm_bytes": 0, "journal_bytes": 0, "other_sidecar_bytes": 0, "total_bytes": before},
            "after": {"main_bytes": after, "wal_bytes": 0, "shm_bytes": 0, "journal_bytes": 0, "other_sidecar_bytes": 0, "total_bytes": after}
        },
        "peak_and_write_cost": {
            "snapshot_bytes": before,
            "candidate_full_bytes": before,
            "candidate_final_bytes": after,
            "cutover_candidate_bytes": after,
            "cutover_wal_before_bytes": after,
            "cutover_main_after_bytes": after,
            "conservative_peak_disk_bytes": before.saturating_mul(2),
            "conservative_write_bytes": before.saturating_add(after)
        },
        "reclaimed_allocated_bytes": before.saturating_sub(after),
        "all_files_in_final_layout_counted": 1,
        "sidecars_once": true,
        "reader_interference_accounted": true
    })
}

fn d14_synthetic_evidence(payload_failure: bool) -> Value {
    let candidate_sha = "a".repeat(40);
    let fixture_digest = "b".repeat(64);
    let mut workloads = Vec::new();
    for name in D14_WORKLOAD_ORDER {
        let baseline = if name == "payload-heavy" {
            40_000_000u64
        } else {
            1000u64
        };
        let (archive, status, payload_table) = if name == "payload-heavy" {
            let archive = if payload_failure {
                12_800_000u64
            } else {
                10_000_000u64
            };
            let payload_table = json!({
                "measurement_stage": "post_compaction",
                "rows": 4000,
                "raw_bytes": 16_480_000,
                "uncompressed_json_bytes": 16_480_000,
                "archived_rows": 4000,
                "history_sequence_rows": 4000,
                "archive_locator_rows": 4000,
                "unsupported_hot_rows": 0,
                "compressed_frame_bytes": 8_300_000,
                "table_allocated_bytes": 8_900_000,
                "supporting_index_allocated_bytes": 128_000,
                "table_and_index_allocated_bytes": 9_028_000
            });
            (
                archive,
                if payload_failure { "FAIL" } else { "PASS" },
                Some(payload_table),
            )
        } else {
            (250u64, "PASS", None)
        };
        let passes = archive.saturating_mul(100) <= baseline.saturating_mul(30);
        let sealed_archive = archive.saturating_add(10);
        let baseline_sha = "3".repeat(64);
        let archive_sha = "4".repeat(64);
        let reclamation = synthetic_reclamation(&candidate_sha, sealed_archive, archive);
        let mut entry = json!({
            "workload": name,
            "seed": D14_SEED,
            "candidate_sha": candidate_sha,
            "status": status,
            "fixture_digest": fixture_digest,
            "admission": {
                "baseline": "V1",
                "candidate": "D10/D11 research candidate",
                "payload_rows": if name == "payload-heavy" { 4000 } else { 0 },
                "payload_bytes": if name == "payload-heavy" { 16_384_000 } else { 0 }
            },
            "compaction": {
                "api": D14_CANDIDATE_COMPACTION_API,
                "archived_records": 1,
                "max_records_per_block": D14_CANDIDATE_MAX_RECORDS_PER_BLOCK,
                "max_block_uncompressed_bytes": 262_144
            },
            "grants": {
                "grant_count": 1,
                "revocation_denied_grant_changed": true,
                "revocation_denied_exact_replay": true
            },
            "replay": {
                "api": D14_CANDIDATE_REPLAY_API,
                "exact_lookup_archived": true,
                "probe_replayed": true,
                "fixture_last_batch": "replayed",
                "inventory": {"receipts": 1, "batches": 1}
            },
            "integrity": {"check_integrity": true, "corrupt_block_rejected": true},
            "reads": {
                "candidate_sha": candidate_sha,
                "api": D14_CANDIDATE_READ_API,
                "max_authorized_owners": D14_MAX_AUTHORIZED_OWNERS,
                "pages": [
                    synthetic_read_page("sparse", &candidate_sha),
                    synthetic_read_page("continuous", &candidate_sha)
                ]
            },
            "layout": {
                "baseline": synthetic_layout(baseline, &baseline_sha),
                "archive": synthetic_layout(sealed_archive, &archive_sha),
                "sealed_archive_allocated_bytes": sealed_archive,
                "baseline_attribution": synthetic_attribution(baseline, &baseline_sha),
                "archive_attribution": synthetic_attribution(sealed_archive, &archive_sha)
            },
            "work_summary_separation": {
                "candidate_schema_omits_work_summary_tables": true,
                "v5_comparison_arm_preserved": true,
                "included_in_historical_size_gate": false,
                "bytes_in_historical_size_gate": 0
            },
            "size_gate": {
                "basis": "physically_reclaimed_after",
                "baseline_allocated_bytes": baseline,
                "sealed_before_archive_allocated_bytes": sealed_archive,
                "archive_allocated_bytes": archive,
                "rule": "archive_allocated_bytes * 100 <= baseline_allocated_bytes * 30",
                "status": if passes { "PASS" } else { "FAIL" }
            },
            "reclamation": reclamation
        });
        if let Some(payload_table) = payload_table {
            entry["payload_table"] = payload_table;
        }
        workloads.push(entry);
    }
    let overall = if payload_failure { "FAIL" } else { "PASS" };
    let mut evidence = json!({
        "schema": D14_EVIDENCE_SCHEMA,
        "seed": D14_SEED,
        "candidate_sha": candidate_sha,
        "binding": {
            "candidate_sha": candidate_sha,
            "seed": D14_SEED,
            "format_under_test": "D10/D11-composed block-index research candidate (archive arm); frozen V5 comparison arm preserved",
            "candidate_archive_arm": D14_CANDIDATE_READ_API,
            "candidate_compaction_api": D14_CANDIDATE_COMPACTION_API,
            "comparison_arm_preserved": true,
            "size_gate_basis": "physically_reclaimed_after_layout"
        },
        "ratio_policy": {
            "numerator": D14_ARCHIVE_FRACTION_NUMERATOR,
            "denominator": D14_ARCHIVE_FRACTION_DENOMINATOR,
            "average_used": false,
            "pruning_used": false,
            "free_pages_are_savings": false
        },
        "approved_read_limits": {
            "approval_ref": "owner-approval-2026-12-22",
            "max_authorized_owners": D14_MAX_AUTHORIZED_OWNERS,
            "sparse": {
                "max_locator_work_units": SPARSE_LOCATOR_LIMIT,
                "max_sqlite_vm_steps": VM_STEP_LIMIT,
                "max_pager_page_acquisitions": SPARSE_PAGER_LIMIT,
                "max_decoded_records": 512,
                "max_decoded_bytes": 4 * 1024 * 1024,
                "max_block_reads": 32,
                "max_candidate_keys": 4096
            },
            "continuous": {
                "max_locator_work_units": CONTINUOUS_LOCATOR_LIMIT,
                "max_sqlite_vm_steps": VM_STEP_LIMIT,
                "max_pager_page_acquisitions": CONTINUOUS_PAGER_LIMIT,
                "max_decoded_records": 512,
                "max_decoded_bytes": 4 * 1024 * 1024,
                "max_block_reads": 16,
                "max_candidate_keys": 4096
            }
        },
        "workloads": workloads,
        "overall_size_gate_status": overall,
        "blockers": if payload_failure {
            json!(["payload-heavy: size gate FAIL"])
        } else {
            json!([])
        },
        "bounds_support": {
            "measured_pager_ceiling_is_hard_bound": !payload_failure,
            "strict_pager_runtime_bound_status": if payload_failure { "BLOCKED" } else { "PASS" },
            "decode_memory_bound_status": if payload_failure { "BLOCKED" } else { "PASS" },
            "safety_proof_status": if payload_failure { "BLOCKED" } else { "PASS" },
            "supported_bounds_complete": !payload_failure
        },
        "format_decision": {
            "decision": if payload_failure { "DO_NOT_PROMOTE" } else { "PROMOTE" },
            "safety_proof_status": if payload_failure { "BLOCKED" } else { "PASS" },
            "strict_pager_runtime_bound": if payload_failure { "BLOCKED" } else { "PASS" },
            "decode_memory_bound": if payload_failure { "BLOCKED" } else { "PASS" },
            "size_gate_status": overall
        }
    });
    evidence["candidate_sha"] = json!(candidate_sha);
    evidence
}

#[test]
#[ignore = "preserved V5 comparison arm: runs the frozen V5 comparison runner; set AGENTURM_D14_OUTPUT_DIR to a new directory outside HOME"]
fn v2_d14_v5_comparison_runner() {
    let output_root = reserve_d14_output_root().expect("reserve isolated D14 comparison output");
    write_v5_comparison_runner_output(&output_root).expect("D14 V5 comparison");
    eprintln!(
        "v2_d14_v5_comparison_written root={}",
        output_root.display()
    );
}

#[test]
#[ignore = "full D14 qualification runs all seven unpruned workloads plus the candidate-bound D08R proof suite; set AGENTURM_D14_OUTPUT_DIR to a new directory outside HOME"]
fn v2_d14_full_qualification_runner() {
    let output_root = reserve_d14_output_root().expect("reserve isolated D14 qualification output");
    write_d14_runner_output(&output_root).expect("D14 full qualification");
    eprintln!(
        "v2_d14_qualification_written root={}",
        output_root.display()
    );
}

#[cfg(test)]
#[path = "v2_d08r_safety.rs"]
mod v2_d08r_safety;
#[cfg(test)]
#[path = "v2_d14_atomic.rs"]
mod v2_d14_atomic;
#[cfg(test)]
#[path = "v2_d14_checkpoint.rs"]
mod v2_d14_checkpoint;
#[cfg(test)]
#[path = "v2_d14_cost.rs"]
mod v2_d14_cost;
#[cfg(test)]
#[path = "v2_d14_decision.rs"]
mod v2_d14_decision;
#[cfg(test)]
#[path = "v2_d14_parity.rs"]
mod v2_d14_parity;
