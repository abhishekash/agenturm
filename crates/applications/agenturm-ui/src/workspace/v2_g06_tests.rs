//! G06 storage settings: profile, measured usage, cleanup preview and safety states.
//!
//! These tests are black-box at the Workspace boundary with synthetic typed
//! storage views and results, matching the app adapter contract without touching
//! an operator database or provider file.

use super::tests::{press, workspace_text};
use super::*;
use crate::{
    StorageAccess, StorageAgeLimit, StorageBudgetPressure, StorageByteLimit,
    StorageCleanupCategory, StorageCleanupCoverage, StorageCleanupPolicyCategory,
    StorageCleanupPreview, StorageCleanupProtection, StorageCleanupQuery, StorageFileView,
    StorageFiles, StorageHumanBytes, StorageLimitOrigin, StorageLimits, StorageLogicalEstimate,
    StorageMaintenance, StoragePolicy, StoragePressure, StorageProfileKind, StorageProfileState,
    StorageProtected, StorageProtectedComponent, StorageProtectionDimension,
    StorageProtectionState, StorageReplayOverhead, StorageSavedPreferences,
    StorageSavedPreferencesState, StorageSettingsQuery, StorageSettingsView, StorageStatusKind,
    StorageUsage,
};
use std::collections::BTreeMap;

const SCOPE: &str = "/synthetic/state/history.sqlite";
const MIB: u64 = 1024 * 1024;
const DAY_NS: u64 = 86_400_000_000_000;

fn byte_limit(bytes: u64, mib: &str, origin: StorageLimitOrigin) -> StorageByteLimit {
    StorageByteLimit {
        bytes: Some(bytes),
        mib: Some(mib.into()),
        unlimited: Some(false),
        origin: Some(origin),
        reason: None,
    }
}

fn age_limit(age_ns: u64, human: &str, origin: StorageLimitOrigin) -> StorageAgeLimit {
    StorageAgeLimit {
        age_ns: Some(age_ns),
        human: Some(human.into()),
        unlimited: Some(false),
        origin: Some(origin),
        reason: None,
    }
}

fn component(bytes: u64, mib: &str) -> StorageProtectedComponent {
    StorageProtectedComponent {
        bytes: Some(bytes),
        mib: Some(mib.into()),
        present: Some(true),
        reason: None,
    }
}

