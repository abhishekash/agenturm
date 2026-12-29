//! Storage status, cleanup-preview and offline compaction command handling and rendering.

use agenturm_store::cleanup_preview::{
    CleanupPreviewReport, CleanupPreviewStatus, ProtectionState, inspect_cleanup_preview,
};
use agenturm_store::physical_compaction::{CompactionReport, CompactionStatus, compact_database};
use agenturm_store::storage_status::{
    AgeLimitStatus, ByteLimitStatus, FileSnapshot, ProfileState, StorageStatusKind,
    StorageStatusReport, inspect_storage_status,
};
use std::fmt::Write as _;
use std::path::PathBuf;

const USAGE: &str = "usage: agenturm storage status [--db <path>] [--json]
       agenturm storage configure [--profile lightweight|balanced|observatory] [--max-size-mib N] [--db <path>] [--json]
       agenturm storage cleanup --dry-run [--use-saved] [--db <path>] [--json]
       agenturm storage cleanup --init-protection --db <path> [--json]
       agenturm storage cleanup --apply --use-saved --preview <token> --db <path> [--json]
       agenturm storage compact [--dry-run] [--if-over-budget] [--db <path>] [--json]";

/// Options for `agenturm storage`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageOptions {
    pub db: Option<PathBuf>,
    pub json: bool,
    pub cleanup: bool,
    pub compact: bool,
    pub dry_run: bool,
    pub use_saved: bool,
    pub init_protection: bool,
    pub preview: Option<String>,
    pub if_over_budget: bool,
    pub configure: bool,
    pub profile: Option<agenturm_store::storage_profile::StorageProfileKind>,
    pub max_size_mib: Option<u64>,
}

/// Rendered output plus the process exit code for a storage command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageCommandOutput {
    pub output: String,
    pub exit_code: u8,
}

pub(super) fn parse(args: &[String]) -> Result<StorageOptions, String> {
    let [verb, flags @ ..] = args else {
        return Err(USAGE.into());
    };
    let (cleanup, compact, configure) = match verb.as_str() {
        "status" => (false, false, false),
        "cleanup" => (true, false, false),
        "compact" => (false, true, false),
        "configure" => (false, false, true),
        _ => return Err(USAGE.into()),
    };
    let mut db = None;
    let mut json = false;
    let mut dry_run = false;
    let mut apply = false;
    let mut use_saved = false;
    let mut init_protection = false;
    let mut preview = None;
    let mut if_over_budget = false;
    let mut profile = None;
    let mut max_size_mib = None;
    let mut index = 0;
    while index < flags.len() {
        match flags[index].as_str() {
            "--init-protection" if cleanup && !init_protection => {
                init_protection = true;
                index += 1;
            }
            "--if-over-budget" if compact && !if_over_budget => {
                if_over_budget = true;
                index += 1;
            }
            "--apply" if cleanup && !apply => {
                apply = true;
                index += 1;
            }
            "--use-saved" if cleanup && !use_saved => {
                use_saved = true;
                index += 1;
            }
            "--preview" if cleanup && preview.is_none() => {
                preview = Some(flags.get(index + 1).ok_or(USAGE)?.clone());
                index += 2;
            }
            "--json" if !json => {
                json = true;
                index += 1;
            }
            "--db" if db.is_none() => {
                let value = flags
                    .get(index + 1)
                    .filter(|value| !value.is_empty() && !value.starts_with("--"))
                    .ok_or(USAGE)?;
                db = Some(PathBuf::from(value));
                index += 2;
            }
            "--dry-run" if (cleanup || compact) && !dry_run => {
                dry_run = true;
                index += 1;
            }
            "--profile" if configure && profile.is_none() => {
                let value = flags.get(index + 1).ok_or(USAGE)?;
                profile = Some(match value.as_str() {
                    "lightweight" => {
                        agenturm_store::storage_profile::StorageProfileKind::Lightweight
                    }
                    "balanced" => agenturm_store::storage_profile::StorageProfileKind::Balanced,
                    "observatory" => {
                        agenturm_store::storage_profile::StorageProfileKind::Observatory
                    }
                    _ => return Err(format!("invalid storage profile: {value}\n{USAGE}")),
                });
                index += 2;
            }
            "--max-size-mib" if configure && max_size_mib.is_none() => {
                let value = flags.get(index + 1).ok_or(USAGE)?;
                max_size_mib = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| format!("invalid --max-size-mib value: {value}"))?,
                );
                index += 2;
            }
            "--db" | "--json" | "--dry-run" | "--profile" | "--max-size-mib" => {
                return Err(format!(
                    "duplicate or misplaced option {}\n{USAGE}",
                    flags[index]
                ));
            }
            _ => return Err(USAGE.into()),
        }
    }
    if init_protection && (apply || dry_run || use_saved || preview.is_some() || db.is_none()) {
        return Err(USAGE.into());
    }
    if cleanup
        && !init_protection
        && (apply == dry_run
            || apply != preview.is_some()
            || (apply && (!use_saved || db.is_none())))
    {
        return Err(format!(
            "cleanup requires --dry-run or --apply --use-saved --preview <token> --db <path>\n{USAGE}"
        ));
    }
    if configure && profile.is_none() && max_size_mib.is_none() {
        return Err(USAGE.into());
    }
    Ok(StorageOptions {
        db,
        json,
        cleanup,
        compact,
        dry_run,
        use_saved,
        init_protection,
        preview,
        if_over_budget,
        configure,
        profile,
        max_size_mib,
    })
}

