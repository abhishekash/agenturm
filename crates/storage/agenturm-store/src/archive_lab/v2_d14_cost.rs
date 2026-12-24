//! D14 size-gate and evidence-cost failing controls.

use super::*;

#[test]
fn v2_d14_cost_accepts_complete_evidence_and_rejects_missing_sidecar_roles() {
    let evidence = d14_synthetic_evidence(true);
    validate_d14_evidence_structure(&evidence).expect("complete synthetic accounting is valid");

    let mut missing_role = evidence.clone();
    missing_role["workloads"][0]["layout"]["baseline"]["role_bytes"]
        .as_object_mut()
        .expect("role map")
        .remove("shm");
    let error = validate_d14_evidence_structure(&missing_role)
        .expect_err("missing shm sidecar role must be rejected");
    assert!(
        error.contains("missing sidecar role shm accounting"),
        "unexpected error: {error}"
    );

    let mut missing_role_after = evidence.clone();
    missing_role_after["workloads"][3]["reclamation"]["after"]["layout"]["role_bytes"]
        .as_object_mut()
        .expect("role map")
        .remove("wal");
    let error = validate_d14_evidence_structure(&missing_role_after)
        .expect_err("missing reclaimed WAL role must be rejected");
    assert!(
        error.contains("missing sidecar role wal accounting"),
        "unexpected error: {error}"
    );

    let mut role_mismatch = evidence;
    role_mismatch["workloads"][1]["layout"]["archive"]["role_bytes"]["wal"]["allocated_bytes"] =
        json!(4096);
    let error = validate_d14_evidence_structure(&role_mismatch)
        .expect_err("role accounting must match file inventory");
    assert!(
        error.contains("role wal allocated bytes mismatch"),
        "unexpected error: {error}"
    );
}

#[test]
fn v2_d14_cost_rejects_skipped_fixtures_and_incomplete_accounting() {
    let evidence = d14_synthetic_evidence(true);

    let mut skipped = evidence.clone();
    skipped["workloads"]
        .as_array_mut()
        .expect("workloads")
        .pop();
    let error =
        validate_d14_evidence_structure(&skipped).expect_err("skipped workload must fail closed");
    assert!(
        error.contains("all seven unpruned accounting workloads are required"),
        "unexpected error: {error}"
    );

    let mut duplicate = evidence.clone();
    duplicate["workloads"][6]["workload"] = json!("tiny");
    let error =
        validate_d14_evidence_structure(&duplicate).expect_err("duplicate workload must fail");
    assert!(
        error.contains("duplicate workload") || error.contains("skipped workload tiny"),
        "unexpected error: {error}"
    );

    let mut unknown = evidence.clone();
    unknown["workloads"][2]["workload"] = json!("smoke");
    let error = validate_d14_evidence_structure(&unknown).expect_err("unknown workload must fail");
    assert!(
        error.contains("unknown workload"),
        "unexpected error: {error}"
    );
}

#[test]
fn v2_d14_cost_rejects_impossible_payload_allocation_accounting() {
    let evidence = d14_synthetic_evidence(false);

    let mut frame_exceeds_table = evidence.clone();
    frame_exceeds_table["workloads"][5]["payload_table"]["compressed_frame_bytes"] =
        json!(8_900_001);
    let error = validate_d14_evidence_structure(&frame_exceeds_table)
        .expect_err("frame bytes cannot exceed the allocated payload table");
    assert!(
        error.contains("attached payload frame bytes exceed payload table allocation"),
        "unexpected error: {error}"
    );

    let mut payload_tables_exceed_archive = evidence.clone();
    payload_tables_exceed_archive["workloads"][5]["payload_table"]["supporting_index_allocated_bytes"] =
        json!(2_000_001);
    payload_tables_exceed_archive["workloads"][5]["payload_table"]["table_and_index_allocated_bytes"] =
        json!(10_900_001);
    let error = validate_d14_evidence_structure(&payload_tables_exceed_archive)
        .expect_err("table and index allocation cannot exceed the full archive");
    assert!(
        error.contains("attached payload table/index allocation exceeds full archive allocation"),
        "unexpected error: {error}"
    );

    let mut inconsistent_total = evidence;
    inconsistent_total["workloads"][5]["payload_table"]["table_and_index_allocated_bytes"] =
        json!(9_028_001);
    let error = validate_d14_evidence_structure(&inconsistent_total)
        .expect_err("reported table/index total must not double-count frame bytes");
    assert!(
        error.contains("attached payload table/index allocation total is inconsistent"),
        "unexpected error: {error}"
    );
}

