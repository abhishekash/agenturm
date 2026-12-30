//! Contract tests for Stable Storage V2 observation kind and state codes (C04).

#[path = "../src/v2_kind.rs"]
mod v2_kind;

use agenturm_kernel::ObservationKind;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use v2_kind::{
    EncodedObservationKind, HotQueryMetadata, KIND_CODE_ACTIVITY, KIND_CODE_ARTIFACT_REVISION,
    KIND_CODE_CHECK, KIND_CODE_CREDIT_USAGE, KIND_CODE_DIAGNOSTIC, KIND_CODE_FILE_CHANGE,
    KIND_CODE_FILE_EDIT, KIND_CODE_HOST_SAMPLE, KIND_CODE_INTERNAL_REVIEW, KIND_CODE_LIFECYCLE,
    KIND_CODE_MCP_CALL, KIND_CODE_MESSAGE, KIND_CODE_METRIC_DESCRIPTOR, KIND_CODE_METRIC_POINT,
    KIND_CODE_NATIVE_REQUEST, KIND_CODE_OTLP_ACTIVITY_LOG, KIND_CODE_OTLP_ERROR_LOG,
    KIND_CODE_PERMISSION_DECISION, KIND_CODE_PULL_REQUEST_RAISED, KIND_CODE_RELATIONSHIP,
    KIND_CODE_REPORTED_COST, KIND_CODE_SESSION_ENDED, KIND_CODE_SESSION_STARTED,
    KIND_CODE_SPAN_TOKEN_USAGE, KIND_CODE_TOOL, KIND_CODE_TRACE_PROGRESS, KIND_CODE_TRACE_SPAN,
    KIND_CODE_TRACE_SPAN_SUMMARY, KIND_CODE_UNKNOWN, KIND_CODE_USAGE, KIND_CODE_WORKER_LAUNCH,
    KIND_CODE_WORKER_SPAWN, KIND_CODES, KindCodeError, KindCodeSpec, LIFECYCLE_STATE_CODES,
    OBSERVATION_CODE_VERSION, STATE_CODE_COMPLETED, STATE_CODE_FAILED, STATE_CODE_INTERRUPTED,
    STATE_CODE_PAUSED, STATE_CODE_RUNNING, STATE_CODE_UNKNOWN, StateCodeSpec, decode_kind,
    decode_kind_fields, encode_kind, encode_kind_json, hot_query_metadata,
    hot_query_metadata_from_json, kind_code, kind_code_for_name, kind_spec, lifecycle_state_code,
    lifecycle_state_name, state_code, state_spec,
};

const HARD_CODED_KINDS: [(&str, i64); 31] = [
    ("activity", 1),
    ("check", 2),
    ("credit_usage", 3),
    ("diagnostic", 4),
    ("file_change", 5),
    ("file_edit", 6),
    ("host_sample", 7),
    ("internal_review", 8),
    ("lifecycle", 9),
    ("mcp_call", 10),
    ("message", 11),
    ("metric_descriptor", 12),
    ("metric_point", 13),
    ("native_request", 14),
    ("otlp_activity_log", 15),
    ("otlp_error_log", 16),
    ("permission_decision", 17),
    ("pull_request_raised", 18),
    ("relationship", 19),
    ("reported_cost", 20),
    ("session_ended", 21),
    ("session_started", 22),
    ("span_token_usage", 23),
    ("tool", 24),
    ("trace_progress", 25),
    ("trace_span", 26),
    ("trace_span_summary", 27),
    ("usage", 28),
    ("worker_launch", 29),
    ("worker_spawn", 30),
    ("artifact_revision", 31),
];

fn kind_from_value(value: Value) -> ObservationKind {
    serde_json::from_value(value).expect("synthetic observation kind fixture must be valid")
}

fn lifecycle_kind(state: &str, reason_code: Option<&str>) -> ObservationKind {
    let mut value = json!({"kind": "lifecycle", "state": state});
    if let Some(reason_code) = reason_code {
        value["reason_code"] = json!(reason_code);
    }
    kind_from_value(value)
}