fn default_db_path() -> Result<PathBuf, String> {
    let state_home = std::env::var_os("XDG_STATE_HOME").filter(|value| !value.is_empty());
    let home = std::env::var_os("HOME").filter(|value| !value.is_empty());
    let directory = crate::cockpit_startup::state_directory(state_home.as_deref(), home.as_deref())
        .map_err(|_| {
            "cannot resolve the default storage path; set an absolute XDG_STATE_HOME or HOME"
                .to_owned()
        })?;
    Ok(directory.join("history.sqlite"))
}

/// Inspects an explicit or existing default archive without creating state.
pub fn execute_storage(options: &StorageOptions) -> Result<StorageCommandOutput, String> {
    let db = match &options.db {
        Some(db) => db.clone(),
        None => default_db_path()?,
    };
    if options.configure {
        use agenturm_store::storage_profile::{
            LimitOverride, ProfileSetting, StorageProfile, checked_bytes_from_mib,
        };
        let requested_bytes = options
            .max_size_mib
            .map(checked_bytes_from_mib)
            .transpose()
            .map_err(|error| error.to_string())?;
        let mut store = agenturm_store::Store::open(&db).map_err(|error| error.to_string())?;
        let mut saved = match options.profile {
            Some(profile) => StorageProfile::preset(profile),
            None => store
                .storage_preferences()
                .map_err(|error| error.to_string())?
                .unwrap_or_else(StorageProfile::balanced),
        };
        if let Some(bytes) = requested_bytes {
            saved = saved
                .with_override(ProfileSetting::MaxBytes, LimitOverride::Limited(bytes))
                .map_err(|error| error.to_string())?;
        }
        store
            .save_storage_preferences(&saved)
            .map_err(|error| error.to_string())?;
        let effective = saved.effective();
        let output = if options.json {
            serde_json::to_string_pretty(&serde_json::json!({
                "saved_preferences": saved,
                "effective_saved_limits": effective,
                "active_policy": "unchanged",
            }))
            .map(|mut text| {
                text.push('\n');
                text
            })
            .map_err(|_| "cannot encode storage preferences".to_owned())?
        } else {
            format!(
                "Saved storage preferences: {} · max bytes: {} · origin: {}\nActive policy: unchanged\n",
                profile_label_value(saved.profile()),
                option_value(
                    effective
                        .max_bytes
                        .value
                        .map(|value| format!("{value} bytes"))
                ),
                origin_label(effective.max_bytes.origin),
            )
        };
        return Ok(StorageCommandOutput {
            output,
            exit_code: 0,
        });
    }
    if options.compact {
        let (report, budget) = if options.if_over_budget {
            let (report, decision) =
                agenturm_store::physical_compaction::compact_if_over_budget(&db, options.dry_run);
            (report, Some(decision))
        } else {
            (compact_database(&db, options.dry_run), None)
        };
        let output = if options.json {
            let mut value = serde_json::to_value(&report)
                .map_err(|_| "cannot encode storage compaction report")?;
            if let Some(decision) = &budget {
                value["saved_budget"] = serde_json::json!(decision);
            }
            serde_json::to_string_pretty(&value)
                .map(|mut text| {
                    text.push('\n');
                    text
                })
                .map_err(|_| "cannot encode storage compaction report".to_owned())?
        } else {
            let mut text = render_compaction_human(&report);
            if let Some(decision) = budget {
                if let Some(reason) = decision.skipped {
                    let _ = writeln!(text, "Compaction skipped: {reason}");
                }
                if let Some(bytes) = decision.remaining_overage_bytes {
                    let _ = writeln!(
                        text,
                        "Remaining overage{}: {bytes} bytes",
                        if options.dry_run { " (projected)" } else { "" }
                    );
                }
            }
            text
        };
        let exit_code = match report.status {
            CompactionStatus::Ok => 0,
            CompactionStatus::Missing | CompactionStatus::Error => 2,
        };
        return Ok(StorageCommandOutput { output, exit_code });
    }
    if options.cleanup {
        if options.init_protection {
            if options.db.is_none()
                || options.dry_run
                || options.use_saved
                || options.preview.is_some()
            {
                return Err(USAGE.into());
            }
            agenturm_store::manual_cleanup::initialize_protection(&db)
                .map_err(|e| e.to_string())?;
            return Ok(StorageCommandOutput {
                output: if options.json {
                    "{\"protection_initialized\":true}\n"
                } else {
                    "Workspace protection initialized. No history removed.\n"
                }
                .into(),
                exit_code: 0,
            });
        }
        if options.use_saved {
            let batch = match (options.dry_run, options.preview.as_deref()) {
                (true, None) => agenturm_store::manual_cleanup::preview(&db),
                (false, Some(token)) if options.db.is_some() => {
                    agenturm_store::manual_cleanup::apply(&db, token)
                }
                _ => return Err(USAGE.into()),
            }
            .map_err(|error| error.to_string())?;
            let output = if options.json {
                format!(
                    "{}\n",
                    serde_json::to_string_pretty(&batch)
                        .map_err(|_| "cannot encode cleanup report")?
                )
            } else {
                let mut text = format!(
                    "Saved profile: {} · scanned {} · eligible {} · removed {} · more possible: {}\n",
                    profile_label_value(batch.profile),
                    batch.scanned,
                    batch.eligible,
                    batch.removed,
                    batch.more_possible
                );
                for (category, count) in &batch.eligible_by_category {
                    let _ = writeln!(text, "  {category}: {count} eligible");
                }
                if let Some(token) = batch.preview {
                    let _ = writeln!(
                        text,
                        "Preview only. To delete this batch within 15 minutes, replace <path> with the path of the database you previewed:\n  \
                         agenturm storage cleanup --apply --use-saved --preview {token} --db <path>"
                    );
                }
                text.push_str("Logical cleanup does not guarantee disk savings or activate automatic retention.\n");
                text
            };
            return Ok(StorageCommandOutput {
                output,
                exit_code: 0,
            });
        }
        if !options.dry_run {
            return Err("cleanup requires --dry-run".to_owned());
        }
        let report = inspect_cleanup_preview(&db);
        let output = if options.json {
            serde_json::to_string_pretty(&report)
                .map(|mut text| {
                    text.push('\n');
                    text
                })
                .map_err(|_| "cannot encode storage cleanup preview".to_owned())?
        } else {
            render_cleanup_human(&report)
        };
        let exit_code = match report.status {
            CleanupPreviewStatus::Ok => 0,
            CleanupPreviewStatus::Missing | CleanupPreviewStatus::Error => 2,
        };
        return Ok(StorageCommandOutput { output, exit_code });
    }
    let report = inspect_storage_status(&db);
    let saved_preferences_status = report.saved_preferences.as_ref().map(|saved| {
        serde_json::json!({
            "profile": saved.profile(),
            "effective_limits": saved.effective(),
        })
    });
    let saved_budget_status = report
        .saved_preferences
        .as_ref()
        .map(|saved| {
            let effective = saved.effective();
            let pressure = agenturm_store::storage_pressure_status(
                report.footprint.raw_allocation_bytes,
                effective.max_bytes.value,
            );
            serde_json::json!({
                "advisory": true,
                "state": "valid",
                "profile": saved.profile(),
                "max_bytes": effective.max_bytes.value,
                "origin": effective.max_bytes.origin,
                "pressure": pressure,
            })
        })
        .unwrap_or_else(|| {
            let state = match report.saved_preferences_state {
                agenturm_store::storage_status::SavedPreferencesState::Absent => "absent",
                agenturm_store::storage_status::SavedPreferencesState::Valid => "valid",
                agenturm_store::storage_status::SavedPreferencesState::Invalid => "invalid",
                agenturm_store::storage_status::SavedPreferencesState::Unavailable => "unavailable",
            };
            serde_json::json!({
                "advisory": true,
                "state": state,
                "profile": null,
                "max_bytes": null,
                "origin": null,
                "pressure": {
                    "level": "unknown",
                    "measured_bytes": report.footprint.raw_allocation_bytes,
                    "budget_bytes": null,
                    "overage_bytes": null,
                    "reason": format!("saved_budget_{state}"),
                }
            })
        });
    let output = if options.json {
        let mut status_json =
            serde_json::to_value(&report).map_err(|_| "cannot encode storage status".to_owned())?;
        if let Some(fields) = status_json.as_object_mut() {
            fields.insert(
                "saved_preferences".into(),
                saved_preferences_status.unwrap_or(serde_json::Value::Null),
            );
            fields.insert(
                "saved_preferences_state".into(),
                serde_json::to_value(report.saved_preferences_state)
                    .unwrap_or(serde_json::Value::Null),
            );
            fields.insert("saved_budget".into(), saved_budget_status.clone());
            fields.insert(
                "active_policy".into(),
                serde_json::to_value(&report.profile).unwrap_or(serde_json::Value::Null),
            );
        }
        serde_json::to_string_pretty(&status_json)
            .map(|mut text| {
                text.push('\n');
                text
            })
            .map_err(|_| "cannot encode storage status".to_owned())?
    } else {
        let mut text = render_human(&report);
        if let Some(saved) = report.saved_preferences.as_ref() {
            let effective = saved.effective();
            let pressure = agenturm_store::storage_pressure_status(
                report.footprint.raw_allocation_bytes,
                effective.max_bytes.value,
            );
            let _ = writeln!(
                text,
                "Saved preferences: {} · max bytes: {} · origin: {}",
                profile_label_value(saved.profile()),
                option_value(
                    effective
                        .max_bytes
                        .value
                        .map(|value| format!("{value} bytes"))
                ),
                origin_label(effective.max_bytes.origin),
            );
            let _ = writeln!(
                text,
                "Saved budget (advisory): pressure {} · measured {} bytes · budget {} bytes · overage {} bytes",
                serde_json::to_value(pressure.level)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "unknown".into()),
                option_value(pressure.measured_bytes),
                option_value(pressure.budget_bytes),
                option_value(pressure.overage_bytes),
            );
            let _ = writeln!(
                text,
                "Active policy above is independent of saved preferences."
            );
            if pressure.overage_bytes.is_some_and(|bytes| bytes > 0) {
                text.push_str("Over budget: preview free-page reclamation or inspect expiry.\n");
                let db_flag = if options.db.is_some() {
                    text.push_str("For either preview, replace <path> with the same value you passed to storage status --db.\n");
                    " --db <path>"
                } else {
                    ""
                };
                let _ = writeln!(
                    text,
                    "  agenturm storage compact --if-over-budget --dry-run{db_flag}\n  \
                     agenturm storage cleanup --dry-run --use-saved{db_flag}"
                );
            }
        } else {
            let _ = writeln!(
                text,
                "Saved preferences: {}.",
                match report.saved_preferences_state {
                    agenturm_store::storage_status::SavedPreferencesState::Absent => "none",
                    agenturm_store::storage_status::SavedPreferencesState::Invalid => {
                        "invalid (stored preference could not be validated)"
                    }
                    agenturm_store::storage_status::SavedPreferencesState::Unavailable => {
                        "unavailable"
                    }
                    agenturm_store::storage_status::SavedPreferencesState::Valid => "available",
                }
            );
        }
        text
    };
    let exit_code = match report.status {
        StorageStatusKind::Ok => 0,
        StorageStatusKind::Missing | StorageStatusKind::Error => 2,
    };
    Ok(StorageCommandOutput { output, exit_code })
}

