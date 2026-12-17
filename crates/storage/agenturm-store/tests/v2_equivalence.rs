//! Cross-store logical-equivalence oracle for Agenturm V2 storage (A03).

#[path = "v2_equivalence/fixture.rs"]
mod fixture;
#[path = "v2_equivalence/oracle.rs"]
mod oracle;

use agenturm_kernel::retained_history::{HistoryProjection, UsageHistoryQuery};
use agenturm_kernel::{ExtensionId, ObservationKind, ObservationQuery, ReadSnapshot};
use agenturm_store::request_index_page::RequestQuery;
use agenturm_store::{
    CommitOutcome, ContentGrantScope, ContentKind, ObservationBatch, ObservationIdentity,
    ObservationKind as StoredObservationKind, SessionQuery, Store, StoreError, StoredObservation,
    StoredScope,
};
use fixture::{
    BASE_TIME_NS, BoundaryMode, LATE_SESSION, SCOPE_SESSION, SCOPE_TURN, SOURCE_A, SOURCE_B,
    USAGE_END_NS, all_sources, default_plan, projection_scope, source_a, source_b,
};
use oracle::{
    CapturedSurface, EquivalencePlan, Normalization, ObservationScopePlan, RequestScopePlan,
    SessionScopePlan, Side, UsageScopePlan, WorkerSessionScopePlan, WorkerTurnScopePlan,
    capture_read_surfaces, capture_serialized, commit_outcome_view, compare_grants,
    compare_surfaces, compare_values, error_kind, request_page_view, session_page_view,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn bound_current(
    pair: &fixture::StorePair,
    normalization: &mut Normalization,
    label: &str,
) -> (ReadSnapshot, ReadSnapshot) {
    let left = pair
        .left
        .query_observations(&ObservationQuery::latest(1))
        .expect("left current snapshot")
        .snapshot_id;
    let right = pair
        .right
        .query_observations(&ObservationQuery::latest(1))
        .expect("right current snapshot")
        .snapshot_id;
    normalization
        .bind_snapshot_pair(left, right, label)
        .expect("bind current snapshot pair");
    (left, right)
}

fn capture_pair(
    pair: &fixture::StorePair,
    normalization: &Normalization,
    label: &str,
    left_snapshot: ReadSnapshot,
    right_snapshot: ReadSnapshot,
    plan: &EquivalencePlan,
) -> (Vec<CapturedSurface>, Vec<CapturedSurface>) {
    let left = capture_read_surfaces(
        &pair.left,
        Side::Left,
        normalization,
        left_snapshot,
        label,
        plan,
    )
    .expect("capture left semantic surfaces");
    let right = capture_read_surfaces(
        &pair.right,
        Side::Right,
        normalization,
        right_snapshot,
        label,
        plan,
    )
    .expect("capture right semantic surfaces");
    compare_surfaces(&left, &right).unwrap_or_else(|mismatch| {
        panic!("identical stores produced different semantic surfaces: {mismatch}")
    });
    (left, right)
}

fn rows_for<'a>(captures: &'a [CapturedSurface], prefix: &str, key: &str) -> Vec<&'a Value> {
    captures
        .iter()
        .filter(|(name, _)| name.starts_with(prefix))
        .filter_map(|(_, value)| value.get(key))
        .filter_map(Value::as_array)
        .flatten()
        .collect()
}

fn assert_values_equal(location: &str, left: &Value, right: &Value) {
    compare_values(location, left, right).unwrap_or_else(|mismatch| {
        panic!("unexpected semantic mismatch at {location}: {mismatch}")
    });
}

fn register_batch_and_outcome(
    left: &mut Store,
    right: &mut Store,
    left_batch: &ObservationBatch,
    right_batch: &ObservationBatch,
) {
    let left_outcome = left.commit_batch(left_batch).expect("left replay");
    let right_outcome = right.commit_batch(right_batch).expect("right replay");
    let left_view = serde_json::to_value(commit_outcome_view(&left_outcome)).unwrap();
    let right_view = serde_json::to_value(commit_outcome_view(&right_outcome)).unwrap();
    assert_values_equal("replay.outcome", &left_view, &right_view);

    let mut left_conflict = left_batch.clone();
    left_conflict.next_cursor = format!("{}-conflict", left_conflict.next_cursor);
    let left_error = left
        .commit_batch(&left_conflict)
        .expect_err("left conflict");
    let mut right_conflict = right_batch.clone();
    right_conflict.next_cursor = format!("{}-conflict", right_conflict.next_cursor);
    let right_error = right
        .commit_batch(&right_conflict)
        .expect_err("right conflict");
    let left_kind = serde_json::to_value(error_kind(&left_error)).unwrap();
    let right_kind = serde_json::to_value(error_kind(&right_error)).unwrap();
    assert_values_equal("replay.conflict", &left_kind, &right_kind);
    assert!(matches!(left_error, StoreError::RequestConflict));
    assert!(matches!(right_error, StoreError::RequestConflict));
}