fn kind_fixtures() -> Vec<(ObservationKind, i64, Option<i64>)> {
    let digest = "a".repeat(64);
    let boot_id = "12345678-1234-1234-1234-123456789abc".to_owned();
    let trace_id = "1".repeat(32);
    let span_id = "2".repeat(16);
    let parent_span_id = "3".repeat(16);
    let fixtures = vec![
        (
            json!({"kind": "session_started"}),
            KIND_CODE_SESSION_STARTED,
            None,
        ),
        (
            json!({"kind": "session_ended"}),
            KIND_CODE_SESSION_ENDED,
            None,
        ),
        (
            json!({"kind": "activity", "category": "work"}),
            KIND_CODE_ACTIVITY,
            None,
        ),
        (
            json!({"kind": "tool", "category": "shell", "result": "succeeded"}),
            KIND_CODE_TOOL,
            None,
        ),
        (
            json!({
                "kind": "file_edit",
                "added": 1,
                "updated": 2,
                "deleted": 3,
                "moved": 4
            }),
            KIND_CODE_FILE_EDIT,
            None,
        ),
        (
            json!({
                "kind": "file_change",
                "files": 2,
                "digest": "b".repeat(64)
            }),
            KIND_CODE_FILE_CHANGE,
            None,
        ),
        (
            json!({
                "kind": "mcp_call",
                "server": "fixture-server",
                "tool": "read_file",
                "method": "tools/call",
                "duration_ns": 1234,
                "result": "succeeded"
            }),
            KIND_CODE_MCP_CALL,
            None,
        ),
        (
            json!({
                "kind": "trace_span",
                "trace_id": trace_id,
                "span_id": span_id,
                "parent_span_id": parent_span_id,
                "target_source_id": "harness.fixture",
                "target_operation_id": "operation-one",
                "started_at_unix_ns": 100,
                "status": "ok"
            }),
            KIND_CODE_TRACE_SPAN,
            None,
        ),
        (
            json!({
                "kind": "trace_progress",
                "trace_id": trace_id,
                "target_source_id": "harness.fixture",
                "stage": "context",
                "percent_basis_points": 5000
            }),
            KIND_CODE_TRACE_PROGRESS,
            None,
        ),
        (
            json!({
                "kind": "host_sample",
                "boot_id": boot_id,
                "hostname": "agenturm-host",
                "platform": "linux",
                "clock_ticks_per_second": 100,
                "cpu": {
                    "user_ticks": 1,
                    "nice_ticks": 2,
                    "system_ticks": 3,
                    "idle_ticks": 4,
                    "io_wait_ticks": 5,
                    "irq_ticks": 6,
                    "soft_irq_ticks": 7,
                    "steal_ticks": 8
                },
                "load_1m_milli": 100,
                "load_5m_milli": 200,
                "load_15m_milli": 300,
                "memory_total_bytes": 1024,
                "memory_available_bytes": 512,
                "processes": [{
                    "pid": 1,
                    "parent_pid": 0,
                    "start_ticks": 10,
                    "runtime": "agenturm",
                    "state": "running",
                    "resident_bytes": 128,
                    "user_ticks": 1,
                    "system_ticks": 2,
                    "working_directory_name": "agenturm"
                }],
                "processes_partial": false
            }),
            KIND_CODE_HOST_SAMPLE,
            None,
        ),
        (
            json!({
                "kind": "metric_point",
                "series": {
                    "id": digest,
                    "name": "agenturm.observation.test",
                    "unit": "1",
                    "service": "agenturm",
                    "scope": "integration",
                    "kind": "sum",
                    "temporality": "cumulative",
                    "monotonic": true
                },
                "start_unix_ns": 100,
                "flags": 0,
                "data": {
                    "type": "sum",
                    "value": {"representation": "int", "value": 42}
                },
                "exemplars": [{
                    "time_unix_ns": 101,
                    "value": {"representation": "int", "value": 7},
                    "trace_id": trace_id,
                    "span_id": span_id
                }]
            }),
            KIND_CODE_METRIC_POINT,
            None,
        ),
        (
            json!({
                "kind": "metric_descriptor",
                "series_id": digest,
                "point_event_id": "otlp-metric:fixture:point",
                "description": "Synthetic metric description"
            }),
            KIND_CODE_METRIC_DESCRIPTOR,
            None,
        ),
        (
            json!({
                "kind": "trace_span_summary",
                "trace_id": trace_id,
                "span_id": span_id,
                "agent_run": true,
                "reported_error": false
            }),
            KIND_CODE_TRACE_SPAN_SUMMARY,
            None,
        ),
        (
            json!({
                "kind": "otlp_activity_log",
                "reported_error": false,
                "target_source_id": "harness.fixture",
                "usage": {
                    "input_tokens": 10,
                    "output_tokens": 20,
                    "cache_read_input_tokens": 1,
                    "cache_write_input_tokens": 2,
                    "reasoning_output_tokens": 3,
                    "total_tokens": 36
                },
                "cost": {
                    "currency": "USD",
                    "nanounits": 250
                }
            }),
            KIND_CODE_OTLP_ACTIVITY_LOG,
            None,
        ),
        (
            json!({
                "kind": "otlp_error_log",
                "severity_number": 21,
                "source_time_unix_ns": 100,
                "observed_time_unix_ns": 101,
                "trace_id": trace_id,
                "span_id": span_id,
                "target_source_id": "harness.fixture"
            }),
            KIND_CODE_OTLP_ERROR_LOG,
            None,
        ),
        (
            json!({
                "kind": "internal_review",
                "session_id": "reviewer",
                "parent_session_id": "parent-session",
                "turn_id": "turn-one",
                "worker_id": "worker-one",
                "state": "completed"
            }),
            KIND_CODE_INTERNAL_REVIEW,
            None,
        ),
        (
            json!({
                "kind": "native_request",
                "request_id": "c".repeat(64),
                "request_kind": "approval",
                "state": "requested"
            }),
            KIND_CODE_NATIVE_REQUEST,
            None,
        ),
        (
            json!({
                "kind": "permission_decision",
                "request_id": "c".repeat(64),
                "decision": "allowed",
                "capability": "write_files",
                "target": "./generated/",
                "scope": "session",
                "origin": "user"
            }),
            KIND_CODE_PERMISSION_DECISION,
            None,
        ),
        (
            json!({
                "kind": "lifecycle",
                "state": "running",
                "reason_code": "provider.rate_limit-1"
            }),
            KIND_CODE_LIFECYCLE,
            Some(STATE_CODE_RUNNING),
        ),
        (
            json!({"kind": "check", "category": "test", "result": "passed"}),
            KIND_CODE_CHECK,
            None,
        ),
        (
            json!({
                "kind": "pull_request_raised",
                "repository": "owner/repository",
                "number": 42
            }),
            KIND_CODE_PULL_REQUEST_RAISED,
            None,
        ),
        (
            json!({
                "kind": "relationship",
                "relationship_kind": "delegated",
                "parent_session_id": "parent-session"
            }),
            KIND_CODE_RELATIONSHIP,
            None,
        ),
        (
            json!({"kind": "worker_spawn", "child_worker_id": "child-worker"}),
            KIND_CODE_WORKER_SPAWN,
            None,
        ),
        (
            json!({"kind": "worker_launch", "child_worker_id": "child-worker"}),
            KIND_CODE_WORKER_LAUNCH,
            None,
        ),
        (
            json!({"kind": "message", "role": "assistant"}),
            KIND_CODE_MESSAGE,
            None,
        ),
        (
            json!({"kind": "diagnostic", "code": "root_gap", "severity": "warning"}),
            KIND_CODE_DIAGNOSTIC,
            None,
        ),
        (
            json!({
                "kind": "usage",
                "input_tokens": 1,
                "output_tokens": 2,
                "cache_read_tokens": 3,
                "cache_write_tokens": 4,
                "total_tokens": 10
            }),
            KIND_CODE_USAGE,
            None,
        ),
        (
            json!({"kind": "credit_usage", "nanocredits": 7}),
            KIND_CODE_CREDIT_USAGE,
            None,
        ),
        (
            json!({
                "kind": "reported_cost",
                "currency": "USD",
                "nanounits": 123,
                "span": {"trace_id": trace_id, "span_id": span_id},
                "native_origin": {
                    "basis": "provider_reported",
                    "rounded": false
                }
            }),
            KIND_CODE_REPORTED_COST,
            None,
        ),
        (
            json!({
                "kind": "span_token_usage",
                "span": {"trace_id": trace_id, "span_id": span_id},
                "target_source_id": "harness.fixture",
                "input_tokens": 1,
                "output_tokens": 2,
                "cache_read_input_tokens": 3,
                "cache_write_input_tokens": 4,
                "reasoning_output_tokens": 5,
                "total_tokens": 15
            }),
            KIND_CODE_SPAN_TOKEN_USAGE,
            None,
        ),
        (
            json!({
                "kind": "artifact_revision",
                "artifact_kind": "workspace",
                "revision": {
                    "state": "known",
                    "value": format!("sha256:{}", "a".repeat(64))
                },
                "origin": "producer_declared",
                "linked_fact": {
                    "event_id": "check-pass-a",
                    "revision": 0
                }
            }),
            KIND_CODE_ARTIFACT_REVISION,
            None,
        ),
    ];
    fixtures
        .into_iter()
        .map(|(value, code, state)| (kind_from_value(value), code, state))
        .collect()
}