fn balanced_view() -> StorageSettingsView {
    let profile = StorageLimitOrigin::Profile;
    let policy = StoragePolicy {
        state: StorageProfileState::ProfileSelected,
        managed: Some(true),
        profile: Some(StorageProfileKind::Balanced),
        version: Some(1),
        reason: None,
        limits: StorageLimits {
            max_bytes: byte_limit(500 * MIB, "500.000 MiB", profile),
            operations: age_limit(7 * DAY_NS, "7 days", profile),
            telemetry: age_limit(72 * 60 * 60 * 1_000_000_000, "72 hours", profile),
            host_detail: age_limit(6 * 60 * 60 * 1_000_000_000, "6 hours", profile),
            summaries: age_limit(180 * DAY_NS, "180 days", profile),
            daily_totals: age_limit(365 * DAY_NS, "365 days", profile),
        },
        protected_categories: vec!["saved_tasks".into(), "pinned_evidence".into()],
    };
    let file = |bytes: u64, allocated: u64| StorageFileView {
        present: Some(true),
        bytes: Some(bytes),
        allocated_bytes: Some(allocated),
        reason: None,
    };
    let files = StorageFiles {
        main: file(1_048_576, 1_048_576),
        wal: file(0, 0),
        shm: file(32_768, 32_768),
        sidecars: BTreeMap::new(),
    };
    let usage = StorageUsage {
        raw_allocation_bytes: Some(1_048_576),
        raw_allocation_reason: None,
        disk_allocated_bytes: Some(2_097_152),
        disk_allocated_reason: None,
        main_file_bytes: Some(1_048_576),
        wal_file_bytes: Some(0),
        shm_file_bytes: Some(32_768),
        sidecar_bytes: Some(0),
        sqlite_page_bytes: Some(65_536),
        used_page_bytes: Some(16_384),
        free_page_bytes: Some(49_152),
        page_reason: None,
        physical_savings_bytes: None,
        physical_savings_reason: Some("physical savings need a compaction plan".into()),
        active_sqlite_page_bytes: Some(65_536),
        active_used_page_bytes: Some(16_384),
        reusable_pages: Some(2),
        reusable_page_bytes: Some(8_192),
        includes_wal_frames: Some(true),
        active_reason: None,
        active_note: "Read-only estimate from the current schema".into(),
        human: StorageHumanBytes {
            raw_allocation: Some("1.000 MiB".into()),
            disk_allocated: Some("2.000 MiB".into()),
            main_file: Some("1.000 MiB".into()),
            wal_file: Some("0.000 MiB".into()),
            shm_file: Some("0.031 MiB".into()),
            known_sidecars: Some("0.000 MiB".into()),
            sqlite_pages: Some("0.063 MiB".into()),
            used_pages: Some("0.016 MiB".into()),
            reusable_pages: Some("0.008 MiB".into()),
            known_protected: Some("0.004 MiB".into()),
        },
    };
    let protected = StorageProtected {
        known_protected_bytes: Some(4_096),
        reason: None,
        complete: true,
        coverage_reason: None,
        subset_of_physical_total: true,
        saved_tasks: component(4_096, "0.004 MiB"),
        review_state: component(0, "0.000 MiB"),
        desktop_attention_state: component(0, "0.000 MiB"),
        pinned_evidence: component(0, "0.000 MiB"),
        physical_complete: true,
        physical_reason: None,
        logical_complete: true,
        logical_reason: None,
        protected_complete: true,
        protected_reason: None,
    };
    StorageSettingsView {
        scope: SCOPE.into(),
        status: StorageStatusKind::Ok,
        status_reason: None,
        user_version: Some(1),
        journal_mode: Some("wal".into()),
        sqlite_page_bytes: Some(65_536),
        page_size: Some(4_096),
        page_count: Some(16),
        free_pages: Some(12),
        used_pages: Some(4),
        database_read_only: Some(false),
        access: StorageAccess::Ready,
        access_reason: None,
        maintenance: StorageMaintenance {
            active: false,
            state: None,
            cutoff_unix_ns: None,
            batches_committed: None,
            removed_observations: None,
            reason: None,
        },
        policy,
        saved_preferences: StorageSavedPreferences {
            state: StorageSavedPreferencesState::Valid,
            profile: Some(StorageProfileKind::Balanced),
            max_bytes: byte_limit(500 * MIB, "500.00", StorageLimitOrigin::Profile),
            pressure: StorageBudgetPressure {
                level: StoragePressure::Normal,
                measured_bytes: Some(0),
                budget_bytes: Some(500 * MIB),
                overage_bytes: Some(0),
                reason: None,
            },
        },
        files,
        usage,
        protected,
        cleanup_preview: None,
    }
}