#[test]
fn v2_a03_identical_equivalent_stores_match_with_different_batch_boundaries() {
    let mut pair = fixture::StorePair::open("identical");
    let mut normalization =
        Normalization::with_fixture_paths(pair.left_cursor_root(), pair.right_cursor_root());

    let left_batches = pair.load_left(BoundaryMode::Coarse);
    let right_batches = pair.load_right(BoundaryMode::Fine);
    assert!(!left_batches.is_empty());
    assert!(right_batches.len() > left_batches.len());

    let (left_snapshot, right_snapshot) = bound_current(&pair, &mut normalization, "current");
    assert_ne!(left_snapshot, right_snapshot);

    let plan = default_plan();
    let (left_caps, right_caps) = capture_pair(
        &pair,
        &normalization,
        "current",
        left_snapshot,
        right_snapshot,
        &plan,
    );
    assert!(
        left_caps
            .iter()
            .any(|(name, _)| name.starts_with("observations."))
    );
    assert!(
        left_caps
            .iter()
            .any(|(name, _)| name.starts_with("roster."))
    );
    assert!(
        left_caps
            .iter()
            .any(|(name, _)| name.starts_with("worker_sessions."))
    );
    assert!(left_caps.iter().any(|(name, _)| name.starts_with("usage.")));
    assert!(
        left_caps
            .iter()
            .any(|(name, _)| name.starts_with("requests."))
    );
    assert!(
        left_caps
            .iter()
            .any(|(name, _)| name.starts_with("projections."))
    );
    assert!(
        left_caps
            .iter()
            .any(|(name, _)| name.starts_with("roster_preview."))
    );
    assert!(left_caps.len() > 32);
    assert_eq!(left_caps.len(), right_caps.len());

    // Fixture-local path in the opaque source cursor normalizes; the rest of
    // the cursor must still match semantically.
    for (index, source) in [SOURCE_A, SOURCE_B].into_iter().enumerate() {
        let left_cursor = pair.left.source_cursor(source).expect("left source cursor");
        let right_cursor = pair
            .right
            .source_cursor(source)
            .expect("right source cursor");
        assert!(left_cursor.is_some());
        assert!(right_cursor.is_some());
        assert_ne!(left_cursor, right_cursor);
        let left_value = capture_serialized(
            Side::Left,
            &normalization,
            &format!("source_cursor.{index}"),
            &left_cursor,
        )
        .unwrap();
        let right_value = capture_serialized(
            Side::Right,
            &normalization,
            &format!("source_cursor.{index}"),
            &right_cursor,
        )
        .unwrap();
        assert_values_equal(&format!("source_cursor.{index}"), &left_value, &right_value);
    }

    // Replay and conflicting request IDs are semantic and match across stores.
    let left_last = left_batches.last().expect("left batches");
    let right_last = right_batches.last().expect("right batches");
    register_batch_and_outcome(&mut pair.left, &mut pair.right, left_last, right_last);

    // Content grants: authority/epoch/verification are compared semantically;
    // separately issued binding tokens never transfer across isolated stores.
    let scope = ContentGrantScope::new(source_a(), ContentKind::PiUserText, [7u8; 32]);
    let left_grant = pair.left.grant_content(&scope).expect("left grant");
    let right_grant = pair.right.grant_content(&scope).expect("right grant");
    compare_grants(
        "grants.granted",
        &scope,
        Some(&left_grant),
        &scope,
        Some(&right_grant),
    )
    .expect("grant states match");
    assert_ne!(
        left_grant.binding_fingerprint(),
        right_grant.binding_fingerprint()
    );
    assert_eq!(left_grant.epoch(), right_grant.epoch());
    assert_eq!(
        pair.left.current_content_grant(&scope).unwrap().is_some(),
        pair.right.current_content_grant(&scope).unwrap().is_some()
    );
    let left_cross = pair
        .left
        .verify_content_grant(&scope, &right_grant)
        .expect_err("left rejects foreign grant");
    let right_cross = pair
        .right
        .verify_content_grant(&scope, &left_grant)
        .expect_err("right rejects foreign grant");
    assert_eq!(error_kind(&left_cross), error_kind(&right_cross));
    assert!(matches!(left_cross, StoreError::StaleContentGrant));
    assert!(matches!(right_cross, StoreError::StaleContentGrant));
    pair.left
        .verify_content_grant(&scope, &left_grant)
        .expect("left own grant verifies");
    pair.right
        .verify_content_grant(&scope, &right_grant)
        .expect("right own grant verifies");

    let replacement = ContentGrantScope::new(source_a(), ContentKind::PiUserText, [8u8; 32]);
    let left_replacement = pair
        .left
        .grant_content(&replacement)
        .expect("left replacement");
    let right_replacement = pair
        .right
        .grant_content(&replacement)
        .expect("right replacement");
    assert_eq!(left_replacement.epoch(), right_replacement.epoch());
    assert_eq!(pair.left.current_content_grant(&scope).unwrap(), None);
    assert_eq!(pair.right.current_content_grant(&scope).unwrap(), None);
    assert_eq!(
        pair.left.revoke_bound_content(&replacement).unwrap(),
        pair.right.revoke_bound_content(&replacement).unwrap()
    );
    assert_eq!(pair.left.current_content_grant(&replacement).unwrap(), None);
    assert_eq!(
        pair.right.current_content_grant(&replacement).unwrap(),
        None
    );
    let left_revoked = pair
        .left
        .revoke_content(&source_a(), ContentKind::PiUserText)
        .unwrap();
    let right_revoked = pair
        .right
        .revoke_content(&source_a(), ContentKind::PiUserText)
        .unwrap();
    assert_eq!(left_revoked, right_revoked);
    assert!(!left_revoked);
}