fn render_cleanup_human(report: &CleanupPreviewReport) -> String {
    let mut output = String::new();
    let _ = writeln!(
        output,
        "Agenturm storage cleanup preview: {}",
        cleanup_status_label(report.status)
    );
    let _ = writeln!(
        output,
        "Dry run: {} · read-only: {}",
        report.dry_run, report.read_only
    );
    if let Some(reason) = &report.reason {
        let _ = writeln!(output, "Reason: {reason}");
    }
    let _ = writeln!(
        output,
        "Evaluation time: {}",
        option_value(
            report
                .evaluated_at_unix_ns
                .map(|value| format!("{value} ns"))
        )
    );
    let _ = writeln!(
        output,
        "Snapshot: present={} · user_version={} · journal_mode={}",
        option_value(report.snapshot.present),
        option_value(report.snapshot.user_version),
        report.snapshot.journal_mode.as_deref().unwrap_or("unknown")
    );
    let _ = writeln!(
        output,
        "  history snapshot: {} · receipt watermark: {}",
        option_value(
            report
                .snapshot
                .history_snapshot_id
                .map(|value| value.to_string())
        ),
        option_value(report.snapshot.receipt_watermark)
    );
    let _ = writeln!(
        output,
        "  existing retention cutoff: {} · minimum snapshot: {}",
        option_value(
            report
                .snapshot
                .existing_retention_cutoff_unix_ns
                .map(|value| format!("{value} ns"))
        ),
        option_value(
            report
                .snapshot
                .minimum_snapshot_id
                .map(|value| value.to_string())
        )
    );
    if let Some(reason) = &report.snapshot.reason {
        let _ = writeln!(output, "  snapshot reason: {reason}");
    }
    let _ = writeln!(
        output,
        "Profile: {} · selected: {} · managed: {}",
        profile_label(report.policy.profile_state),
        report
            .policy
            .profile
            .map(profile_label_value)
            .unwrap_or_else(|| "none".into()),
        option_value(report.policy.managed)
    );
    if let Some(reason) = &report.policy.reason {
        let _ = writeln!(output, "  profile reason: {reason}");
    }
    let _ = writeln!(
        output,
        "  max bytes: {} · origin: {}",
        option_value(
            report
                .policy
                .max_bytes
                .map(|bytes| format!("{bytes} bytes"))
        ),
        option_value(report.policy.max_bytes_origin.map(origin_label))
    );
    for (name, limit) in &report.policy.limits {
        let _ = writeln!(
            output,
            "  {name}: age_limit={} cutoff={} unlimited={} origin={} policy_applies={}{}",
            option_value(limit.age_limit_ns.map(|value| format!("{value} ns"))),
            option_value(limit.cutoff_unix_ns.map(|value| format!("{value} ns"))),
            option_value(limit.unlimited),
            option_value(limit.origin.map(origin_label)),
            limit.policy_applies,
            limit
                .reason
                .as_deref()
                .map_or_else(String::new, |reason| format!(" · {reason}"))
        );
    }
    let _ = writeln!(output, "Protection:");
    for (name, dimension) in [
        ("saved tasks", &report.protection.saved_tasks),
        ("pinned evidence", &report.protection.pinned_evidence),
        ("unresolved", &report.protection.unresolved),
    ] {
        let _ = writeln!(
            output,
            "  {name}: {} · verified={} · eligible={} · matched scanned records={} · observed objects={}{}",
            protection_state_label(dimension.state),
            dimension.verified,
            dimension.eligible,
            dimension.matched_records,
            option_value(dimension.observed_objects),
            dimension
                .reason
                .as_deref()
                .map_or_else(String::new, |reason| format!(" · {reason}"))
        );
    }
    let _ = writeln!(
        output,
        "  coverage complete: {} · record protection verified: {}",
        report.protection.complete, report.protection.record_protection_verified
    );
    if let Some(reason) = &report.protection.coverage_reason {
        let _ = writeln!(output, "  protection reason: {reason}");
    }
    let _ = writeln!(
        output,
        "Logical estimate (partial: {}):",
        report.logical_estimate.partial
    );
    let _ = writeln!(
        output,
        "  scanned records: {} · eligible: {} · protected: {} · unknown protection: {} · retained: {} · unknown category: {}",
        report.logical_estimate.scanned_records,
        report.logical_estimate.eligible_records,
        report.logical_estimate.protected_records,
        report.logical_estimate.unknown_protection_records,
        report.logical_estimate.retained_records,
        report.logical_estimate.unknown_category_records
    );
    let _ = writeln!(
        output,
        "  eligible row payload bytes estimate: {} (lower bound when partial)",
        report.logical_estimate.eligible_row_bytes_estimate
    );
    let _ = writeln!(output, "  note: {}", report.logical_estimate.note);
    let _ = writeln!(output, "By category:");
    for (name, category) in &report.categories {
        let _ = writeln!(
            output,
            "  {name}: scanned={} eligible={} protected={} unknown_protection={} retained={} partial={} policy_applies={} age_limit={} cutoff={} origin={}{}",
            category.scanned_records,
            category.eligible_records,
            category.protected_records,
            category.unknown_protection_records,
            category.retained_records,
            category.partial,
            category.policy_applies,
            option_value(category.age_limit_ns.map(|value| format!("{value} ns"))),
            option_value(category.cutoff_unix_ns.map(|value| format!("{value} ns"))),
            option_value(category.origin.map(origin_label)),
            category
                .reason
                .as_deref()
                .map_or_else(String::new, |reason| format!(" · {reason}"))
        );
    }
    let _ = writeln!(
        output,
        "Coverage: complete={} · scan_complete={} · counts_partial={} · protection_complete={} · pages={} · records={} · bounded page_size={} max_pages={} max_records={} · truncated={}",
        report.coverage.complete,
        report.coverage.scan_complete,
        report.coverage.counts_partial,
        report.coverage.protection_complete,
        report.coverage.pages_scanned,
        report.coverage.records_scanned,
        report.coverage.page_size,
        report.coverage.max_pages,
        report.coverage.max_records,
        report.coverage.truncated
    );
    if let Some(reason) = &report.coverage.reason {
        let _ = writeln!(output, "  coverage reason: {reason}");
    }
    match report.physical_savings_bytes {
        Some(bytes) => {
            let _ = writeln!(
                output,
                "Physical savings: {bytes} bytes ({})",
                report
                    .physical_savings_reason
                    .as_deref()
                    .unwrap_or("unknown")
            );
        }
        None => {
            let _ = writeln!(
                output,
                "Physical savings: unknown ({})",
                report
                    .physical_savings_reason
                    .as_deref()
                    .unwrap_or("unavailable")
            );
        }
    }
    let _ = writeln!(
        output,
        "Replay overhead: receipts retained={} · retired identities added per eligible record={} · estimated retired identities added={} · partial={}",
        report.replay_overhead.receipts_retained,
        report
            .replay_overhead
            .retired_identity_rows_per_eligible_record,
        report.replay_overhead.estimated_retired_identity_rows_added,
        report.replay_overhead.partial
    );
    let _ = writeln!(output, "  {}", report.replay_overhead.request_receipts_note);
    let _ = writeln!(
        output,
        "  {}",
        report.replay_overhead.telemetry_payload_note
    );
    let _ = writeln!(output, "  {}", report.replay_overhead.note);
    output
}

