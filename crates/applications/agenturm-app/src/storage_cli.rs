//! Read-only storage status command handling and human rendering.

use agenturm_store::storage_status::{
    AgeLimitStatus, ByteLimitStatus, FileSnapshot, ProfileState, StorageStatusKind,
    StorageStatusReport, inspect_storage_status,
};
use std::fmt::Write as _;
use std::path::PathBuf;

const USAGE: &str = "usage: agenturm storage status [--db <path>] [--json]";

/// Options for `agenturm storage`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageOptions {
    pub db: Option<PathBuf>,
    pub json: bool,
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
    if verb != "status" {
        return Err(USAGE.into());
    }
    let mut db = None;
    let mut json = false;
    let mut index = 0;
    while index < flags.len() {
        match flags[index].as_str() {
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
            "--db" | "--json" => {
                return Err(format!("duplicate option {}\n{USAGE}", flags[index]));
            }
            _ => return Err(USAGE.into()),
        }
    }
    Ok(StorageOptions { db, json })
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
    let report = inspect_storage_status(&db);
    let output = if options.json {
        serde_json::to_string_pretty(&report)
            .map(|mut text| {
                text.push('\n');
                text
            })
            .map_err(|_| "cannot encode storage status".to_owned())?
    } else {
        render_human(&report)
    };
    let exit_code = match report.status {
        StorageStatusKind::Ok => 0,
        StorageStatusKind::Missing | StorageStatusKind::Error => 2,
    };
    Ok(StorageCommandOutput { output, exit_code })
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