#[test]
fn v2_a03_negative_missing_duplicate_and_swapped_rows_are_rejected() {
    let mut pair = fixture::StorePair::open("negative");
    pair.load_left(BoundaryMode::Coarse);
    pair.load_right(BoundaryMode::Coarse);
    let mut normalization =
        Normalization::with_fixture_paths(pair.left_cursor_root(), pair.right_cursor_root());
    let (left_snapshot, right_snapshot) = bound_current(&pair, &mut normalization, "current");
    let plan = EquivalencePlan {
        limits: vec![7],
        observations: vec![ObservationScopePlan {
            harness_id: None,
            session_id: None,
            allowed_sources: None,
        }],
        ..EquivalencePlan::default()
    };
    let left_caps = capture_read_surfaces(
        &pair.left,
        Side::Left,
        &normalization,
        left_snapshot,
        "current",
        &plan,
    )
    .unwrap();
    let right_caps = capture_read_surfaces(
        &pair.right,
        Side::Right,
        &normalization,
        right_snapshot,
        "current",
        &plan,
    )
    .unwrap();
    compare_surfaces(&left_caps, &right_caps).expect("baseline captures match");

    let (surface_name, left_value) = left_caps
        .iter()
        .find(|(name, value)| {
            name.starts_with("observations.")
                && value
                    .get("observations")
                    .and_then(Value::as_array)
                    .is_some_and(|rows| rows.len() >= 2)
        })
        .cloned()
        .expect("an observation page with at least two rows");
    let baseline_right = right_caps
        .iter()
        .find(|(name, _)| name == &surface_name)
        .map(|(_, value)| value.clone())
        .expect("matching right surface");
    assert_values_equal(&surface_name, &left_value, &baseline_right);

    let rows = baseline_right
        .get("observations")
        .and_then(Value::as_array)
        .expect("observations array");
    let sensitive = rows[0]
        .get("event_id")
        .and_then(Value::as_str)
        .expect("synthetic row event ID")
        .to_owned();

    let mut missing = baseline_right.clone();
    missing["observations"].as_array_mut().unwrap().pop();
    let missing_error = compare_values(&surface_name, &left_value, &missing)
        .expect_err("missing row must be rejected");
    assert!(missing_error.location.ends_with(".observations"));
    assert!(missing_error.detail.contains("length"));
    assert!(!missing_error.to_string().contains(&sensitive));

    let mut duplicate = baseline_right.clone();
    let first = duplicate["observations"][0].clone();
    duplicate["observations"]
        .as_array_mut()
        .unwrap()
        .push(first);
    let duplicate_error = compare_values(&surface_name, &left_value, &duplicate)
        .expect_err("duplicate row must be rejected");
    assert!(duplicate_error.location.ends_with(".observations"));
    assert!(duplicate_error.detail.contains("length"));
    assert!(!duplicate_error.to_string().contains(&sensitive));

    let mut swapped = baseline_right.clone();
    swapped["observations"].as_array_mut().unwrap().swap(0, 1);
    let swapped_error = compare_values(&surface_name, &left_value, &swapped)
        .expect_err("swapped row order must be rejected");
    assert!(swapped_error.location.contains("observations[0]"));
    assert!(!swapped_error.to_string().contains(&sensitive));

    let mut mutated = right_caps.clone();
    let target = mutated
        .iter_mut()
        .find(|(name, _)| name == &surface_name)
        .expect("right surface");
    target.1 = swapped;
    let surface_error =
        compare_surfaces(&left_caps, &mutated).expect_err("surface capture must reject swap");
    assert!(surface_error.location.contains("observations"));
    assert!(!surface_error.to_string().contains(&sensitive));

    // Path normalization is scoped to the two configured fixture roots; all
    // other semantic tokens and ordering remain comparable.
    let left_path = json!({"path": format!("{}/same/file", pair.left_root.display())});
    let right_path = json!({"path": format!("{}/same/file", pair.right_root.display())});
    let canonical_left = normalization
        .canonicalize(Side::Left, &left_path, "fixture_path")
        .unwrap();
    let canonical_right = normalization
        .canonicalize(Side::Right, &right_path, "fixture_path")
        .unwrap();
    assert_values_equal("fixture_path", &canonical_left, &canonical_right);
    assert_eq!(
        canonical_left["path"],
        Value::String("<fixture>/same/file".into())
    );
    let different = json!({"path": "/not-the-fixture/other/file"});
    let canonical_different = normalization
        .canonicalize(Side::Right, &different, "fixture_path")
        .unwrap();
    assert!(compare_values("fixture_path", &canonical_left, &canonical_different).is_err());

    let unknown_snapshot = json!({"snapshot_id": 999_u64});
    assert!(
        normalization
            .canonicalize(Side::Left, &unknown_snapshot, "unknown_snapshot")
            .is_err()
    );
}