fn render_compaction_human(report: &CompactionReport) -> String {
    let mut output = String::new();
    let _ = writeln!(
        output,
        "Agenturm storage compact: {}",
        compaction_status_label(report.status)
    );
    if let Some(reason) = &report.reason {
        let _ = writeln!(output, "Reason: {reason}");
    }
    let _ = writeln!(
        output,
        "Dry run: {} · supported local mode: {}",
        report.dry_run, report.supported_local_mode
    );
    let _ = writeln!(
        output,
        "Active exclusion verified: {}",
        option_value(report.active_exclusion_verified)
    );
    let _ = writeln!(
        output,
        "Owner-only permissions: {}",
        option_value(report.owner_only_permissions)
    );
    let _ = writeln!(
        output,
        "Free space: required={} · available={} · sufficient={}{}",
        option_value(
            report
                .free_space
                .required_bytes
                .map(|bytes| format!("{bytes} bytes"))
        ),
        option_value(
            report
                .free_space
                .available_bytes
                .map(|bytes| format!("{bytes} bytes"))
        ),
        option_value(report.free_space.sufficient),
        report
            .free_space
            .reason
            .as_deref()
            .map_or_else(String::new, |reason| format!(" · {reason}"))
    );
    if let Some(before) = &report.before {
        let _ = writeln!(
            output,
            "Before: main={} bytes · wal={} · shm={} · journal={} · other sidecars={} · total={} bytes",
            before.main_bytes,
            before.wal_bytes,
            before.shm_bytes,
            before.journal_bytes,
            before.other_sidecar_bytes,
            before.total_bytes
        );
    }
    if let Some(after) = &report.after {
        let label = if report.after_projected {
            "After (projected)"
        } else {
            "After"
        };
        let _ = writeln!(
            output,
            "{label}: main={} bytes · wal={} · shm={} · journal={} · other sidecars={} · total={} bytes",
            after.main_bytes,
            after.wal_bytes,
            after.shm_bytes,
            after.journal_bytes,
            after.other_sidecar_bytes,
            after.total_bytes
        );
    }
    if let Some(note) = report.projection_note {
        let _ = writeln!(output, "Projection: {note}");
    }
    if let Some(reclaimed) = report.reclaimed_bytes {
        let _ = writeln!(output, "Reclaimed: {reclaimed} bytes");
    }
    if let Some(pages) = &report.pages_before {
        let _ = writeln!(
            output,
            "Pages before: page_size={} · page_count={} · free_pages={} · used_pages={}",
            pages.page_size, pages.page_count, pages.free_pages, pages.used_pages
        );
    }
    if let Some(pages) = &report.pages_after {
        let _ = writeln!(
            output,
            "Pages after: page_size={} · page_count={} · free_pages={} · used_pages={}",
            pages.page_size, pages.page_count, pages.free_pages, pages.used_pages
        );
    }
    let _ = writeln!(
        output,
        "Integrity verified: {} · logical equivalence verified: {}",
        option_value(report.integrity_verified),
        option_value(report.logical_equivalence_verified)
    );
    let _ = writeln!(output, "Note: {}", report.note);
    output
}