fn cleanup_preview(view: &StorageSettingsView) -> StorageCleanupPreview {
    let dimension =
        |state: StorageProtectionState, eligible: bool, matched: u64| StorageProtectionDimension {
            state,
            verified: state != StorageProtectionState::Unknown,
            eligible,
            matched_records: matched,
            observed_objects: Some(matched),
            reason: None,
        };
    let category = |scanned: u64, eligible: u64| StorageCleanupCategory {
        policy_applies: true,
        age_limit_ns: Some(7 * DAY_NS),
        cutoff_unix_ns: Some(1_600_000_000_000_000_000),
        origin: Some(StorageLimitOrigin::Profile),
        scanned_records: scanned,
        eligible_records: eligible,
        protected_records: 2,
        unknown_protection_records: 1,
        retained_records: 7,
        eligible_row_bytes_estimate: 4_096,
        partial: false,
        reason: None,
    };
    let mut limits = BTreeMap::new();
    limits.insert(
        "operations".into(),
        StorageCleanupPolicyCategory {
            age_limit_ns: Some(7 * DAY_NS),
            cutoff_unix_ns: Some(1_600_000_000_000_000_000),
            unlimited: Some(false),
            origin: Some(StorageLimitOrigin::Profile),
            policy_applies: true,
            reason: None,
        },
    );
    let mut categories = BTreeMap::new();
    categories.insert("operations".into(), category(20, 10));
    StorageCleanupPreview {
        scope: view.scope.clone(),
        status: StorageStatusKind::Ok,
        reason: None,
        dry_run: true,
        read_only: true,
        evaluated_at_unix_ns: Some(1_700_000_000_000_000_000),
        snapshot_present: Some(true),
        snapshot_read_only: Some(true),
        snapshot_user_version: Some(1),
        snapshot_journal_mode: Some("wal".into()),
        history_snapshot_id: Some("r1:7:42".into()),
        receipt_watermark: Some(12),
        existing_retention_cutoff_unix_ns: Some(1_600_000_000_000_000_000),
        minimum_snapshot_id: Some("r1:7:41".into()),
        snapshot_reason: None,
        profile_state: StorageProfileState::ProfileSelected,
        managed: Some(true),
        profile: Some(StorageProfileKind::Balanced),
        version: Some(1),
        policy_reason: None,
        max_bytes: Some(500 * MIB),
        max_bytes_origin: Some(StorageLimitOrigin::Profile),
        limits,
        protection: StorageCleanupProtection {
            saved_tasks: dimension(StorageProtectionState::VerifiedPresent, true, 2),
            pinned_evidence: dimension(StorageProtectionState::VerifiedClear, false, 0),
            unresolved: dimension(StorageProtectionState::Unknown, false, 1),
            complete: false,
            record_protection_verified: true,
            coverage_reason: Some("unresolved protection records remain".into()),
        },
        coverage: StorageCleanupCoverage {
            complete: true,
            scan_complete: true,
            counts_partial: false,
            protection_complete: false,
            reason: None,
            pages_scanned: 8,
            records_scanned: 20,
            page_size: 64,
            max_pages: 8,
            max_records: 512,
            truncated: false,
        },
        categories,
        logical_estimate: StorageLogicalEstimate {
            scanned_records: 20,
            eligible_records: 10,
            protected_records: 2,
            unknown_protection_records: 1,
            retained_records: 7,
            unknown_category_records: 0,
            eligible_row_bytes_estimate: 4_096,
            partial: false,
            note: "Logical estimate only; no deletion".into(),
        },
        physical_savings_bytes: None,
        physical_savings_reason: Some("dry-run reports no physical savings estimate".into()),
        replay_overhead: StorageReplayOverhead {
            receipts_retained: true,
            request_receipts_note: "Request receipts remain evidence".into(),
            retired_identity_rows_per_eligible_record: 1,
            estimated_retired_identity_rows_added: 10,
            partial: false,
            telemetry_payload_note: "Telemetry payloads remain immutable".into(),
            note: "Replay overhead is estimated".into(),
        },
    }
}

fn request_kind(request: &WorkspaceRequest) -> &'static str {
    match request {
        WorkspaceRequest::Work(WorkCommand::StorageSettings(_)) => "storage status",
        WorkspaceRequest::Work(WorkCommand::PreviewStorageCleanup(_)) => "cleanup preview",
        WorkspaceRequest::Work(WorkCommand::ChangeStorageProfile { .. }) => "profile change",
        WorkspaceRequest::Work(_) => "other work",
        WorkspaceRequest::Sessions(_) | WorkspaceRequest::SessionsIfChanged => "session refresh",
        _ => "other workspace request",
    }
}

fn storage_workbench(workspace: &mut Workspace, view: StorageSettingsView) {
    workspace.work = Some(Workbench::new(
        WorkResult::StorageSettings {
            view: Box::new(view),
            expected_policy: None,
            expected_saved_preferences: None,
        },
        None,
    ));
}