fn absent_option_fixtures() -> Vec<(ObservationKind, i64, Option<i64>)> {
    let trace_id = "1".repeat(32);
    let span_id = "2".repeat(16);
    let digest = "a".repeat(64);
    let fixtures = vec![
        (
            json!({"kind": "mcp_call", "method": "tools/call", "result": "started"}),
            KIND_CODE_MCP_CALL,
            None,
        ),
        (
            json!({
                "kind": "lifecycle",
                "state": "completed"
            }),
            KIND_CODE_LIFECYCLE,
            Some(STATE_CODE_COMPLETED),
        ),
        (
            json!({
                "kind": "lifecycle",
                "state": "failed",
                "reason_code": null
            }),
            KIND_CODE_LIFECYCLE,
            Some(STATE_CODE_FAILED),
        ),
        (
            json!({
                "kind": "trace_span",
                "trace_id": trace_id,
                "span_id": span_id,
                "started_at_unix_ns": 1,
                "status": "unset"
            }),
            KIND_CODE_TRACE_SPAN,
            None,
        ),
        (
            json!({
                "kind": "trace_progress",
                "trace_id": trace_id,
                "stage": "queued"
            }),
            KIND_CODE_TRACE_PROGRESS,
            None,
        ),
        (
            json!({
                "kind": "otlp_activity_log",
                "reported_error": true
            }),
            KIND_CODE_OTLP_ACTIVITY_LOG,
            None,
        ),
        (
            json!({
                "kind": "otlp_error_log",
                "severity_number": 17
            }),
            KIND_CODE_OTLP_ERROR_LOG,
            None,
        ),
        (
            json!({
                "kind": "internal_review",
                "session_id": "reviewer",
                "state": "classified"
            }),
            KIND_CODE_INTERNAL_REVIEW,
            None,
        ),
        (
            json!({
                "kind": "permission_decision",
                "decision": "denied",
                "capability": "shell",
                "target": "rm",
                "scope": "once",
                "origin": "automatic"
            }),
            KIND_CODE_PERMISSION_DECISION,
            None,
        ),
        (json!({"kind": "usage"}), KIND_CODE_USAGE, None),
        (
            json!({
                "kind": "reported_cost",
                "currency": "EUR",
                "nanounits": 1
            }),
            KIND_CODE_REPORTED_COST,
            None,
        ),
        (
            json!({
                "kind": "span_token_usage",
                "span": {"trace_id": trace_id, "span_id": span_id},
                "output_tokens": 5
            }),
            KIND_CODE_SPAN_TOKEN_USAGE,
            None,
        ),
        (
            json!({
                "kind": "metric_point",
                "series": {
                    "id": digest,
                    "name": "agenturm.observation.gauge",
                    "unit": "1",
                    "service": null,
                    "scope": null,
                    "kind": "gauge",
                    "temporality": "unspecified",
                    "monotonic": null
                },
                "start_unix_ns": null,
                "flags": 0,
                "data": {"type": "gauge", "value": null},
                "exemplars": []
            }),
            KIND_CODE_METRIC_POINT,
            None,
        ),
    ];
    fixtures
        .into_iter()
        .map(|(value, code, state)| (kind_from_value(value), code, state))
        .collect()
}