#[test]
fn v2_a03_scope_unauthorized_sources_and_workerless_results_never_leak() {
    let mut pair = fixture::StorePair::open("scope");
    pair.load_left(BoundaryMode::Coarse);
    pair.load_right(BoundaryMode::Fine);
    let mut normalization =
        Normalization::with_fixture_paths(pair.left_cursor_root(), pair.right_cursor_root());
    let (left_snapshot, right_snapshot) = bound_current(&pair, &mut normalization, "current");
    let allowed_a: BTreeSet<ExtensionId> = [source_a()].into_iter().collect();

    let scope_plan = EquivalencePlan {
        limits: vec![1, 7, 64],
        observations: vec![
            ObservationScopePlan {
                harness_id: None,
                session_id: None,
                allowed_sources: Some(allowed_a.clone()),
            },
            ObservationScopePlan {
                harness_id: Some(SOURCE_B.into()),
                session_id: None,
                allowed_sources: Some(allowed_a.clone()),
            },
        ],
        sessions: vec![
            SessionScopePlan {
                harness_id: None,
                allowed_sources: Some(allowed_a.clone()),
                include_roster: false,
            },
            SessionScopePlan {
                harness_id: Some(SOURCE_B.into()),
                allowed_sources: Some(allowed_a.clone()),
                include_roster: false,
            },
        ],
        projections: vec![
            projection_scope(
                HistoryProjection::WorkLog,
                None,
                None,
                None,
                None,
                Some(allowed_a.clone()),
            ),
            projection_scope(
                HistoryProjection::WorkLog,
                Some(SOURCE_B.into()),
                None,
                None,
                None,
                Some(allowed_a.clone()),
            ),
        ],
        usage: vec![
            UsageScopePlan {
                source_id: None,
                session_id: None,
                allowed_sources: Some(allowed_a.clone()),
                end_unix_ns: USAGE_END_NS,
            },
            UsageScopePlan {
                source_id: Some(source_b()),
                session_id: None,
                allowed_sources: Some(allowed_a.clone()),
                end_unix_ns: USAGE_END_NS,
            },
            UsageScopePlan {
                source_id: Some(source_a()),
                session_id: Some(SCOPE_SESSION.into()),
                allowed_sources: Some(allowed_a.clone()),
                end_unix_ns: USAGE_END_NS,
            },
        ],
        requests: vec![
            RequestScopePlan {
                source_id: None,
                session_id: None,
                allowed_sources: Some(allowed_a.clone()),
            },
            RequestScopePlan {
                source_id: Some(source_b()),
                session_id: None,
                allowed_sources: Some(allowed_a.clone()),
            },
            RequestScopePlan {
                source_id: Some(source_a()),
                session_id: None,
                allowed_sources: Some(allowed_a.clone()),
            },
        ],
        ..EquivalencePlan::default()
    };
    let (left_scope, _) = capture_pair(
        &pair,
        &normalization,
        "current",
        left_snapshot,
        right_snapshot,
        &scope_plan,
    );

    let allowed_observations = rows_for(&left_scope, "observations.scope0.", "observations");
    assert!(!allowed_observations.is_empty());
    assert!(
        allowed_observations
            .iter()
            .all(|row| row["harness_id"] == Value::String(SOURCE_A.into()))
    );
    let unauthorized_observations = rows_for(&left_scope, "observations.scope1.", "observations");
    assert!(unauthorized_observations.is_empty());

    let allowed_sessions = rows_for(&left_scope, "sessions.scope0.", "sessions");
    assert!(!allowed_sessions.is_empty());
    assert!(
        allowed_sessions
            .iter()
            .all(|row| row["harness_id"] == Value::String(SOURCE_A.into()))
    );
    let unauthorized_sessions = rows_for(&left_scope, "sessions.scope1.", "sessions");
    assert!(unauthorized_sessions.is_empty());

    let allowed_projection = rows_for(&left_scope, "projections.scope0.", "observations");
    assert!(!allowed_projection.is_empty());
    assert!(
        allowed_projection
            .iter()
            .all(|row| row["harness_id"] == Value::String(SOURCE_A.into()))
    );
    let unauthorized_projection = rows_for(&left_scope, "projections.scope1.", "observations");
    assert!(unauthorized_projection.is_empty());

    let allowed_requests = rows_for(&left_scope, "requests.scope0.", "pending");
    assert!(!allowed_requests.is_empty());
    assert!(
        allowed_requests
            .iter()
            .all(|row| row["owner"]["harness_id"] == Value::String(SOURCE_A.into()))
    );
    let unauthorized_requests = rows_for(&left_scope, "requests.scope1.", "pending");
    assert!(unauthorized_requests.is_empty());
    assert!(left_scope.iter().any(|(name, value)| {
        name.starts_with("requests.scope1.")
            && value.get("error").is_some_and(|kind| kind == "invalid")
    }));
    assert!(left_scope.iter().any(|(name, value)| {
        name == "usage.scope1" && value.get("error").is_some_and(|kind| kind == "invalid")
    }));
    assert!(left_scope.iter().any(|(name, value)| {
        name == "usage.scope0" && value.get("days").is_some_and(Value::is_array)
    }));
    assert!(left_scope.iter().any(|(name, value)| {
        name == "usage.scope2" && value.get("days").is_some_and(Value::is_array)
    }));

    // Allowing only source A must not return source B's identical session/usage data.
    let usage_query = UsageHistoryQuery {
        source_id: None,
        session_id: None,
        snapshot_id: Some(left_snapshot),
        end_unix_ns: USAGE_END_NS,
    };
    let all_usage = pair.left.query_usage_history(&usage_query, None).unwrap();
    let allowed_usage = pair
        .left
        .query_usage_history(&usage_query, Some(&allowed_a))
        .unwrap();
    assert_ne!(all_usage, allowed_usage);
    let denied_usage = pair
        .left
        .query_usage_history(
            &UsageHistoryQuery {
                source_id: Some(source_b()),
                ..usage_query.clone()
            },
            Some(&allowed_a),
        )
        .expect_err("unauthorized usage source must be denied");
    assert!(matches!(denied_usage, StoreError::Invalid(_)));
    let denied_request = pair
        .left
        .query_pending_requests(
            &RequestQuery {
                source_id: Some(source_b()),
                session_id: None,
                snapshot_id: Some(left_snapshot),
                after: None,
                limit: 7,
            },
            Some(&allowed_a),
        )
        .expect_err("unauthorized request source must be denied");
    assert!(matches!(denied_request, StoreError::Invalid(_)));

    // Scoped worker reads: exact worker and explicit workerless reads never merge.
    let worker_plan = EquivalencePlan {
        limits: vec![1, 7, 64],
        worker_sessions: vec![
            WorkerSessionScopePlan {
                harness_id: SOURCE_A.into(),
                session_id: SCOPE_SESSION.into(),
                worker_id: None,
            },
            WorkerSessionScopePlan {
                harness_id: SOURCE_A.into(),
                session_id: SCOPE_SESSION.into(),
                worker_id: Some("worker-a".into()),
            },
            WorkerSessionScopePlan {
                harness_id: SOURCE_A.into(),
                session_id: SCOPE_SESSION.into(),
                worker_id: Some("worker-b".into()),
            },
        ],
        worker_turns: vec![
            WorkerTurnScopePlan {
                harness_id: SOURCE_A.into(),
                session_id: SCOPE_SESSION.into(),
                turn_id: SCOPE_TURN.into(),
                worker_id: None,
            },
            WorkerTurnScopePlan {
                harness_id: SOURCE_A.into(),
                session_id: SCOPE_SESSION.into(),
                turn_id: SCOPE_TURN.into(),
                worker_id: Some("worker-a".into()),
            },
            WorkerTurnScopePlan {
                harness_id: SOURCE_A.into(),
                session_id: SCOPE_SESSION.into(),
                turn_id: SCOPE_TURN.into(),
                worker_id: Some("worker-b".into()),
            },
        ],
        projections: vec![
            projection_scope(
                HistoryProjection::WorkLog,
                Some(SOURCE_A.into()),
                Some(SCOPE_SESSION.into()),
                Some(SCOPE_TURN.into()),
                Some(None),
                Some(all_sources()),
            ),
            projection_scope(
                HistoryProjection::WorkLog,
                Some(SOURCE_A.into()),
                Some(SCOPE_SESSION.into()),
                Some(SCOPE_TURN.into()),
                Some(Some("worker-a".into())),
                Some(all_sources()),
            ),
            projection_scope(
                HistoryProjection::WorkLog,
                Some(SOURCE_B.into()),
                Some(SCOPE_SESSION.into()),
                Some(SCOPE_TURN.into()),
                Some(None),
                Some(allowed_a.clone()),
            ),
        ],
        ..EquivalencePlan::default()
    };
    let (worker_caps, _) = capture_pair(
        &pair,
        &normalization,
        "current",
        left_snapshot,
        right_snapshot,
        &worker_plan,
    );

    let assert_worker_pages = |prefix: &str, expected: Option<&str>| {
        let rows = rows_for(&worker_caps, prefix, "observations");
        assert!(!rows.is_empty(), "scope rows should exist for {prefix}");
        for row in rows {
            let worker = row["identity"]["worker_id"].as_str();
            assert_eq!(worker, expected, "worker leakage in {prefix}");
        }
    };
    assert_worker_pages("worker_sessions.scope0.", None);
    assert_worker_pages("worker_sessions.scope1.", Some("worker-a"));
    assert_worker_pages("worker_sessions.scope2.", Some("worker-b"));
    assert_worker_pages("worker_turns.scope0.", None);
    assert_worker_pages("worker_turns.scope1.", Some("worker-a"));
    assert_worker_pages("worker_turns.scope2.", Some("worker-b"));
    assert_worker_pages("projections.scope0.", None);
    assert_worker_pages("projections.scope1.", Some("worker-a"));
    let unauthorized_worker_projection =
        rows_for(&worker_caps, "projections.scope2.", "observations");
    assert!(unauthorized_worker_projection.is_empty());

    // A direct workerless call also never sees a worker record, and each exact
    // worker differs from the others.
    let workerless_query = ObservationQuery {
        harness_id: Some(SOURCE_A.into()),
        session_id: Some(SCOPE_SESSION.into()),
        before: None,
        snapshot_id: Some(left_snapshot),
        limit: 64,
    };
    let workerless_page = pair
        .left
        .query_worker_observations(&workerless_query, None)
        .unwrap();
    assert!(!workerless_page.observations.is_empty());
    assert!(
        workerless_page
            .observations
            .iter()
            .all(|row| row.identity.worker_id.is_none())
    );
    let worker_a_page = pair
        .left
        .query_worker_observations(&workerless_query, Some("worker-a"))
        .unwrap();
    assert!(
        worker_a_page
            .observations
            .iter()
            .all(|row| row.identity.worker_id.as_deref() == Some("worker-a"))
    );
    assert_ne!(
        serde_json::to_value(&workerless_page).unwrap(),
        serde_json::to_value(&worker_a_page).unwrap()
    );

    // Exact turn rows span all workers, while the workerless turn never leaks one.
    let workerless_turn = pair
        .left
        .query_worker_turn_observations(&workerless_query, SCOPE_TURN, None)
        .unwrap();
    assert!(
        workerless_turn
            .observations
            .iter()
            .all(|row| row.identity.worker_id.is_none())
    );
    let turn_page = pair
        .left
        .query_turn_observations(&workerless_query, SCOPE_TURN)
        .unwrap();
    assert!(
        turn_page
            .observations
            .iter()
            .any(|row| row.identity.worker_id.is_none())
    );
    assert!(
        turn_page
            .observations
            .iter()
            .any(|row| row.identity.worker_id.as_deref() == Some("worker-a"))
    );
    assert!(
        turn_page
            .observations
            .iter()
            .any(|row| row.identity.worker_id.as_deref() == Some("worker-b"))
    );
}