#[test]
fn v2_d14_cost_rejects_mixed_candidate_sha_bindings() {
    let evidence = d14_synthetic_evidence(true);
    let other = "c".repeat(40);

    let mut mixed_workload = evidence.clone();
    mixed_workload["workloads"][1]["candidate_sha"] = json!(other);
    let error = validate_d14_evidence_structure(&mixed_workload)
        .expect_err("workload with mixed SHA must fail");
    assert!(
        error.contains("D14 workload tiny: mixed candidate_sha"),
        "unexpected error: {error}"
    );

    let mut mixed_reads = evidence.clone();
    mixed_reads["workloads"][2]["reads"]["candidate_sha"] = json!(other);
    let error =
        validate_d14_evidence_structure(&mixed_reads).expect_err("reads with mixed SHA must fail");
    assert!(
        error.contains("D05 read evidence binding mismatch"),
        "unexpected error: {error}"
    );

    let mut mixed_reclamation = evidence.clone();
    mixed_reclamation["workloads"][3]["reclamation"]["candidate_sha"] = json!(other);
    let error = validate_d14_evidence_structure(&mixed_reclamation)
        .expect_err("reclamation with mixed SHA must fail");
    assert!(
        error.contains("reclamation candidate_sha mismatch"),
        "unexpected error: {error}"
    );

    let mut mixed_binding = evidence;
    mixed_binding["binding"]["candidate_sha"] = json!(other);
    let error = validate_d14_evidence_structure(&mixed_binding)
        .expect_err("binding with mixed SHA must fail");
    assert!(
        error.contains("D14 binding candidate_sha/seed mismatch"),
        "unexpected error: {error}"
    );
}

#[test]
fn v2_d14_cost_rejects_dropped_payload_storage_and_skipped_reclamation_fields() {
    let mut passing_size_gate = d14_synthetic_evidence(false);
    passing_size_gate["bounds_support"] = json!({
        "measured_pager_ceiling_is_hard_bound": false,
        "strict_pager_runtime_bound_status": "BLOCKED",
        "decode_memory_bound_status": "BLOCKED",
        "safety_proof_status": "BLOCKED",
        "supported_bounds_complete": false
    });
    passing_size_gate["format_decision"] = json!({
        "decision": "DO_NOT_PROMOTE",
        "safety_proof_status": "BLOCKED",
        "strict_pager_runtime_bound": "BLOCKED",
        "decode_memory_bound": "BLOCKED",
        "size_gate_status": "PASS"
    });
    validate_d14_evidence_structure(&passing_size_gate)
        .expect("payload-heavy may pass only when the unchanged physical gate passes");
    let evidence = d14_synthetic_evidence(true);

    let mut missing_frame_storage = evidence.clone();
    missing_frame_storage["workloads"][5]["payload_table"]["compressed_frame_bytes"] = json!(0);
    let error = validate_d14_evidence_structure(&missing_frame_storage)
        .expect_err("payload-heavy without stored frames must fail");
    assert!(
        error.contains("payload frame, table, or index storage is not accounted"),
        "unexpected error: {error}"
    );

    let mut missing_payload_rows = evidence.clone();
    missing_payload_rows["workloads"][5]["payload_table"]["rows"] = json!(0);
    let error = validate_d14_evidence_structure(&missing_payload_rows)
        .expect_err("payload-heavy without retained rows must fail");
    assert!(
        error.contains("post-compaction payload rows differ from independent admission oracle"),
        "unexpected error: {error}"
    );

    let mut missing_peak = evidence.clone();
    missing_peak["workloads"][4]["reclamation"]
        .as_object_mut()
        .expect("reclamation object")
        .remove("peak_and_write_cost");
    let error = validate_d14_evidence_structure(&missing_peak)
        .expect_err("reclamation without peak/write cost must fail");
    assert!(
        error.contains("missing object field peak_and_write_cost"),
        "unexpected error: {error}"
    );

    let mut offline_substitute = evidence.clone();
    offline_substitute["workloads"][4]["reclamation"]["offline_vacuum_into_substitute"] =
        json!(true);
    let error = validate_d14_evidence_structure(&offline_substitute)
        .expect_err("offline VACUUM INTO substitute must be rejected");
    assert!(
        error.contains("reclamation is not supported bounded lifecycle"),
        "unexpected error: {error}"
    );

    let mut wrong_ratio = evidence;
    wrong_ratio["ratio_policy"]["denominator"] = json!(1000);
    let error =
        validate_d14_evidence_structure(&wrong_ratio).expect_err("ratio policy change must fail");
    assert!(
        error.contains("D14 ratio policy changed or misreported"),
        "unexpected error: {error}"
    );
}