fn open_storage_from_palette(
    workspace: &mut Workspace,
    sender: &mpsc::Sender<WorkspaceRequest>,
    requests: &mpsc::Receiver<WorkspaceRequest>,
    view: StorageSettingsView,
) {
    workspace.open_palette();
    let entries = workspace.palette.entries();
    let entry = entries
        .iter()
        .find(|entry| entry.label == "Storage settings")
        .expect("command palette exposes Storage settings");
    assert_eq!(entry.group, "SETTINGS");
    assert!(entry.enabled);
    workspace.run_action(sender, keymap::id::STORAGE_SETTINGS);
    match requests.try_recv().expect("storage settings request") {
        WorkspaceRequest::Work(WorkCommand::StorageSettings(query)) => {
            assert_eq!(
                query,
                StorageSettingsQuery {
                    scope: None,
                    expected_policy: None,
                    expected_saved_preferences: None,
                }
            );
        }
        other => panic!("unexpected open request: {}", request_kind(&other)),
    }
    workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::StorageSettings {
        view: Box::new(view),
        expected_policy: None,
        expected_saved_preferences: None,
    })));
}

fn line_with<'a>(text: &'a str, needle: &str) -> &'a str {
    text.lines()
        .find(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("missing line containing {needle:?} in:\n{text}"))
}

#[test]
fn v2_g06_status() {
    let mut workspace = Workspace::new();
    let view = balanced_view();
    let mut measured_again = view.saved_preferences.clone();
    measured_again.pressure.level = StoragePressure::AtLimit;
    measured_again.pressure.measured_bytes = Some(500 * MIB);
    assert!(
        view.saved_preferences.same_selection(&measured_again),
        "measurement changes must not make an unchanged saved preference stale"
    );
    storage_workbench(&mut workspace, view);
    let (sender, _requests) = mpsc::channel();
    assert!(!press(&mut workspace, &sender, KeyCode::Char('#')));
    let text = workspace_text(&mut workspace, 420, 70);

    assert!(text.contains("Agenturm / Storage settings"), "{text}");
    assert!(
        text.contains("Storage: status ok · access ready (no restriction) · read-only false"),
        "{text}"
    );
    assert!(
        text.contains(
            "Profile: state profile_selected · selected balanced · managed true · version 1"
        ),
        "{text}"
    );
    assert!(
        text.contains("Max bytes: 524288000 bytes (500.000 MiB) · origin profile · pressure: within_budget · usage window: 4/16 pages · journal wal"),
        "{text}"
    );
    assert!(
        text.contains("Retention limits: operations 604800000000000 ns (7 days) · origin profile · telemetry 259200000000000 ns (72 hours) · origin profile · host detail 21600000000000 ns (6 hours) · origin profile · summaries 15552000000000000 ns (180 days) · origin profile · daily totals 31536000000000000 ns (365 days) · origin profile"),
        "{text}"
    );
    assert!(
        text.contains("Usage (measured): raw allocation 1048576 bytes (1.000 MiB) · disk allocated 2097152 bytes (2.000 MiB)"),
        "{text}"
    );
    assert!(
        text.contains("Files: main 1048576 bytes (1.000 MiB) · WAL 0 bytes (0.000 MiB) · SHM 32768 bytes (0.031 MiB) · known sidecars 0.000 MiB"),
        "{text}"
    );
    assert!(
        text.contains("Active logical: SQLite pages 65536 bytes (0.063 MiB) · used pages 16384 bytes (0.016 MiB) · reusable pages 2 pages / 8192 bytes (0.008 MiB)"),
        "{text}"
    );
    assert!(
        text.contains("Protected categories: saved_tasks, pinned_evidence · data: 4096 bytes (0.004 MiB) · coverage complete (no reason) · subset of physical total true"),
        "{text}"
    );
    assert!(
        text.contains("Cleanup preview not loaded · dry run only, no deletion"),
        "{text}"
    );
    assert!(
        text.contains(
            "Down/Up choose  Enter stage preference  # details  Esc back  P preview  R refresh"
        ),
        "{text}"
    );

    // CLI counters and pressure states keep the same units.
    for (raw, max, unlimited, pressure) in [
        (Some(500 * MIB), Some(500 * MIB), false, "at_limit"),
        (Some(501 * MIB), Some(500 * MIB), false, "over_budget"),
        (Some(10 * MIB), None, true, "unlimited"),
        (None, Some(500 * MIB), false, "unknown"),
    ] {
        let mut view = balanced_view();
        view.usage.raw_allocation_bytes = raw;
        view.policy.limits.max_bytes.bytes = max;
        view.policy.limits.max_bytes.mib = max.map(|_| "500.000 MiB".into());
        view.policy.limits.max_bytes.unlimited = Some(unlimited);
        if unlimited {
            assert_eq!(view.pressure(), StoragePressure::Unlimited);
        }
        let mut workspace = Workspace::new();
        storage_workbench(&mut workspace, view);
        let (sender, _requests) = mpsc::channel();
        assert!(!press(&mut workspace, &sender, KeyCode::Char('#')));
        let screen = workspace_text(&mut workspace, 420, 70);
        let line = line_with(&screen, "Max bytes:");
        assert!(line.contains(&format!("pressure: {pressure}")), "{line}");
    }
}