#[test]
fn v2_a03_revision_old_snapshot_sees_pre_correction_and_current_sees_correction() {
    let mut pair = fixture::StorePair::open("revision");
    let mut normalization =
        Normalization::with_fixture_paths(pair.left_cursor_root(), pair.right_cursor_root());
    pair.phase1_left(BoundaryMode::Coarse);
    pair.phase1_right(BoundaryMode::Fine);

    let (left_initial, right_initial) = bound_current(&pair, &mut normalization, "initial");
    let mut plan = default_plan();
    // session_roster_preview has no snapshot parameter and always reads current.
    plan.include_roster_preview = false;
    let (initial_left, initial_right) = capture_pair(
        &pair,
        &normalization,
        "initial",
        left_initial,
        right_initial,
        &plan,
    );

    // Save one cursor from each paged surface before the append.
    let left_first_observations = pair
        .left
        .query_observations(&ObservationQuery {
            harness_id: None,
            session_id: None,
            before: None,
            snapshot_id: Some(left_initial),
            limit: 7,
        })
        .unwrap();
    let right_first_observations = pair
        .right
        .query_observations(&ObservationQuery {
            harness_id: None,
            session_id: None,
            before: None,
            snapshot_id: Some(right_initial),
            limit: 7,
        })
        .unwrap();
    let left_observation_cursor = left_first_observations
        .older_position()
        .expect("initial observations have another page");
    let right_observation_cursor = right_first_observations
        .older_position()
        .expect("initial right observations have another page");

    let mut left_session_query = SessionQuery::latest(7);
    left_session_query.snapshot_id = Some(left_initial);
    let left_first_sessions = pair.left.query_sessions(&left_session_query).unwrap();
    let left_session_cursor = left_first_sessions
        .next_before
        .clone()
        .expect("initial roster has another page");
    let mut right_session_query = SessionQuery::latest(7);
    right_session_query.snapshot_id = Some(right_initial);
    let right_first_sessions = pair.right.query_sessions(&right_session_query).unwrap();
    let right_session_cursor = right_first_sessions
        .next_before
        .clone()
        .expect("initial right roster has another page");

    let left_request_query = RequestQuery {
        source_id: None,
        session_id: None,
        snapshot_id: Some(left_initial),
        after: None,
        limit: 7,
    };
    let left_first_requests = pair
        .left
        .query_pending_requests(&left_request_query, None)
        .unwrap()
        .expect("ready left request index");
    let left_request_cursor = left_first_requests
        .next
        .clone()
        .expect("initial left requests have another page");
    let right_request_query = RequestQuery {
        source_id: None,
        session_id: None,
        snapshot_id: Some(right_initial),
        after: None,
        limit: 7,
    };
    let right_first_requests = pair
        .right
        .query_pending_requests(&right_request_query, None)
        .unwrap()
        .expect("ready right request index");
    let right_request_cursor = right_first_requests
        .next
        .clone()
        .expect("initial right requests have another page");

    let left_projection_query = ObservationQuery {
        harness_id: None,
        session_id: None,
        before: None,
        snapshot_id: Some(left_initial),
        limit: 7,
    };
    let left_first_projection = pair
        .left
        .query_projected_history(
            &left_projection_query,
            &HistoryProjection::WorkLog,
            None,
            None,
            None,
        )
        .unwrap();
    let left_projection_cursor = left_first_projection
        .older_position()
        .expect("initial left work log has another page");
    let right_projection_query = ObservationQuery {
        harness_id: None,
        session_id: None,
        before: None,
        snapshot_id: Some(right_initial),
        limit: 7,
    };
    let right_first_projection = pair
        .right
        .query_projected_history(
            &right_projection_query,
            &HistoryProjection::WorkLog,
            None,
            None,
            None,
        )
        .unwrap();
    let right_projection_cursor = right_first_projection
        .older_position()
        .expect("initial right work log has another page");

    // Append the correction and late rows.
    pair.phase2_left(BoundaryMode::Coarse);
    pair.phase2_right(BoundaryMode::Fine);
    let (left_current, right_current) = bound_current(&pair, &mut normalization, "after_append");
    assert_ne!(left_initial, left_current);
    assert_ne!(right_initial, right_current);

    let (current_left, current_right) = capture_pair(
        &pair,
        &normalization,
        "after_append",
        left_current,
        right_current,
        &plan,
    );
    assert!(compare_surfaces(&initial_left, &current_left).is_err());
    assert!(compare_surfaces(&initial_left, &current_right).is_err());

    let assert_revision_semantics =
        |store: &Store, old_snapshot: ReadSnapshot, new_snapshot: ReadSnapshot| {
            let old_observations = store
                .query_observations(&ObservationQuery {
                    harness_id: Some(SOURCE_A.into()),
                    session_id: Some(fixture::CORR_SESSION.into()),
                    before: None,
                    snapshot_id: Some(old_snapshot),
                    limit: 64,
                })
                .unwrap();
            assert_eq!(old_observations.observations.len(), 1);
            assert_eq!(old_observations.observations[0].revision, 0);
            assert!(matches!(
                old_observations.observations[0].kind,
                ObservationKind::Lifecycle { ref state, .. } if state == "running"
            ));

            let current_observations = store
                .query_observations(&ObservationQuery {
                    harness_id: Some(SOURCE_A.into()),
                    session_id: Some(fixture::CORR_SESSION.into()),
                    before: None,
                    snapshot_id: Some(new_snapshot),
                    limit: 64,
                })
                .unwrap();
            assert_eq!(current_observations.observations.len(), 2);
            assert!(
                current_observations
                    .observations
                    .iter()
                    .any(|row| row.revision == 1)
            );
            assert!(current_observations.observations.iter().any(|row| {
                row.revision == 1
                    && matches!(
                        row.kind,
                        ObservationKind::Lifecycle { ref state, ref reason_code }
                            if state == "failed" && reason_code.as_deref() == Some("boom")
                    )
            }));

            let old_projection = store
                .query_projected_history(
                    &ObservationQuery {
                        harness_id: Some(SOURCE_A.into()),
                        session_id: Some(fixture::CORR_SESSION.into()),
                        before: None,
                        snapshot_id: Some(old_snapshot),
                        limit: 64,
                    },
                    &HistoryProjection::WorkflowAlerts,
                    None,
                    None,
                    None,
                )
                .unwrap();
            assert_eq!(old_projection.observations.len(), 1);
            assert_eq!(old_projection.observations[0].revision, 0);
            assert!(matches!(
                old_projection.observations[0].kind,
                ObservationKind::Lifecycle { ref state, .. } if state == "running"
            ));

            let new_projection = store
                .query_projected_history(
                    &ObservationQuery {
                        harness_id: Some(SOURCE_A.into()),
                        session_id: Some(fixture::CORR_SESSION.into()),
                        before: None,
                        snapshot_id: Some(new_snapshot),
                        limit: 64,
                    },
                    &HistoryProjection::WorkflowAlerts,
                    None,
                    None,
                    None,
                )
                .unwrap();
            assert_eq!(new_projection.observations.len(), 1);
            assert_eq!(new_projection.observations[0].revision, 1);
            assert!(matches!(
                new_projection.observations[0].kind,
                ObservationKind::Lifecycle { ref state, .. } if state == "failed"
            ));
        };
    assert_revision_semantics(&pair.left, left_initial, left_current);
    assert_revision_semantics(&pair.right, right_initial, right_current);

    // The old snapshot remains exactly as stable after the append across all surfaces.
    let old_left = capture_read_surfaces(
        &pair.left,
        Side::Left,
        &normalization,
        left_initial,
        "initial",
        &plan,
    )
    .unwrap();
    let old_right = capture_read_surfaces(
        &pair.right,
        Side::Right,
        &normalization,
        right_initial,
        "initial",
        &plan,
    )
    .unwrap();
    compare_surfaces(&old_left, &old_right).expect("old snapshots match across stores");
    compare_surfaces(&initial_left, &old_left).expect("left old snapshot is immutable");
    compare_surfaces(&initial_right, &old_right).expect("right old snapshot is immutable");

    // Old cursors captured before the append still continue under the old snapshot.
    let left_old_observations_page = pair
        .left
        .query_observations(&ObservationQuery {
            harness_id: None,
            session_id: None,
            before: Some(left_observation_cursor),
            snapshot_id: Some(left_initial),
            limit: 7,
        })
        .unwrap();
    let right_old_observations_page = pair
        .right
        .query_observations(&ObservationQuery {
            harness_id: None,
            session_id: None,
            before: Some(right_observation_cursor),
            snapshot_id: Some(right_initial),
            limit: 7,
        })
        .unwrap();
    for page in [&left_old_observations_page, &right_old_observations_page] {
        assert!(page.snapshot_id != left_current && page.snapshot_id != right_current);
        assert!(page.observations.iter().all(|row| {
            row.identity.session_id.as_deref() != Some(LATE_SESSION)
                && !(row.event_id.ends_with("-corr") && row.revision == 1)
        }));
    }
    let left_old_observations_value = capture_serialized(
        Side::Left,
        &normalization,
        "old_cursor.observations.left",
        &left_old_observations_page,
    )
    .unwrap();
    let right_old_observations_value = capture_serialized(
        Side::Right,
        &normalization,
        "old_cursor.observations.right",
        &right_old_observations_page,
    )
    .unwrap();
    assert_eq!(
        left_old_observations_value["snapshot_id"],
        Value::String("snapshot:initial".into())
    );
    assert_values_equal(
        "old_cursor.observations",
        &left_old_observations_value,
        &right_old_observations_value,
    );

    let left_old_sessions_page = pair
        .left
        .query_sessions(&SessionQuery {
            harness_id: None,
            limit: 7,
            snapshot_id: Some(left_initial),
            before: Some(left_session_cursor),
            session_keys: None,
        })
        .unwrap();
    let right_old_sessions_page = pair
        .right
        .query_sessions(&SessionQuery {
            harness_id: None,
            limit: 7,
            snapshot_id: Some(right_initial),
            before: Some(right_session_cursor),
            session_keys: None,
        })
        .unwrap();
    assert!(
        left_old_sessions_page
            .sessions
            .iter()
            .all(|row| row.session_id != LATE_SESSION)
    );
    assert!(
        right_old_sessions_page
            .sessions
            .iter()
            .all(|row| row.session_id != LATE_SESSION)
    );
    let left_sessions_value = capture_serialized(
        Side::Left,
        &normalization,
        "old_cursor.sessions.left",
        &session_page_view(&left_old_sessions_page),
    )
    .unwrap();
    let right_sessions_value = capture_serialized(
        Side::Right,
        &normalization,
        "old_cursor.sessions.right",
        &session_page_view(&right_old_sessions_page),
    )
    .unwrap();
    assert_values_equal(
        "old_cursor.sessions",
        &left_sessions_value,
        &right_sessions_value,
    );

    let left_old_requests_page = pair
        .left
        .query_pending_requests(
            &RequestQuery {
                source_id: None,
                session_id: None,
                snapshot_id: Some(left_initial),
                after: Some(left_request_cursor),
                limit: 7,
            },
            None,
        )
        .unwrap()
        .expect("left old request cursor page");
    let right_old_requests_page = pair
        .right
        .query_pending_requests(
            &RequestQuery {
                source_id: None,
                session_id: None,
                snapshot_id: Some(right_initial),
                after: Some(right_request_cursor),
                limit: 7,
            },
            None,
        )
        .unwrap()
        .expect("right old request cursor page");
    assert!(
        left_old_requests_page
            .pending
            .iter()
            .all(|row| row.owner.session_id != LATE_SESSION)
    );
    assert!(
        right_old_requests_page
            .pending
            .iter()
            .all(|row| row.owner.session_id != LATE_SESSION)
    );
    let left_requests_value = capture_serialized(
        Side::Left,
        &normalization,
        "old_cursor.requests.left",
        &request_page_view(&left_old_requests_page),
    )
    .unwrap();
    let right_requests_value = capture_serialized(
        Side::Right,
        &normalization,
        "old_cursor.requests.right",
        &request_page_view(&right_old_requests_page),
    )
    .unwrap();
    assert_values_equal(
        "old_cursor.requests",
        &left_requests_value,
        &right_requests_value,
    );

    let left_old_projection_page = pair
        .left
        .query_projected_history(
            &ObservationQuery {
                harness_id: None,
                session_id: None,
                before: Some(left_projection_cursor),
                snapshot_id: Some(left_initial),
                limit: 7,
            },
            &HistoryProjection::WorkLog,
            None,
            None,
            None,
        )
        .unwrap();
    let right_old_projection_page = pair
        .right
        .query_projected_history(
            &ObservationQuery {
                harness_id: None,
                session_id: None,
                before: Some(right_projection_cursor),
                snapshot_id: Some(right_initial),
                limit: 7,
            },
            &HistoryProjection::WorkLog,
            None,
            None,
            None,
        )
        .unwrap();
    for page in [&left_old_projection_page, &right_old_projection_page] {
        assert!(page.observations.iter().all(|row| {
            row.identity.session_id.as_deref() != Some(LATE_SESSION)
                && !(row.event_id.ends_with("-corr") && row.revision == 1)
        }));
    }
    let left_projection_value = capture_serialized(
        Side::Left,
        &normalization,
        "old_cursor.projection.left",
        &left_old_projection_page,
    )
    .unwrap();
    let right_projection_value = capture_serialized(
        Side::Right,
        &normalization,
        "old_cursor.projection.right",
        &right_old_projection_page,
    )
    .unwrap();
    assert_values_equal(
        "old_cursor.projection",
        &left_projection_value,
        &right_projection_value,
    );
}