#[test]
fn v2_d14_cost_rejects_payload_rows_or_bytes_missing_vs_admission_oracle() {
    let evidence = d14_synthetic_evidence(true);

    let mut missing_rows = evidence.clone();
    let table = &mut missing_rows["workloads"][5]["payload_table"];
    table["rows"] = json!(3999);
    table["archived_rows"] = json!(3999);
    table["history_sequence_rows"] = json!(3999);
    table["archive_locator_rows"] = json!(3999);
    let error = validate_d14_evidence_structure(&missing_rows)
        .expect_err("self-consistent dropped payload rows must fail against admission oracle");
    assert!(
        error.contains("payload rows differ from independent admission oracle"),
        "unexpected error: {error}"
    );

    let mut missing_bytes = evidence;
    let table = &mut missing_bytes["workloads"][5]["payload_table"];
    table["raw_bytes"] = json!(16_383_999);
    table["uncompressed_json_bytes"] = json!(16_383_999);
    let error = validate_d14_evidence_structure(&missing_bytes)
        .expect_err("self-consistent dropped payload bytes must fail against admission oracle");
    assert!(
        error.contains("uncompressed payload JSON bytes fall below admitted raw-text lower bound"),
        "unexpected error: {error}"
    );
}

#[test]
fn v2_d14_cost_rejects_missing_work_summary_separation_evidence() {
    let evidence = d14_synthetic_evidence(true);
    let mut missing = evidence.clone();
    missing["workloads"][0]
        .as_object_mut()
        .expect("workload object")
        .remove("work_summary_separation");
    let error = validate_d14_evidence_structure(&missing)
        .expect_err("missing work-summary separation must fail closed");
    assert!(
        error.contains("work_summary_separation")
            || error.contains("work-summary memory separation evidence incomplete"),
        "unexpected error: {error}"
    );

    let mut overclaim = evidence;
    overclaim["workloads"][2]["work_summary_separation"]["included_in_historical_size_gate"] =
        json!(true);
    let error = validate_d14_evidence_structure(&overclaim)
        .expect_err("including work summaries in the historical size gate must fail");
    assert!(
        error.contains("work-summary separation evidence incomplete"),
        "unexpected error: {error}"
    );
}