#[test]
fn v2_g06_unknown() {
    let mut view = balanced_view();
    view.protected.known_protected_bytes = None;
    view.protected.reason = Some("protected bytes are not fully measured".into());
    view.usage.physical_savings_bytes = None;
    view.usage.physical_savings_reason = Some("compaction plan has not run".into());
    view.usage.reusable_pages = None;
    view.usage.reusable_page_bytes = None;
    view.usage.active_reason = Some("reusable pages need a read lock".into());
    view.cleanup_preview = Some(cleanup_preview(&view));

    let mut workspace = Workspace::new();
    storage_workbench(&mut workspace, view);
    let (sender, _requests) = mpsc::channel();
    assert!(!press(&mut workspace, &sender, KeyCode::Char('#')));
    let text = workspace_text(&mut workspace, 480, 90);

    let storage = line_with(&text, "Protected categories:");
    assert!(
        storage.contains("data: unknown (protected bytes are not fully measured)"),
        "{storage}"
    );
    let active = line_with(&text, "Active logical:");
    assert!(
        active.contains("reusable pages unknown (reusable pages need a read lock)"),
        "{active}"
    );
    assert!(!active.contains("reusable pages 0"), "{active}");
    let usage = line_with(&text, "Usage details:");
    assert!(
        usage.contains("savings unknown (compaction plan has not run)"),
        "{usage}"
    );
    assert!(!usage.contains("savings 0 bytes"), "{usage}");
    let savings = line_with(&text, "Physical savings:");
    assert!(
        savings
            .contains("Physical savings: unknown (dry-run reports no physical savings estimate)"),
        "{savings}"
    );
    assert!(!savings.contains("0 bytes"), "{savings}");
}