fn assert_roundtrips(kind: &ObservationKind, expected_code: i64, expected_state: Option<i64>) {
    let encoded = encode_kind(kind).expect("encode kind");
    assert_eq!(encoded.kind_code, expected_code);
    assert_eq!(encoded.state_code, expected_state);
    let original_json = serde_json::to_string(kind).expect("serialize fixture");
    let encoded_json = encode_kind_json(&original_json).expect("encode kind JSON");
    assert_eq!(encoded_json.kind_code, expected_code);
    assert_eq!(encoded_json.state_code, expected_state);
    assert_eq!(
        encoded_json.payload_json, original_json,
        "legacy payload bytes must be preserved"
    );
    for decoded in [
        decode_kind(&encoded).expect("decode encoded kind"),
        decode_kind(&encoded_json).expect("decode JSON-encoded kind"),
        decode_kind_fields(
            encoded_json.kind_code,
            encoded_json.state_code,
            &encoded_json.payload_json,
        )
        .expect("decode kind fields"),
    ] {
        assert_eq!(&decoded, kind);
    }
    let metadata = hot_query_metadata(kind).expect("kind metadata");
    assert_eq!(
        metadata,
        HotQueryMetadata {
            kind_code: expected_code,
            state_code: expected_state,
        }
    );
    assert_eq!(metadata, encoded.hot_query_metadata());
    assert_eq!(
        metadata.is_lifecycle(),
        expected_code == KIND_CODE_LIFECYCLE
    );
    assert_eq!(metadata.has_state_code(), expected_state.is_some());
    assert_eq!(
        metadata.state_code.is_none(),
        expected_code != KIND_CODE_LIFECYCLE,
        "only lifecycle rows carry a state code; absence is None/null, never zero"
    );
    assert_eq!(
        hot_query_metadata_from_json(&original_json).expect("JSON kind metadata"),
        metadata
    );
    assert_eq!(kind_code(kind).expect("kind code"), expected_code);
    assert_eq!(state_code(kind).expect("state code"), expected_state);
    let legacy_store_kind: agenturm_store::ObservationKind =
        serde_json::from_str(&original_json).expect("legacy store kind fixture");
    let reconstructed_json =
        serde_json::to_string(&decode_kind(&encoded).expect("decode")).expect("reserialize");
    let reconstructed_store_kind: agenturm_store::ObservationKind =
        serde_json::from_str(&reconstructed_json).expect("reconstructed store kind");
    assert_eq!(reconstructed_store_kind, legacy_store_kind);
}