fn compaction_status_label(status: CompactionStatus) -> &'static str {
    match status {
        CompactionStatus::Ok => "ok",
        CompactionStatus::Missing => "missing",
        CompactionStatus::Error => "error",
    }
}

fn cleanup_status_label(status: CleanupPreviewStatus) -> &'static str {
    match status {
        CleanupPreviewStatus::Ok => "ok",
        CleanupPreviewStatus::Missing => "missing",
        CleanupPreviewStatus::Error => "error",
    }
}

fn protection_state_label(state: ProtectionState) -> &'static str {
    match state {
        ProtectionState::VerifiedClear => "verified_clear",
        ProtectionState::VerifiedPresent => "verified_present",
        ProtectionState::Unknown => "unknown",
    }
}

fn option_value<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "unknown".into(), |value| value.to_string())
}

fn render_human(report: &StorageStatusReport) -> String {
    let mut output = String::new();
    let _ = writeln!(
        output,
        "Agenturm storage status: {}",
        status_label(report.status)
    );
    if let Some(reason) = &report.reason {
        let _ = writeln!(output, "Reason: {reason}");
    }
    let _ = writeln!(output, "Physical files:");
    let _ = writeln!(
        output,
        "  main: {}",
        file_text(&report.files.main, report.human.main_file.as_deref())
    );
    let _ = writeln!(
        output,
        "  wal: {}",
        file_text(&report.files.wal, report.human.wal_file.as_deref())
    );
    let _ = writeln!(
        output,
        "  shm: {}",
        file_text(&report.files.shm, report.human.shm_file.as_deref())
    );
    let _ = writeln!(
        output,
        "  known sidecars: {}",
        bytes_text(
            report.footprint.sidecar_bytes,
            report.human.known_sidecars.as_deref(),
            report.footprint.raw_allocation_reason.as_deref(),
        )
    );
    let _ = writeln!(
        output,
        "  raw allocation: {}",
        bytes_text(
            report.footprint.raw_allocation_bytes,
            report.human.raw_allocation.as_deref(),
            report.footprint.raw_allocation_reason.as_deref(),
        )
    );
    let _ = writeln!(
        output,
        "  disk allocated: {}",
        bytes_text(
            report.footprint.disk_allocated_bytes,
            report.human.disk_allocated.as_deref(),
            report.footprint.disk_allocated_reason.as_deref(),
        )
    );
    let _ = writeln!(output, "Active logical data:");
    let _ = writeln!(
        output,
        "  SQLite pages: {}",
        bytes_text(
            report.active_logical.sqlite_page_bytes,
            report.human.sqlite_pages.as_deref(),
            report.active_logical.reason.as_deref(),
        )
    );
    let _ = writeln!(
        output,
        "  used pages: {}",
        bytes_text(
            report.active_logical.used_page_bytes,
            report.human.used_pages.as_deref(),
            report.active_logical.reason.as_deref(),
        )
    );
    match report.active_logical.reusable_pages {
        Some(pages) => {
            let _ = writeln!(
                output,
                "  reusable pages: {pages} ({})",
                report
                    .human
                    .reusable_pages
                    .as_deref()
                    .unwrap_or("unknown MiB")
            );
        }
        None => {
            let _ = writeln!(
                output,
                "  reusable pages: unknown ({})",
                report
                    .active_logical
                    .reason
                    .as_deref()
                    .unwrap_or("unavailable")
            );
        }
    }
    if let Some(journal_mode) = &report.database.journal_mode {
        let _ = writeln!(
            output,
            "  journal mode: {journal_mode} · page size: {} · page count: {}",
            report
                .database
                .page_size
                .map_or_else(|| "unknown".into(), |value| value.to_string()),
            report
                .database
                .page_count
                .map_or_else(|| "unknown".into(), |value| value.to_string())
        );
    }
    let _ = writeln!(output, "  note: {}", report.active_logical.note);
    let _ = writeln!(output, "Profile: {}", profile_label(report.profile.state));
    if let Some(profile) = report.profile.profile {
        let _ = writeln!(
            output,
            "  selected profile: {}",
            profile_label_value(profile)
        );
    } else {
        let _ = writeln!(output, "  selected profile: none");
    }
    let _ = writeln!(
        output,
        "  managed: {}",
        report
            .profile
            .managed
            .map_or_else(|| "unknown".into(), |value| value.to_string())
    );
    if let Some(reason) = &report.profile.reason {
        let _ = writeln!(output, "  reason: {reason}");
    }
    let _ = writeln!(
        output,
        "  max bytes: {}",
        byte_limit_text(&report.profile.limits.max_bytes)
    );
    for (name, limit) in [
        ("operations", &report.profile.limits.operations),
        ("telemetry", &report.profile.limits.telemetry),
        ("host detail", &report.profile.limits.host_detail),
        ("summaries", &report.profile.limits.summaries),
        ("daily totals", &report.profile.limits.daily_totals),
    ] {
        let _ = writeln!(output, "  {name}: {}", age_limit_text(limit));
    }
    let _ = writeln!(
        output,
        "Protected bytes: {}",
        bytes_text(
            report.protected.known_protected_bytes,
            report.human.known_protected.as_deref(),
            report.protected.reason.as_deref(),
        )
    );
    let _ = writeln!(
        output,
        "  coverage complete: {} · {}",
        report.protected.complete,
        report
            .protected
            .coverage_reason
            .as_deref()
            .unwrap_or("measured")
    );
    let _ = writeln!(
        output,
        "Coverage: physical={} logical={} protected={}",
        coverage_label(report.coverage.physical.complete),
        coverage_label(report.coverage.logical.complete),
        report.protected.complete
    );
    if let Some(reason) = &report.coverage.physical.reason {
        let _ = writeln!(output, "  physical reason: {reason}");
    }
    if let Some(reason) = &report.coverage.logical.reason {
        let _ = writeln!(output, "  logical reason: {reason}");
    }
    if let Some(reason) = &report.footprint.physical_savings_reason {
        let _ = writeln!(output, "  physical savings: unknown ({reason})");
    }
    output
}