#[test]
fn v2_g06_preview() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = Workspace::new();
    let view = balanced_view();
    open_storage_from_palette(&mut workspace, &sender, &requests, view.clone());

    // Opening is read-only and only requests a status read.
    assert!(requests.try_recv().is_err(), "open must not mutate storage");
    assert!(workspace.work.as_ref().is_some_and(Workbench::editing));

    // Escape leaves storage settings without any mutation or preview request.
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(workspace.work.is_none(), "Esc restores the prior view");
    assert!(requests.try_recv().is_err(), "Esc must not mutate storage");

    open_storage_from_palette(&mut workspace, &sender, &requests, view.clone());
    assert!(requests.try_recv().is_err());
    assert!(!press(&mut workspace, &sender, KeyCode::Char('#')));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('p')));
    match requests.try_recv().expect("cleanup preview request") {
        WorkspaceRequest::Work(WorkCommand::PreviewStorageCleanup(query)) => {
            assert_eq!(
                query,
                StorageCleanupQuery {
                    scope: SCOPE.into(),
                    expected_policy: Some(view.policy.stamp()),
                }
            );
        }
        other => panic!("unexpected preview request: {}", request_kind(&other)),
    }
    let preview = cleanup_preview(&view);
    workspace.finish(Ok(WorkspaceResponse::Work(
        WorkResult::StorageCleanupPreview {
            scope: SCOPE.into(),
            expected_policy: Some(view.policy.stamp()),
            result: Ok(Box::new(preview)),
        },
    )));
    assert!(requests.try_recv().is_err());
    let text = workspace_text(&mut workspace, 420, 120);
    assert!(
        text.contains("Cleanup preview: status ok · dry run true · read-only true · evaluated 1700000000000000000 ns"),
        "{text}"
    );
    assert!(
        text.contains("dry run true"),
        "preview line should carry dry-run semantics: {text}"
    );
    assert!(
        text.contains("Cleanup preview refreshed · dry run only, no deletion"),
        "{text}"
    );
    assert!(
        text.contains("Physical savings: unknown (dry-run reports no physical savings estimate)"),
        "{text}"
    );

    // Closing after preview also emits no follow-up mutation.
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(workspace.work.is_none());
    assert!(
        requests.try_recv().is_err(),
        "preview close must not mutate"
    );
}

#[test]
fn v2_g06_profile() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = Workspace::new();
    let view = balanced_view();
    open_storage_from_palette(&mut workspace, &sender, &requests, view.clone());

    // Staging is deliberate and does not apply until confirmed again.
    assert!(!press(&mut workspace, &sender, KeyCode::Down));
    assert!(!press(&mut workspace, &sender, KeyCode::Down));
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(
        requests.try_recv().is_err(),
        "first Enter only stages a profile"
    );
    let staged = workspace_text(&mut workspace, 150, 70);
    assert!(
        staged.contains("Staged preference: observatory"),
        "{staged}"
    );
    assert!(
        staged.contains("Save profile preference: observatory · staged"),
        "{staged}"
    );

    // Cancelling the staged profile keeps the effective policy and focus.
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(
        workspace.work.is_some(),
        "first Esc cancels staging, not the screen"
    );
    assert!(requests.try_recv().is_err());
    let cancelled = workspace_text(&mut workspace, 150, 70);
    assert!(
        cancelled.contains("Preference change cancelled · no changes applied"),
        "{cancelled}"
    );
    assert!(cancelled.contains("selected balanced"), "{cancelled}");

    // A second staged profile and explicit confirmation emits the typed change.
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(requests.try_recv().is_err());
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    let expected_policy = view.policy.stamp();
    match requests.try_recv().expect("profile change request") {
        WorkspaceRequest::Work(WorkCommand::ChangeStorageProfile {
            scope,
            expected_policy: expected,
            expected_saved_preferences,
            profile,
        }) => {
            assert_eq!(scope, SCOPE);
            assert_eq!(expected, expected_policy);
            assert_eq!(expected_saved_preferences, view.saved_preferences);
            assert_eq!(profile, StorageProfileKind::Observatory);
        }
        other => panic!("unexpected profile request: {}", request_kind(&other)),
    }

    let mut persisted = balanced_view();
    persisted.saved_preferences.profile = Some(StorageProfileKind::Observatory);
    persisted.saved_preferences.max_bytes = StorageByteLimit {
        bytes: None,
        mib: None,
        unlimited: Some(true),
        origin: Some(StorageLimitOrigin::Profile),
        reason: None,
    };
    persisted.saved_preferences.pressure = StorageBudgetPressure {
        level: StoragePressure::Unlimited,
        measured_bytes: Some(1_048_576),
        budget_bytes: None,
        overage_bytes: None,
        reason: Some("budget_unlimited".into()),
    };
    workspace.finish(Ok(WorkspaceResponse::Work(
        WorkResult::StorageProfileChanged {
            scope: SCOPE.into(),
            expected_policy,
            expected_saved_preferences: view.saved_preferences.clone(),
            result: Ok(Box::new(persisted.clone())),
        },
    )));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('#')));
    let saved = workspace_text(&mut workspace, 150, 70);
    assert!(
        saved.contains("Saved storage preference: observatory"),
        "{saved}"
    );
    assert!(saved.contains("selected balanced"), "{saved}");
    assert!(
        saved.contains("Save profile preference: observatory · current"),
        "{saved}"
    );
    assert!(
        saved.contains(
            "Saved budget (advisory): state valid · profile observatory · limit unlimited"
        ),
        "{saved}"
    );
    assert!(
        saved.contains("active retention policy above is unchanged"),
        "{saved}"
    );

    // Reopening from the palette reflects the persisted profile from the handler.
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(workspace.work.is_none());
    assert!(requests.try_recv().is_err());
    open_storage_from_palette(&mut workspace, &sender, &requests, persisted);
    let reopened = workspace_text(&mut workspace, 150, 70);
    assert!(reopened.contains("selected balanced"), "{reopened}");
    assert!(
        reopened.contains("Save profile preference: observatory · current"),
        "{reopened}"
    );
    assert!(
        reopened.contains("observatory profile · unlimited"),
        "{reopened}"
    );
}