#[test]
fn v2_c04_roundtrip() {
    let fixtures = kind_fixtures();
    assert_eq!(
        fixtures.len(),
        HARD_CODED_KINDS.len(),
        "every admitted ObservationKind variant must be covered"
    );
    let seen_codes: BTreeSet<i64> = fixtures.iter().map(|(_, code, _)| *code).collect();
    assert_eq!(seen_codes.len(), fixtures.len());
    for (kind, expected_code, expected_state) in &fixtures {
        assert_roundtrips(kind, *expected_code, *expected_state);
    }
    for (kind, expected_code, expected_state) in absent_option_fixtures() {
        assert_roundtrips(&kind, expected_code, expected_state);
    }
    for (state_name, state_code) in [
        ("running", STATE_CODE_RUNNING),
        ("completed", STATE_CODE_COMPLETED),
        ("interrupted", STATE_CODE_INTERRUPTED),
        ("failed", STATE_CODE_FAILED),
        ("paused", STATE_CODE_PAUSED),
    ] {
        for reason_code in [None, Some("provider.reason-1")] {
            let kind = lifecycle_kind(state_name, reason_code);
            assert_roundtrips(&kind, KIND_CODE_LIFECYCLE, Some(state_code));
        }
    }
    // Checks and tools share field names but must round-trip exactly under
    // their own distinct kind codes.
    let check = kind_from_value(json!({"kind": "check", "category": "lint", "result": "unknown"}));
    let tool = kind_from_value(json!({"kind": "tool", "category": "file", "result": "denied"}));
    assert_eq!(
        encode_kind(&check).expect("encode check").kind_code,
        KIND_CODE_CHECK
    );
    assert_eq!(
        encode_kind(&tool).expect("encode tool").kind_code,
        KIND_CODE_TOOL
    );
    assert_eq!(
        decode_kind(&encode_kind(&check).expect("check")).expect("check"),
        check
    );
    assert_eq!(
        decode_kind(&encode_kind(&tool).expect("tool")).expect("tool"),
        tool
    );
}