fn status_label(status: StorageStatusKind) -> &'static str {
    match status {
        StorageStatusKind::Ok => "ok",
        StorageStatusKind::Missing => "missing",
        StorageStatusKind::Error => "error",
    }
}

fn profile_label(state: ProfileState) -> &'static str {
    match state {
        ProfileState::LegacyUnmanaged => "legacy_unmanaged",
        ProfileState::ProfileSelected => "profile_selected",
        ProfileState::Invalid => "invalid",
        ProfileState::Unavailable => "unavailable",
    }
}

fn profile_label_value(profile: agenturm_store::storage_profile::StorageProfileKind) -> String {
    serde_json::to_value(profile)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".into())
}

fn coverage_label(complete: bool) -> &'static str {
    if complete { "complete" } else { "incomplete" }
}

fn file_text(snapshot: &FileSnapshot, human: Option<&str>) -> String {
    match snapshot.bytes {
        Some(bytes) => format!("{bytes} bytes ({})", human.unwrap_or("unknown MiB")),
        None => format!(
            "unknown ({})",
            snapshot.reason.as_deref().unwrap_or("unavailable")
        ),
    }
}

fn bytes_text(bytes: Option<u64>, human: Option<&str>, reason: Option<&str>) -> String {
    match bytes {
        Some(bytes) => format!("{bytes} bytes ({})", human.unwrap_or("unknown MiB")),
        None => format!("unknown ({})", reason.unwrap_or("unavailable")),
    }
}