#[test]
fn v2_g06_busy() {
    let mut read_only = balanced_view();
    read_only.access = StorageAccess::ReadOnly;
    read_only.access_reason =
        Some("database or state directory is read-only · mutations are disabled".into());
    read_only.database_read_only = Some(true);
    let (sender, requests) = mpsc::channel();
    let mut workspace = Workspace::new();
    storage_workbench(&mut workspace, read_only.clone());
    let text = workspace_text(&mut workspace, 150, 70);
    assert!(
        text.contains("Storage: status ok · access read_only (database or state directory is read-only · mutations are disabled) · read-only true"),
        "{text}"
    );
    assert!(
        text.contains("Preference save: Storage is read-only · preference saves are disabled"),
        "{text}"
    );
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(
        requests.try_recv().is_err(),
        "read-only profile change must not emit a request"
    );
    let feedback = workspace_text(&mut workspace, 150, 70);
    assert!(
        feedback.contains("Storage is read-only · preference saves are disabled"),
        "{feedback}"
    );

    // Preview remains a typed read-only request.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('p')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::Work(WorkCommand::PreviewStorageCleanup(
            _
        )))
    ));
    workspace.finish(Ok(WorkspaceResponse::Work(
        WorkResult::StorageCleanupPreview {
            scope: SCOPE.into(),
            expected_policy: Some(read_only.policy.stamp()),
            result: Ok(Box::new(cleanup_preview(&read_only))),
        },
    )));

    let mut active = balanced_view();
    active.access = StorageAccess::Busy;
    active.access_reason =
        Some("retention maintenance is active · writes wait for completion".into());
    active.maintenance = StorageMaintenance {
        active: true,
        state: Some("active"),
        cutoff_unix_ns: Some(1_600_000_000_000_000_000),
        batches_committed: Some(3),
        removed_observations: Some(120),
        reason: None,
    };
    let mut workspace = Workspace::new();
    storage_workbench(&mut workspace, active);
    assert!(!press(&mut workspace, &sender, KeyCode::Char('#')));
    let text = workspace_text(&mut workspace, 150, 70);
    assert!(
        text.contains("Storage: status ok · access busy (retention maintenance is active · writes wait for completion) · read-only false"),
        "{text}"
    );
    assert!(
        text.contains("Maintenance: state active · cutoff 1600000000000000000 ns · batches 3 · removed observations 120"),
        "{text}"
    );
    assert!(
        text.contains("Preference save: Storage is busy · finish active maintenance or the current writer first"),
        "{text}"
    );
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(
        requests.try_recv().is_err(),
        "active maintenance blocks profile changes"
    );
    let feedback = workspace_text(&mut workspace, 150, 70);
    assert!(
        feedback
            .contains("Storage is busy · finish active maintenance or the current writer first"),
        "{feedback}"
    );

    let mut unsupported = balanced_view();
    unsupported.status = StorageStatusKind::Error;
    unsupported.status_reason = Some("database schema version is not supported".into());
    unsupported.access = StorageAccess::Unsupported;
    unsupported.access_reason = Some("database schema version is not supported".into());
    unsupported.database_read_only = None;
    let mut workspace = Workspace::new();
    storage_workbench(&mut workspace, unsupported);
    let text = workspace_text(&mut workspace, 150, 70);
    assert!(
        text.contains("Storage: status error · access unsupported (database schema version is not supported) · read-only unknown"),
        "{text}"
    );
    assert!(
        text.contains(
            "Preference save: Storage preference saves are unsupported for this database"
        ),
        "{text}"
    );
    assert!(
        text.contains("Cleanup preview unavailable: Storage status is unsupported for this database · cleanup preview is unavailable"),
        "{text}"
    );
}

