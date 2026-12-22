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
fn v2_d14_cost_rejects_omitted_payload_failure_and_skipped_reclamation_fields() {
    let evidence = d14_synthetic_evidence(true);

    let mut missing_blocker = evidence.clone();
    missing_blocker["workloads"][5]
        .as_object_mut()
        .expect("payload-heavy object")
        .remove("payload_blocker");
    let error = validate_d14_evidence_structure(&missing_blocker)
        .expect_err("payload-heavy without blocker must fail");
    assert!(
        error.contains("payload-heavy omits unsupported hot payload blocker"),
        "unexpected error: {error}"
    );

    let mut missing_payload_rows = evidence.clone();
    missing_payload_rows["workloads"][5]["payload_table"]["rows"] = json!(0);
    let error = validate_d14_evidence_structure(&missing_payload_rows)
        .expect_err("payload-heavy without retained rows must fail");
    assert!(
        error.contains("payload-heavy omits retained attached payload rows/bytes"),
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