#[test]
fn v2_c04_stable() {
    assert_eq!(OBSERVATION_CODE_VERSION, 1);
    assert_eq!(KIND_CODE_UNKNOWN, 0);
    assert_eq!(STATE_CODE_UNKNOWN, 0);
    let hard_coded_constants: [(i64, i64, &str); 31] = [
        (KIND_CODE_ACTIVITY, 1, "activity"),
        (KIND_CODE_CHECK, 2, "check"),
        (KIND_CODE_CREDIT_USAGE, 3, "credit_usage"),
        (KIND_CODE_DIAGNOSTIC, 4, "diagnostic"),
        (KIND_CODE_FILE_CHANGE, 5, "file_change"),
        (KIND_CODE_FILE_EDIT, 6, "file_edit"),
        (KIND_CODE_HOST_SAMPLE, 7, "host_sample"),
        (KIND_CODE_INTERNAL_REVIEW, 8, "internal_review"),
        (KIND_CODE_LIFECYCLE, 9, "lifecycle"),
        (KIND_CODE_MCP_CALL, 10, "mcp_call"),
        (KIND_CODE_MESSAGE, 11, "message"),
        (KIND_CODE_METRIC_DESCRIPTOR, 12, "metric_descriptor"),
        (KIND_CODE_METRIC_POINT, 13, "metric_point"),
        (KIND_CODE_NATIVE_REQUEST, 14, "native_request"),
        (KIND_CODE_OTLP_ACTIVITY_LOG, 15, "otlp_activity_log"),
        (KIND_CODE_OTLP_ERROR_LOG, 16, "otlp_error_log"),
        (KIND_CODE_PERMISSION_DECISION, 17, "permission_decision"),
        (KIND_CODE_PULL_REQUEST_RAISED, 18, "pull_request_raised"),
        (KIND_CODE_RELATIONSHIP, 19, "relationship"),
        (KIND_CODE_REPORTED_COST, 20, "reported_cost"),
        (KIND_CODE_SESSION_ENDED, 21, "session_ended"),
        (KIND_CODE_SESSION_STARTED, 22, "session_started"),
        (KIND_CODE_SPAN_TOKEN_USAGE, 23, "span_token_usage"),
        (KIND_CODE_TOOL, 24, "tool"),
        (KIND_CODE_TRACE_PROGRESS, 25, "trace_progress"),
        (KIND_CODE_TRACE_SPAN, 26, "trace_span"),
        (KIND_CODE_TRACE_SPAN_SUMMARY, 27, "trace_span_summary"),
        (KIND_CODE_USAGE, 28, "usage"),
        (KIND_CODE_WORKER_LAUNCH, 29, "worker_launch"),
        (KIND_CODE_WORKER_SPAWN, 30, "worker_spawn"),
        (KIND_CODE_ARTIFACT_REVISION, 31, "artifact_revision"),
    ];
    let mut hard_coded_codes = BTreeSet::new();
    for (constant, expected_code, name) in hard_coded_constants {
        assert_eq!(constant, expected_code);
        assert!(hard_coded_codes.insert(expected_code));
        assert_eq!(kind_code_for_name(name).expect("kind name"), expected_code);
        assert_eq!(
            kind_spec(expected_code).expect("kind spec"),
            KindCodeSpec {
                code: expected_code,
                name,
            }
        );
    }
    assert_eq!(hard_coded_codes, KIND_CODES.iter().copied().collect());
    assert!(!KIND_CODES.contains(&KIND_CODE_UNKNOWN));

    let hard_coded_states: [(i64, i64, &str); 5] = [
        (STATE_CODE_RUNNING, 1, "running"),
        (STATE_CODE_COMPLETED, 2, "completed"),
        (STATE_CODE_INTERRUPTED, 3, "interrupted"),
        (STATE_CODE_FAILED, 4, "failed"),
        (STATE_CODE_PAUSED, 5, "paused"),
    ];
    let mut state_codes = BTreeSet::new();
    for (constant, expected_code, name) in hard_coded_states {
        assert_eq!(constant, expected_code);
        assert!(state_codes.insert(expected_code));
        assert_eq!(
            lifecycle_state_code(name).expect("state name"),
            expected_code
        );
        assert_eq!(
            lifecycle_state_name(expected_code).expect("state code"),
            name
        );
        assert_eq!(
            state_spec(expected_code).expect("state spec"),
            StateCodeSpec {
                code: expected_code,
                name,
            }
        );
    }
    assert_eq!(state_codes, LIFECYCLE_STATE_CODES.iter().copied().collect());
    assert!(!LIFECYCLE_STATE_CODES.contains(&STATE_CODE_UNKNOWN));

    // Encoding follows the semantic code table, not enum declaration order.
    let fixtures = kind_fixtures();
    assert_eq!(fixtures.len(), hard_coded_constants.len());
    for (kind, _, _) in fixtures.into_iter().rev() {
        let value = serde_json::to_value(&kind).expect("fixture JSON");
        let name = value["kind"].as_str().expect("kind name");
        let expected = hard_coded_constants
            .iter()
            .find_map(|(_, code, candidate)| (*candidate == name).then_some(*code))
            .unwrap_or_else(|| panic!("unexpected fixture kind name: {name}"));
        assert_eq!(kind_code_for_name(name).expect("lookup"), expected);
        assert_eq!(kind_code(&kind).expect("encode constant"), expected);
        assert_eq!(encode_kind(&kind).expect("encoded").kind_code, expected);
    }
}