fn byte_limit_text(limit: &ByteLimitStatus) -> String {
    match (limit.bytes, limit.unlimited, limit.origin) {
        (Some(bytes), Some(false), Some(origin)) => format!(
            "{} bytes ({}) · origin {}",
            bytes,
            limit.mib.as_deref().unwrap_or("unknown MiB"),
            origin_label(origin)
        ),
        (None, Some(true), Some(origin)) => format!(
            "unlimited · origin {}{}",
            origin_label(origin),
            limit
                .reason
                .as_deref()
                .map_or_else(String::new, |reason| format!(" · {reason}"))
        ),
        _ => format!(
            "unknown ({})",
            limit.reason.as_deref().unwrap_or("unavailable")
        ),
    }
}

fn age_limit_text(limit: &AgeLimitStatus) -> String {
    match (limit.age_ns, limit.unlimited, limit.origin) {
        (Some(age_ns), Some(false), Some(origin)) => format!(
            "{} ns ({}) · origin {}",
            age_ns,
            limit.human.as_deref().unwrap_or("unknown"),
            origin_label(origin)
        ),
        (None, Some(true), Some(origin)) => format!(
            "unlimited · origin {}{}",
            origin_label(origin),
            limit
                .reason
                .as_deref()
                .map_or_else(String::new, |reason| format!(" · {reason}"))
        ),
        _ => format!(
            "unknown ({})",
            limit.reason.as_deref().unwrap_or("unavailable")
        ),
    }
}

fn origin_label(origin: agenturm_store::storage_profile::LimitOrigin) -> &'static str {
    match origin {
        agenturm_store::storage_profile::LimitOrigin::Profile => "profile",
        agenturm_store::storage_profile::LimitOrigin::Override => "override",
        agenturm_store::storage_profile::LimitOrigin::Legacy => "legacy",
        agenturm_store::storage_profile::LimitOrigin::Default => "default",
        agenturm_store::storage_profile::LimitOrigin::Protected => "protected",
    }
}