#[test]
fn v2_d14_cost_compaction_query_work_stays_linear_in_owner_rows() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    let root = env::temp_dir().join(format!(
        "agenturm-d14-cost-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    create_private_dir(&root).expect("create cost scratch");
    let baseline_db = root.join("baseline.sqlite");
    let archive_db = root.join("archive.sqlite");
    let profile = WorkloadProfile::Usage(usage_profile("tiny").expect("tiny usage profile"));
    let mut baseline = Store::open_fresh_with_page_size(&baseline_db, 4096).expect("open V1");
    let mut archive = CompactStore::create_fresh_v5(&archive_db).expect("open V5");
    exclude_work_summary_memory(&archive).expect("exclude work summary memory");
    archive
        .diagnostic_connection()
        .execute(
            "INSERT INTO agenturm_store_meta(key,value) VALUES('read_incarnation','0123456789abcdef0123456789abcdef')",
            [],
        )
        .expect("install read incarnation");
    admit_fixture(
        &profile,
        "tiny",
        &mut baseline,
        &mut archive,
        &baseline_db,
        &archive_db,
    )
    .expect("admit tiny usage fixture");
    let grants = issue_grants(&profile, "tiny", &mut archive).expect("issue tiny grants");
    let mut writer = open_writer(&archive_db).expect("open D04 writer");
    let ticks = Arc::new(AtomicU64::new(0));
    let callback_ticks = Arc::clone(&ticks);
    writer.progress_handler(
        100,
        Some(move || {
            callback_ticks.fetch_add(1, Ordering::Relaxed);
            false
        }),
    );
    for grant in &grants {
        for session in &grant.sessions {
            let authority = grant
                .authority(&writer, session.clone())
                .expect("derive tiny grant authority");
            compact_authority(&mut writer, &authority, "tiny").expect("compact tiny");
        }
    }
    writer.progress_handler(0, None::<fn() -> bool>);
    let ticks = ticks.load(Ordering::Relaxed);
    eprintln!("v2_d14_cost_compaction_progress_ticks={ticks}");
    assert!(
        ticks > 0,
        "progress handler must observe D04 compaction SQLite work"
    );
    // The O(source_rows x batches) query plan took hundreds of thousands of
    // progress ticks on this fixture; linear owner-scoped selection stays well
    // below 50k ticks (~2.1M SQLite VM operations).
    assert!(
        ticks < 50_000,
        "D04 compaction exceeded the linear-work ceiling: {ticks} progress ticks"
    );
    drop(writer);
    let mut separation = json!({"schema_restored_before_integrity": false});
    restore_empty_work_summary_schema(&archive, &mut separation)
        .expect("restore work summary schema");
    archive
        .check_integrity()
        .expect("archive integrity after compaction");
    drop(archive);
    drop(baseline);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn v2_d14_cost_rejects_unapproved_read_page_shape() {
    let evidence = d14_synthetic_evidence(true);

    let mut oversized_page = evidence.clone();
    oversized_page["workloads"][0]["reads"]["pages"][0]["limit"] = json!(128);
    let error = validate_d14_evidence_structure(&oversized_page)
        .expect_err("page limit outside the approved measured shape must not pass");
    assert!(
        error.contains("approved page shape"),
        "unexpected error: {error}"
    );

    let mut stale_revisions = evidence;
    stale_revisions["workloads"][0]["reads"]["pages"][1]["latest_revision_only"] = json!(false);
    let error = validate_d14_evidence_structure(&stale_revisions)
        .expect_err("read page without latest revision selection must not pass");
    assert!(
        error.contains("approved page shape"),
        "unexpected error: {error}"
    );
}

#[test]
fn v2_d14_cost_rejects_missing_or_wrong_fixture_row_expectations() {
    let evidence = d14_synthetic_evidence(true);

    let mut missing = evidence.clone();
    missing["workloads"][0]["reads"]["pages"][0]
        .as_object_mut()
        .expect("read page")
        .remove("expected_non_empty");
    let error = validate_d14_evidence_structure(&missing)
        .expect_err("missing fixture row expectation must fail");
    assert!(
        error.contains("missing fixture row expectation"),
        "unexpected error: {error}"
    );

    let mut missing_rows = evidence.clone();
    missing_rows["workloads"][0]["reads"]["pages"][0]["result_count"] = json!(0);
    let error = validate_d14_evidence_structure(&missing_rows)
        .expect_err("populated fixture owner with zero rows must fail");
    assert!(
        error.contains("bounded read returned no observations"),
        "unexpected error: {error}"
    );

    let mut unexpected_rows = evidence.clone();
    unexpected_rows["workloads"][5]["reads"]["pages"][0]["expected_non_empty"] = json!(false);
    let error = validate_d14_evidence_structure(&unexpected_rows)
        .expect_err("zero-row fixture owner with returned rows must fail");
    assert!(
        error.contains("observed rows for a zero-row fixture owner"),
        "unexpected error: {error}"
    );

    let mut zero_row_owner = evidence;
    zero_row_owner["workloads"][5]["reads"]["pages"][0]["expected_non_empty"] = json!(false);
    zero_row_owner["workloads"][5]["reads"]["pages"][0]["result_count"] = json!(0);
    validate_d14_evidence_structure(&zero_row_owner)
        .expect("zero-row fixture owner must have an empty completed read");
}