#[test]
fn v2_c04_unknown() {
    let activity_json = r#"{"kind":"activity","category":"work"}"#;
    let lifecycle_json = r#"{"kind":"lifecycle","state":"running","reason_code":null}"#;
    assert_eq!(
        decode_kind_fields(999, None, activity_json).expect_err("unknown kind code"),
        KindCodeError::UnsupportedKindCode(999)
    );
    assert_eq!(
        decode_kind_fields(KIND_CODE_UNKNOWN, None, activity_json).expect_err("reserved kind code"),
        KindCodeError::UnsupportedKindCode(KIND_CODE_UNKNOWN)
    );
    assert_eq!(
        decode_kind_fields(999, None, "not json").expect_err("unknown code wins"),
        KindCodeError::UnsupportedKindCode(999)
    );
    assert_eq!(
        kind_spec(999).expect_err("unknown kind spec"),
        KindCodeError::UnsupportedKindCode(999)
    );
    assert_eq!(
        kind_spec(KIND_CODE_UNKNOWN).expect_err("reserved kind spec"),
        KindCodeError::UnsupportedKindCode(KIND_CODE_UNKNOWN)
    );
    assert_eq!(
        decode_kind_fields(KIND_CODE_LIFECYCLE, Some(999), lifecycle_json)
            .expect_err("unknown state code"),
        KindCodeError::UnsupportedStateCode(999)
    );
    assert_eq!(
        decode_kind_fields(
            KIND_CODE_LIFECYCLE,
            Some(STATE_CODE_UNKNOWN),
            lifecycle_json
        )
        .expect_err("reserved state code"),
        KindCodeError::UnsupportedStateCode(STATE_CODE_UNKNOWN)
    );
    assert_eq!(
        decode_kind_fields(KIND_CODE_ACTIVITY, Some(999), activity_json)
            .expect_err("unknown state code is not ignored"),
        KindCodeError::UnsupportedStateCode(999)
    );
    assert_eq!(
        decode_kind_fields(KIND_CODE_ACTIVITY, Some(STATE_CODE_UNKNOWN), activity_json)
            .expect_err("reserved state code is not ignored"),
        KindCodeError::UnsupportedStateCode(STATE_CODE_UNKNOWN)
    );
    assert_eq!(
        lifecycle_state_name(999).expect_err("unknown state name"),
        KindCodeError::UnsupportedStateCode(999)
    );
    assert_eq!(
        state_spec(STATE_CODE_UNKNOWN).expect_err("reserved state spec"),
        KindCodeError::UnsupportedStateCode(STATE_CODE_UNKNOWN)
    );
    assert_eq!(
        encode_kind_json(r#"{"kind":"future_kind"}"#).expect_err("future kind name"),
        KindCodeError::UnsupportedKindName("future_kind".into())
    );
    assert_eq!(
        kind_code_for_name("future_kind").expect_err("future kind lookup"),
        KindCodeError::UnsupportedKindName("future_kind".into())
    );
    assert_eq!(
        lifecycle_state_code("future_state").expect_err("future lifecycle state"),
        KindCodeError::UnsupportedLifecycleState("future_state".into())
    );
    let future_state = kind_from_value(json!({"kind": "lifecycle", "state": "future_state"}));
    assert_eq!(
        encode_kind(&future_state).expect_err("future typed state"),
        KindCodeError::UnsupportedLifecycleState("future_state".into())
    );
}

#[test]
fn v2_c04_invalid() {
    // Malformed JSON is rejected safely and distinctly from schema errors.
    assert!(matches!(
        encode_kind_json("{not-json"),
        Err(KindCodeError::MalformedJson(_))
    ));
    assert!(matches!(
        decode_kind_fields(KIND_CODE_ACTIVITY, None, "{not-json"),
        Err(KindCodeError::MalformedJson(_))
    ));
    assert!(matches!(
        encode_kind_json(r#"{"kind":"activity","category":"work","extra":1}"#),
        Err(KindCodeError::InvalidPayload(_))
    ));
    for invalid in [
        "[]",
        "null",
        "{}",
        r#"{"kind":42}"#,
        r#"{"kind":"activity","category":42}"#,
        r#"{"kind":"activity","category":"work","extra":true}"#,
        r#"{"kind":"lifecycle","state":1}"#,
    ] {
        assert!(
            matches!(
                decode_kind_fields(KIND_CODE_ACTIVITY, None, invalid),
                Err(KindCodeError::InvalidPayload(_))
            ),
            "invalid payload accepted: {invalid}"
        );
    }

    // Mismatched kind codes are rejected, including shape-sharing check/tool.
    let check = r#"{"kind":"check","category":"test","result":"passed"}"#;
    let tool = r#"{"kind":"tool","category":"shell","result":"succeeded"}"#;
    assert_eq!(
        decode_kind_fields(KIND_CODE_TOOL, None, check).expect_err("tool code with check"),
        KindCodeError::KindCodeMismatch {
            code: KIND_CODE_TOOL,
            payload_kind: "check".into(),
        }
    );
    assert_eq!(
        decode_kind_fields(KIND_CODE_CHECK, None, tool).expect_err("check code with tool"),
        KindCodeError::KindCodeMismatch {
            code: KIND_CODE_CHECK,
            payload_kind: "tool".into(),
        }
    );
    assert_eq!(
        decode_kind_fields(KIND_CODE_ACTIVITY, None, tool).expect_err("activity code with tool"),
        KindCodeError::KindCodeMismatch {
            code: KIND_CODE_ACTIVITY,
            payload_kind: "tool".into(),
        }
    );

    // Lifecycle state code presence and value must match the payload.
    let lifecycle_running = r#"{"kind":"lifecycle","state":"running","reason_code":"reason"}"#;
    let activity = r#"{"kind":"activity","category":"work"}"#;
    assert_eq!(
        decode_kind_fields(KIND_CODE_LIFECYCLE, None, lifecycle_running)
            .expect_err("lifecycle without state code"),
        KindCodeError::StateCodeMissing {
            kind_code: KIND_CODE_LIFECYCLE,
        }
    );
    assert_eq!(
        decode_kind_fields(
            KIND_CODE_LIFECYCLE,
            Some(STATE_CODE_FAILED),
            lifecycle_running
        )
        .expect_err("state code mismatch"),
        KindCodeError::StateCodeMismatch {
            code: STATE_CODE_FAILED,
            payload_state: "running".into(),
        }
    );
    assert_eq!(
        decode_kind_fields(KIND_CODE_ACTIVITY, Some(STATE_CODE_RUNNING), activity)
            .expect_err("non-lifecycle with state code"),
        KindCodeError::StateCodeUnexpected {
            kind_code: KIND_CODE_ACTIVITY,
            state_code: STATE_CODE_RUNNING,
        }
    );
    assert_eq!(
        decode_kind_fields(KIND_CODE_LIFECYCLE, Some(STATE_CODE_RUNNING), activity)
            .expect_err("activity payload with lifecycle code"),
        KindCodeError::KindCodeMismatch {
            code: KIND_CODE_LIFECYCLE,
            payload_kind: "activity".into(),
        }
    );
    assert_eq!(
        decode_kind_fields(
            KIND_CODE_LIFECYCLE,
            Some(STATE_CODE_RUNNING),
            r#"{"kind":"lifecycle","state":"future_state","reason_code":null}"#
        )
        .expect_err("future payload state"),
        KindCodeError::UnsupportedLifecycleState("future_state".into())
    );

    // Positive controls keep valid check, tool and lifecycle payloads accepted.
    let valid_check = decode_kind_fields(KIND_CODE_CHECK, None, check).expect("valid check");
    assert_eq!(
        valid_check,
        kind_from_value(json!({"kind": "check", "category": "test", "result": "passed"}))
    );
    let valid_tool = decode_kind_fields(KIND_CODE_TOOL, None, tool).expect("valid tool");
    assert_eq!(
        valid_tool,
        kind_from_value(json!({"kind": "tool", "category": "shell", "result": "succeeded"}))
    );
    let valid_lifecycle = decode_kind_fields(
        KIND_CODE_LIFECYCLE,
        Some(STATE_CODE_RUNNING),
        lifecycle_running,
    )
    .expect("valid lifecycle");
    assert_eq!(valid_lifecycle, lifecycle_kind("running", Some("reason")));
    let valid_encoded = EncodedObservationKind {
        kind_code: KIND_CODE_CHECK,
        state_code: None,
        payload_json: check.to_owned(),
    };
    assert_eq!(
        decode_kind(&valid_encoded).expect("valid encoded"),
        valid_check
    );
}