#[cfg(test)]
mod v2_f03_tests {
    use super::*;
    use agenturm_store::storage_profile::{LimitOrigin, ProfileSetting, StorageProfileKind};
    use rusqlite::OptionalExtension;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn v2_f03_configure_parser_accepts_profile_override_and_rejects_bad_values() {
        let parsed = parse(&args(&[
            "configure",
            "--profile",
            "lightweight",
            "--max-size-mib",
            "42",
            "--db",
            "/tmp/preferences.sqlite",
            "--json",
        ]))
        .unwrap();
        assert_eq!(parsed.profile, Some(StorageProfileKind::Lightweight));
        assert_eq!(parsed.max_size_mib, Some(42));
        assert!(parse(&args(&["configure", "--profile", "unknown"])).is_err());
        assert!(parse(&args(&["configure", "--max-size-mib", "zero"])).is_err());
    }

    #[test]
    fn v2_f03_saved_preferences_are_separate_and_override_preset_rules_hold() {
        let db = std::env::temp_dir().join(format!(
            "agenturm-v2-f03-{}-{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let configure = |profile, mib| StorageOptions {
            db: Some(db.clone()),
            json: true,
            cleanup: false,
            compact: false,
            dry_run: false,
            use_saved: false,
            init_protection: false,
            preview: None,
            if_over_budget: false,
            configure: true,
            profile,
            max_size_mib: mib,
        };
        execute_storage(&configure(Some(StorageProfileKind::Lightweight), Some(42))).unwrap();
        let store = agenturm_store::Store::open(&db).unwrap();
        let first = store.storage_preferences().unwrap().unwrap();
        assert_eq!(first.profile(), StorageProfileKind::Lightweight);
        assert_eq!(
            first.effective().max_bytes,
            agenturm_store::storage_profile::EffectiveLimit {
                value: Some(42 * 1024 * 1024),
                origin: LimitOrigin::Override,
            }
        );
        drop(store);
        execute_storage(&configure(Some(StorageProfileKind::Observatory), None)).unwrap();
        let store = agenturm_store::Store::open(&db).unwrap();
        let reset = store.storage_preferences().unwrap().unwrap();
        assert_eq!(reset.profile(), StorageProfileKind::Observatory);
        assert_eq!(reset.effective().max_bytes.origin, LimitOrigin::Profile);
        drop(store);
        execute_storage(&configure(None, Some(77))).unwrap();
        let store = agenturm_store::Store::open(&db).unwrap();
        let override_only = store.storage_preferences().unwrap().unwrap();
        assert_eq!(override_only.profile(), StorageProfileKind::Observatory);
        assert_eq!(
            override_only
                .effective()
                .limit(ProfileSetting::MaxBytes)
                .value,
            Some(77 * 1024 * 1024)
        );
        let status = execute_storage(&StorageOptions {
            db: Some(db.clone()),
            json: true,
            cleanup: false,
            compact: false,
            dry_run: false,
            use_saved: false,
            init_protection: false,
            preview: None,
            if_over_budget: false,
            configure: false,
            profile: None,
            max_size_mib: None,
        })
        .unwrap();
        let status_json: serde_json::Value = serde_json::from_str(&status.output).unwrap();
        assert_eq!(
            status_json["saved_preferences"]["effective_limits"]["max_bytes"]["origin"],
            "override"
        );
        assert_eq!(status_json["active_policy"]["state"], "legacy_unmanaged");
        let active: Option<String> = rusqlite::Connection::open(&db)
            .unwrap()
            .query_row(
                "SELECT value FROM agenturm_store_meta WHERE key = 'storage_profile'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(active, None);
        drop(store);
        let _ = std::fs::remove_file(&db);
        let _ = std::fs::remove_file(db.with_extension("sqlite-wal"));
        let _ = std::fs::remove_file(db.with_extension("sqlite-shm"));
    }

    #[test]
    fn v2_f03_zero_and_overflow_budgets_are_rejected_before_write() {
        assert!(agenturm_store::storage_profile::checked_bytes_from_mib(0).is_err());
        assert!(agenturm_store::storage_profile::checked_bytes_from_mib(u64::MAX).is_err());
    }

    #[test]
    fn v2_f03_status_marks_corrupt_preferences_without_disclosing_them() {
        let db = std::env::temp_dir().join(format!(
            "agenturm-v2-f03-invalid-{}-{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        drop(agenturm_store::Store::open(&db).unwrap());
        let malformed = r#"{"secret":"never-disclose-me"}"#;
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute(
                "INSERT INTO agenturm_store_meta (key, value) VALUES ('storage_preferences', ?1)",
                [malformed],
            )
            .unwrap();
        let output = execute_storage(&StorageOptions {
            db: Some(db.clone()),
            json: true,
            cleanup: false,
            compact: false,
            dry_run: false,
            use_saved: false,
            init_protection: false,
            preview: None,
            if_over_budget: false,
            configure: false,
            profile: None,
            max_size_mib: None,
        })
        .unwrap();
        let status: serde_json::Value = serde_json::from_str(&output.output).unwrap();
        assert_eq!(status["saved_preferences"], serde_json::Value::Null);
        assert_eq!(status["saved_preferences_state"], "invalid");
        assert_eq!(status["active_policy"]["state"], "legacy_unmanaged");
        assert!(!output.output.contains("never-disclose-me"));
        let _ = std::fs::remove_file(&db);
        let _ = std::fs::remove_file(db.with_extension("sqlite-wal"));
        let _ = std::fs::remove_file(db.with_extension("sqlite-shm"));
        let lock = db.with_file_name(format!(
            ".{}.agenturm-writer.lock",
            db.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_file(lock);
    }
}
