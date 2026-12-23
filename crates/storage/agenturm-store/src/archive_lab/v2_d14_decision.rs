//! D14 format-promotion decision failing controls.

use super::*;

#[test]
fn v2_d14_decision_rejects_measured_evidence_with_blocked_safety_and_bounds() {
    let evidence = d14_synthetic_evidence(true);
    validate_d14_evidence_structure(&evidence)
        .expect("honest measured failure evidence matches schema");
    let error = validate_d14_promotion(&evidence)
        .expect_err("measured evidence without safety proof cannot promote");
    assert_eq!(error, "missing safety proof: format cannot promote");

    let mut safety_overclaim = evidence.clone();
    safety_overclaim["bounds_support"]["safety_proof_status"] = json!("PASS");
    let error = validate_d14_evidence_structure(&safety_overclaim)
        .expect_err("structural evidence cannot claim a safety proof");
    assert!(
        error.contains("overclaims blocked proofs/ceilings"),
        "unexpected error: {error}"
    );

    let mut bounds_overclaim = evidence.clone();
    bounds_overclaim["bounds_support"]["measured_pager_ceiling_is_hard_bound"] = json!(true);
    let error = validate_d14_evidence_structure(&bounds_overclaim)
        .expect_err("measured pager ceiling cannot become a hard bound");
    assert!(
        error.contains("overclaims blocked proofs/ceilings"),
        "unexpected error: {error}"
    );

    let mut promote = evidence;
    promote["format_decision"]["decision"] = json!("PROMOTE");
    let error = validate_d14_evidence_structure(&promote)
        .expect_err("measured evidence cannot select PROMOTE");
    assert!(
        error.contains("overclaims promotion eligibility"),
        "unexpected error: {error}"
    );
}

#[test]
fn v2_d14_decision_rejects_missing_safety_proof_for_promotable_evidence() {
    let evidence = d14_synthetic_evidence(false);
    validate_d14_promotion(&evidence).expect("synthetic complete proof fixture can promote");

    let mut missing_safety = evidence.clone();
    missing_safety["bounds_support"]["safety_proof_status"] = json!("BLOCKED");
    let error = validate_d14_promotion(&missing_safety)
        .expect_err("missing safety proof must block promotion");
    assert_eq!(error, "missing safety proof: format cannot promote");

    let mut missing_decision_safety = evidence;
    missing_decision_safety["format_decision"]["safety_proof_status"] = json!("BLOCKED");
    let error = validate_d14_promotion(&missing_decision_safety)
        .expect_err("decision safety proof must block promotion");
    assert_eq!(error, "missing safety proof: format cannot promote");
}

#[test]
fn v2_d14_decision_rejects_unsupported_pager_decode_and_measured_bounds() {
    let evidence = d14_synthetic_evidence(false);

    let mut strict_pager = evidence.clone();
    strict_pager["bounds_support"]["strict_pager_runtime_bound_status"] = json!("BLOCKED");
    let error = validate_d14_promotion(&strict_pager)
        .expect_err("blocked strict pager bound must block promotion");
    assert_eq!(
        error,
        "unsupported strict pager runtime hard bound: format cannot promote"
    );

    let mut decode = evidence.clone();
    decode["bounds_support"]["decode_memory_bound_status"] = json!("BLOCKED");
    let error = validate_d14_promotion(&decode)
        .expect_err("blocked decode memory bound must block promotion");
    assert_eq!(
        error,
        "unsupported decode memory bound: format cannot promote"
    );

    let mut incomplete_bounds = evidence.clone();
    incomplete_bounds["bounds_support"]["supported_bounds_complete"] = json!(false);
    let error = validate_d14_promotion(&incomplete_bounds)
        .expect_err("incomplete supported bounds must block promotion");
    assert_eq!(
        error,
        "unsupported measured bounds cannot be promoted as hard bounds"
    );

    let mut measured_ceiling = evidence;
    measured_ceiling["bounds_support"]["measured_pager_ceiling_is_hard_bound"] = json!(false);
    let error = validate_d14_promotion(&measured_ceiling)
        .expect_err("measured ceiling is not a hard bound");
    assert_eq!(
        error,
        "unsupported measured bounds cannot be promoted as hard bounds"
    );
}

#[test]
fn v2_d14_decision_rejects_failed_size_gate_and_incomplete_workloads() {
    let evidence = d14_synthetic_evidence(false);

    let mut failed_overall = evidence.clone();
    failed_overall["overall_size_gate_status"] = json!("FAIL");
    let error = validate_d14_promotion(&failed_overall)
        .expect_err("failed overall size gate must block promotion");
    assert_eq!(error, "failed size gate: format cannot promote");

    let mut failed_workload = evidence.clone();
    failed_workload["workloads"][4]["status"] = json!("FAIL");
    let error =
        validate_d14_promotion(&failed_workload).expect_err("failed workload must block promotion");
    assert_eq!(
        error,
        "failed size gate for telemetry-heavy: format cannot promote"
    );

    let mut failed_workload_gate = evidence.clone();
    failed_workload_gate["workloads"][4]["size_gate"]["status"] = json!("FAIL");
    let error = validate_d14_promotion(&failed_workload_gate)
        .expect_err("failed workload size gate must block promotion");
    assert_eq!(
        error,
        "failed size gate for telemetry-heavy: format cannot promote"
    );

    let mut payload_blocker = evidence.clone();
    payload_blocker["workloads"][5]["payload_blocker"] = json!("attached payload bytes remain hot");
    let error =
        validate_d14_promotion(&payload_blocker).expect_err("payload blocker must block promotion");
    assert_eq!(
        error,
        "failed size gate for payload-heavy: format cannot promote"
    );

    let mut skipped = evidence.clone();
    skipped["workloads"]
        .as_array_mut()
        .expect("workloads")
        .pop();
    let error =
        validate_d14_promotion(&skipped).expect_err("missing workload must block promotion");
    assert_eq!(error, "failed size gate: all seven workloads required");

    let mut decision = evidence;
    decision["format_decision"]["decision"] = json!("DO_NOT_PROMOTE");
    let error =
        validate_d14_promotion(&decision).expect_err("non-PROMOTE decision must block promotion");
    assert_eq!(error, "format decision does not authorize promotion");
}