#[test]
fn v2_a03_unknown_incomplete_usage_cannot_equal_zero() {
    let mut pair = fixture::StorePair::open("unknown");
    let make_batch = |source: &str, input_tokens: Option<u64>, next: &str| {
        let row = StoredObservation {
            event_id: "fixture-event-usage-unknown".into(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some("session-unknown".into()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: BASE_TIME_NS + 1_000,
            kind: StoredObservationKind::Usage {
                input_tokens,
                output_tokens: Some(5),
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: None,
            },
        };
        ObservationBatch::new_deterministic(source, None, next, vec![row]).unwrap()
    };
    let left_batch = make_batch(SOURCE_A, None, "unknown-left");
    let right_batch = make_batch(SOURCE_A, Some(0), "unknown-right");
    assert_eq!(
        pair.left.commit_batch(&left_batch).unwrap(),
        CommitOutcome::Committed { inserted: 1 }
    );
    assert_eq!(
        pair.right.commit_batch(&right_batch).unwrap(),
        CommitOutcome::Committed { inserted: 1 }
    );
    let mut normalization = Normalization::new();
    let (left_snapshot, right_snapshot) = bound_current(&pair, &mut normalization, "current");

    let left_query = UsageHistoryQuery {
        source_id: None,
        session_id: None,
        snapshot_id: Some(left_snapshot),
        end_unix_ns: USAGE_END_NS,
    };
    let right_query = UsageHistoryQuery {
        source_id: None,
        session_id: None,
        snapshot_id: Some(right_snapshot),
        end_unix_ns: USAGE_END_NS,
    };
    let left_page = pair.left.query_usage_history(&left_query, None).unwrap();
    let right_page = pair.right.query_usage_history(&right_query, None).unwrap();
    let left_day = left_page
        .days
        .iter()
        .find(|day| day.native.reports == 1)
        .expect("left usage day");
    let right_day = right_page
        .days
        .iter()
        .find(|day| day.native.reports == 1)
        .expect("right usage day");
    assert_eq!(left_day.native.reports, 1);
    assert_eq!(right_day.native.reports, 1);
    assert_eq!(left_day.native.input_tokens, None);
    assert_eq!(right_day.native.input_tokens.as_deref(), Some("0"));
    assert_eq!(left_day.native.total_tokens, None);
    assert_eq!(right_day.native.total_tokens, None);
    assert_eq!(left_day.native.output_tokens.as_deref(), Some("5"));
    assert_eq!(right_day.native.output_tokens.as_deref(), Some("5"));

    let plan = EquivalencePlan {
        limits: vec![64],
        usage: vec![UsageScopePlan {
            source_id: None,
            session_id: None,
            allowed_sources: None,
            end_unix_ns: USAGE_END_NS,
        }],
        ..EquivalencePlan::default()
    };
    let left_caps = capture_read_surfaces(
        &pair.left,
        Side::Left,
        &normalization,
        left_snapshot,
        "current",
        &plan,
    )
    .unwrap();
    let right_caps = capture_read_surfaces(
        &pair.right,
        Side::Right,
        &normalization,
        right_snapshot,
        "current",
        &plan,
    )
    .unwrap();
    let mismatch = compare_surfaces(&left_caps, &right_caps)
        .expect_err("unknown and zero usage must not compare equal");
    assert!(
        mismatch.location.starts_with("usage.scope0.days[")
            && mismatch.location.ends_with(".input_tokens"),
        "unexpected mismatch {mismatch}"
    );
    assert_eq!(mismatch.detail, "value kind differs");
    assert!(!mismatch.to_string().contains("null"));
    assert!(!mismatch.to_string().contains("\"0\""));
}