#[test]
fn v2_g06_stale() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = Workspace::new();
    let first = balanced_view();
    open_storage_from_palette(&mut workspace, &sender, &requests, first.clone());

    // Refresh captures the currently displayed policy.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('r')));
    match requests.try_recv().expect("refresh request") {
        WorkspaceRequest::Work(WorkCommand::StorageSettings(query)) => {
            assert_eq!(
                query,
                StorageSettingsQuery {
                    scope: Some(SCOPE.into()),
                    expected_policy: Some(first.policy.stamp()),
                    expected_saved_preferences: Some(first.saved_preferences.clone()),
                }
            );
        }
        other => panic!("unexpected refresh request: {}", request_kind(&other)),
    }

    // A newer policy lands while the older request is still in flight.
    let mut newer = first.clone();
    newer.policy.profile = Some(StorageProfileKind::Observatory);
    newer.policy.limits.max_bytes = StorageByteLimit {
        bytes: None,
        mib: None,
        unlimited: Some(true),
        origin: Some(StorageLimitOrigin::Profile),
        reason: None,
    };
    workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::StorageSettings {
        view: Box::new(newer.clone()),
        expected_policy: Some(first.policy.stamp()),
        expected_saved_preferences: Some(first.saved_preferences.clone()),
    })));
    let updated = workspace_text(&mut workspace, 420, 70);
    assert!(updated.contains("selected observatory"), "{updated}");
    assert!(
        updated.contains("Storage policy changed · review the refreshed status"),
        "{updated}"
    );

    // The late status reply for the earlier policy and a late preview cannot overwrite it.
    workspace
        .work
        .as_mut()
        .expect("workbench")
        .apply(WorkResult::StorageSettings {
            view: Box::new(first.clone()),
            expected_policy: Some(first.policy.stamp()),
            expected_saved_preferences: Some(first.saved_preferences.clone()),
        });
    workspace
        .work
        .as_mut()
        .expect("workbench")
        .apply(WorkResult::StorageCleanupPreview {
            scope: SCOPE.into(),
            expected_policy: Some(first.policy.stamp()),
            result: Ok(Box::new(cleanup_preview(&first))),
        });
    let stale = workspace_text(&mut workspace, 420, 70);
    assert!(
        stale.contains("selected observatory"),
        "late reply overwrote newer policy: {stale}"
    );
    assert!(!stale.contains("selected balanced"), "{stale}");
    assert!(
        stale.contains("Discarded a stale cleanup preview"),
        "{stale}"
    );
    assert!(stale.contains("Cleanup preview not loaded"), "{stale}");

    // A reply for another scope is also discarded.
    let mut other = first;
    other.scope = "/synthetic/other/history.sqlite".into();
    workspace
        .work
        .as_mut()
        .expect("workbench")
        .apply(WorkResult::StorageSettings {
            view: Box::new(other),
            expected_policy: Some(newer.policy.stamp()),
            expected_saved_preferences: Some(newer.saved_preferences.clone()),
        });
    let other_scope = workspace_text(&mut workspace, 420, 70);
    assert!(
        other_scope.contains("selected observatory"),
        "{other_scope}"
    );
    assert!(
        other_scope.contains("Discarded a storage status response for another scope"),
        "{other_scope}"
    );
}
