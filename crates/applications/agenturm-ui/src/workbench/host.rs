//! Recorded Host drill-down with exact process identity within a retained page.

use super::{CurrentHostSample, WorkCommand, WorkInput, workspace};
use crate::{
    EvidenceRow, EvidenceSpec, EvidenceTable,
    pane_filter::{self, Filter, FilterKey},
};
use agenturm_kernel::{
    HostProcess, HostSample, MetricRow, Observation, ObservationKind, ObservationPage,
};
use ratatui::crossterm::event::KeyCode;
use ratatui::widgets::ListState;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Default)]
pub(super) enum HostLevel {
    #[default]
    Samples,
    Processes(usize),
    ProcessHistory {
        sample: usize,
        process: usize,
    },
}

pub(super) struct Presentation {
    pub table: EvidenceTable,
    pub keys: &'static str,
}

const SAMPLES: EvidenceSpec = EvidenceSpec {
    title: "Host history · archived samples",
    inspector: "Collection status",
    columns: &[("Recorded", 5), ("Source", 4), ("CPU", 3), ("Memory", 4)],
    empty: "No recorded host samples are available.",
};
const INVENTORY: EvidenceSpec = EvidenceSpec {
    title: "Recorded host streams",
    inspector: "Selected stream sample",
    empty: "No recorded host streams are available.",
    ..SAMPLES
};

const PROCESSES: EvidenceSpec = EvidenceSpec {
    title: "Host processes",
    inspector: "Process inspector",
    columns: &[
        ("Process", 3),
        ("PID", 2),
        ("Cwd", 5),
        ("State", 3),
        ("RAM", 3),
        ("CPU ticks", 3),
    ],
    empty: "No known same-user processes were sampled.",
};

const PROCESS_HISTORY: EvidenceSpec = EvidenceSpec {
    title: "Recorded process history · loaded samples · not live",
    inspector: "Process inspector",
    columns: &[("Sample", 3), ("Cwd", 5), ("RAM", 3), ("CPU ticks", 3)],
    empty: "No samples for this exact process.",
};

pub(super) fn current_indices(sample: &HostSample, filter: &Filter) -> Vec<usize> {
    sample
        .processes
        .iter()
        .enumerate()
        .filter_map(|(index, process)| {
            let pid = process.pid.to_string();
            let parent_pid = process.parent_pid.map(|pid| pid.to_string());
            filter
                .matches([
                    process.runtime.label(),
                    &pid,
                    parent_pid.as_deref().unwrap_or_default(),
                    cwd_name(process),
                    process.state.map_or("Unknown", |state| state.label()),
                ])
                .then_some(index)
        })
        .collect()
}

pub(super) fn current_present(
    capture: Option<&CurrentHostSample>,
    filter: &Filter,
) -> Presentation {
    let mut spec = PROCESSES;
    spec.title = "Host now";
    spec.inspector = "Current sample";
    if filter.active() {
        spec.empty = "No matching processes in this sample.";
    }
    let Some(capture) = capture else {
        spec.empty = "Current host sample is unavailable from this reader.";
        spec.inspector = "Collection status";
        return Presentation {
            table: spec.table(Vec::new()),
            keys: "R refresh · Esc back",
        };
    };
    let sample = &capture.sample;
    let recorded = capture.recorded_source.is_some();
    spec.title = match (recorded, sample.processes_partial) {
        (false, false) => "Host now · live sample",
        (false, true) => "Host now · live sample · partial",
        (true, false) => "Recorded host sample · not live",
        (true, true) => "Recorded host sample · not live · partial",
    };
    let rows: Vec<EvidenceRow> = current_indices(sample, filter)
        .into_iter()
        .map(|index| process_row(&sample.processes[index], sample))
        .collect();
    let has_rows = !rows.is_empty();
    let mut table = spec.table(rows);
    table.context = if let Some(source) = &capture.recorded_source {
        table.spec.inspector = "Recorded sample";
        let mut context = recorded_context(source.as_str(), capture.captured_at_unix_ns);
        context.push(detail("Collector state", "Recorded archive · not live"));
        context
    } else {
        vec![
            detail("Captured", workspace::age(capture.captured_at_unix_ns)),
            detail("Collector state", "Live local sample"),
        ]
    };
    table.context.extend(sample_summary(sample));
    let keys = if let Some(keys) = filter.keys() {
        keys
    } else if has_rows {
        "/ search · Enter inspect · R refresh · Esc back"
    } else if filter.active() {
        "/ search · Esc back"
    } else {
        "R refresh · Esc back"
    };
    Presentation { table, keys }
}

fn recorded_context(source: &str, observed_at_unix_ns: u64) -> Vec<MetricRow> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok();
    vec![
        detail("Source", source),
        detail(
            "Recorded",
            if observed_at_unix_ns == 0 {
                "Unknown time".into()
            } else {
                utc_timestamp(observed_at_unix_ns)
            },
        ),
        detail("Recorded age", recorded_age(now, observed_at_unix_ns)),
    ]
}

fn utc_timestamp(nanos: u64) -> String {
    #[cfg(target_os = "linux")]
    if let Ok(at) = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(nanos)) {
        return format!(
            "{} {:02}:{:02}:{:02} UTC",
            at.date(),
            at.hour(),
            at.minute(),
            at.second()
        );
    }
    format!("Unix {}", nanos / 1_000_000_000)
}

fn short_utc_timestamp(nanos: u64) -> String {
    if nanos == 0 {
        return "time unknown".into();
    }
    #[cfg(target_os = "linux")]
    if let Ok(at) = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(nanos)) {
        return format!("{} {:02}:{:02}Z", at.date(), at.hour(), at.minute());
    }
    format!("Unix {}s", nanos / 1_000_000_000)
}

fn recorded_age(now: Option<Duration>, observed_at_unix_ns: u64) -> String {
    let Some(elapsed) = now
        .filter(|_| observed_at_unix_ns > 0)
        .and_then(|now| now.checked_sub(Duration::from_nanos(observed_at_unix_ns)))
    else {
        return "Unknown on viewer clock".into();
    };
    let seconds = elapsed.as_secs();
    match seconds {
        0..=59 => "<1m ago on viewer clock".into(),
        60..=119 => "1m ago on viewer clock".into(),
        120..=3599 => format!("Stale · {}m ago on viewer clock", seconds / 60),
        3600..=86399 => format!("Stale · {}h ago on viewer clock", seconds / 3600),
        _ => format!("Stale · {}d ago on viewer clock", seconds / 86400),
    }
}

fn short_age(now: Option<Duration>, observed_at_unix_ns: u64) -> String {
    let Some(elapsed) = now
        .filter(|_| observed_at_unix_ns > 0)
        .and_then(|now| now.checked_sub(Duration::from_nanos(observed_at_unix_ns)))
    else {
        return "age unknown".into();
    };
    let seconds = elapsed.as_secs();
    match seconds {
        0..=59 => "<1m".into(),
        60..=119 => "1m".into(),
        120..=3599 => format!("Stale {}m", seconds / 60),
        3600..=86399 => format!("Stale {}h", seconds / 3600),
        _ => format!("Stale {}d", seconds / 86400),
    }
}

fn process_row(process: &HostProcess, sample: &HostSample) -> EvidenceRow {
    EvidenceRow {
        cells: vec![
            process.runtime.label().into(),
            process.pid.to_string(),
            cwd_name(process).into(),
            process
                .state
                .map_or("Unknown", |state| state.label())
                .into(),
            memory(process.resident_bytes),
            total_ticks(process),
        ],
        details: process_details(process, sample),
    }
}

impl HostLevel {
    pub fn len(&self, page: &ObservationPage, filter: &Filter) -> usize {
        match *self {
            Self::Samples => page.observations.len(),
            Self::Processes(index) => process_indices(page, index, filter).len(),
            Self::ProcessHistory { sample, process } => occurrences(page, sample, process).count(),
        }
    }

    pub fn filter_key(
        &self,
        page: &ObservationPage,
        filter: &mut Filter,
        cursor: &mut ListState,
        key: KeyCode,
    ) -> bool {
        let Self::Processes(index) = *self else {
            return false;
        };
        let previous = cursor
            .selected()
            .and_then(|row| process_indices(page, index, filter).get(row).copied());
        match filter.key(key) {
            FilterKey::Changed => {
                let visible = process_indices(page, index, filter);
                *cursor =
                    ListState::default().with_selected(pane_filter::selection(&visible, previous));
                true
            }
            FilterKey::Handled => true,
            FilterKey::Ignored => false,
        }
    }

    pub fn action(
        &mut self,
        page: &ObservationPage,
        cursor: &mut ListState,
        filter: &Filter,
        key: KeyCode,
        inventory: bool,
    ) -> WorkInput {
        let index = cursor.selected().unwrap_or_default();
        let (next, selected) = match (&*self, key) {
            (Self::Samples, KeyCode::Esc) => return WorkInput::Close,
            (Self::Samples, KeyCode::Char('r' | 'R' | 'l')) if inventory => {
                return WorkInput::Command(WorkCommand::HostNow);
            }
            (Self::Samples, KeyCode::Char('r' | 'R' | 'l')) => {
                return WorkInput::Command(WorkCommand::HostHistory(None));
            }
            (Self::Samples, KeyCode::Char(']')) if !inventory && page.has_more => {
                return WorkInput::Command(WorkCommand::HostHistory(page.older_position()));
            }
            (Self::Samples, KeyCode::Enter) if sample(page, index).is_some() => {
                (Self::Processes(index), 0)
            }
            (Self::Processes(sample_index), KeyCode::Esc) => (Self::Samples, *sample_index),
            (Self::Processes(sample_index), KeyCode::Enter) => {
                let visible = process_indices(page, *sample_index, filter);
                let Some(&process) = visible.get(index) else {
                    return WorkInput::None;
                };
                (
                    Self::ProcessHistory {
                        sample: *sample_index,
                        process,
                    },
                    0,
                )
            }
            (Self::ProcessHistory { sample, process }, KeyCode::Esc) => {
                let visible = process_indices(page, *sample, filter);
                (
                    Self::Processes(*sample),
                    pane_filter::selection(&visible, Some(*process)).unwrap_or(0),
                )
            }
            _ => return WorkInput::None,
        };
        *self = next;
        *cursor =
            ListState::default().with_selected((self.len(page, filter) != 0).then_some(selected));
        WorkInput::None
    }

    pub fn present(
        &self,
        page: &ObservationPage,
        filter: &Filter,
        inventory: bool,
    ) -> Presentation {
        match *self {
            Self::Samples => {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).ok();
                let empty = page.observations.is_empty();
                let mut spec = if inventory { INVENTORY } else { SAMPLES };
                if empty {
                    spec.inspector = "Collection status";
                }
                let table = spec.table(
                    page.observations
                        .iter()
                        .rev()
                        .map(|row| {
                            let (cpu, memory, sample_context) = match &row.kind {
                                ObservationKind::HostSample(data) => {
                                    (cpu_short(data), memory_short(data), sample_summary(data))
                                }
                                _ => (
                                    "Not reported".into(),
                                    "Not reported".into(),
                                    vec![detail("Sample", "Unavailable")],
                                ),
                            };
                            let mut details =
                                recorded_context(row.harness_id.as_str(), row.observed_at_unix_ns);
                            details.push(detail("Collector state", "Recorded archive · not live"));
                            details.extend(sample_context);
                            EvidenceRow {
                                cells: vec![
                                    format!(
                                        "{} · {}",
                                        short_utc_timestamp(row.observed_at_unix_ns),
                                        short_age(now, row.observed_at_unix_ns)
                                    ),
                                    row.harness_id.as_str().into(),
                                    cpu,
                                    memory,
                                ],
                                details,
                            }
                        })
                        .collect(),
                );
                let mut table = table;
                table.plain_empty = empty;
                Presentation {
                    table,
                    keys: if empty {
                        "R refresh · Esc back"
                    } else if inventory {
                        "Enter choose stream · R refresh streams · Esc back"
                    } else if page.has_more {
                        "Enter choose · ] older · l latest · Esc back"
                    } else {
                        "Enter choose · R refresh · Esc back"
                    },
                }
            }
            Self::Processes(index) => {
                let data = sample(page, index).map(|(_, data)| data);
                let mut spec = PROCESSES;
                if !inventory {
                    spec.title = "Recorded host processes · not live";
                    spec.inspector = "Recorded process";
                }
                if data.is_some_and(|data| data.processes_partial) {
                    spec.title = if inventory {
                        "Host processes · partial"
                    } else {
                        "Recorded host processes · partial · not live"
                    };
                }
                if filter.active() {
                    spec.empty = "No matching processes in this sample.";
                }
                let visible = process_indices(page, index, filter);
                let mut table = spec.table(
                    data.into_iter()
                        .flat_map(|sample| {
                            visible
                                .iter()
                                .map(|index| process_row(&sample.processes[*index], sample))
                        })
                        .collect(),
                );
                table.context = provenance(page, index, inventory);
                let has_rows = !table.rows.is_empty();
                Presentation {
                    table,
                    keys: filter.keys().unwrap_or(if has_rows {
                        "/ search · Enter history · Esc samples"
                    } else {
                        "/ search · Esc samples"
                    }),
                }
            }
            Self::ProcessHistory { sample, process } => {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).ok();
                let mut table = PROCESS_HISTORY.table(
                    occurrences(page, sample, process)
                        .map(|(row, data, process)| {
                            let mut details = process_details(process, data);
                            details.push(detail("Boot", &data.boot_id));
                            details.push(detail(
                                "Recorded age",
                                recorded_age(now, row.observed_at_unix_ns),
                            ));
                            EvidenceRow {
                                cells: vec![
                                    short_utc_timestamp(row.observed_at_unix_ns),
                                    cwd_name(process).into(),
                                    memory(process.resident_bytes),
                                    total_ticks(process),
                                ],
                                details,
                            }
                        })
                        .collect(),
                );
                table.context = inventory_context(page, sample);
                table.context.push(detail(
                    "Latest loaded sample",
                    match newest_presence(page, sample, process) {
                        Some(ProcessPresence::Present) => {
                            "Present in the newest loaded sample for this exact source and boot"
                        }
                        Some(ProcessPresence::Exited) => {
                            "Not present in the newest complete sample · exited or no longer recognized"
                        }
                        Some(ProcessPresence::Unknown) => {
                            "Not observed in the newest partial sample · unknown (may have exited or be inaccessible)"
                        }
                        None => "Exact process identity is unavailable in loaded samples",
                    },
                ));
                let keys = if table.rows.is_empty() {
                    "Esc samples"
                } else {
                    "Esc processes"
                };
                Presentation { table, keys }
            }
        }
    }
}

fn inventory_context(page: &ObservationPage, index: usize) -> Vec<MetricRow> {
    provenance(page, index, true)
}

/// Source, viewer-clock age and recorded timestamp. Hostname is only shown
/// where the exact recorded sample can supply it without displacing process
/// evidence on compact terminals.
fn provenance(page: &ObservationPage, index: usize, hostname: bool) -> Vec<MetricRow> {
    let Some((row, sample)) = sample(page, index) else {
        return Vec::new();
    };
    let mut context = recorded_context(row.harness_id.as_str(), row.observed_at_unix_ns);
    if hostname && let Some(hostname) = &sample.hostname {
        context.push(detail("Hostname", hostname));
    }
    context
}

fn process_indices(page: &ObservationPage, index: usize, filter: &Filter) -> Vec<usize> {
    sample(page, index).map_or_else(Vec::new, |(_, sample)| current_indices(sample, filter))
}

fn sample(page: &ObservationPage, index: usize) -> Option<(&Observation, &HostSample)> {
    let row = page.observations.iter().rev().nth(index)?;
    if let ObservationKind::HostSample(data) = &row.kind {
        return Some((row, data));
    }
    None
}

fn occurrences(
    page: &ObservationPage,
    sample_index: usize,
    process_index: usize,
) -> impl Iterator<Item = (&Observation, &HostSample, &HostProcess)> {
    let identity = sample(page, sample_index).and_then(|(row, data)| {
        let process = data.processes.get(process_index)?;
        Some((
            &row.harness_id,
            data.boot_id.as_str(),
            process.pid,
            process.start_ticks,
        ))
    });
    (0..page.observations.len()).filter_map(move |index| {
        let (source, boot_id, pid, start_ticks) = identity?;
        let (row, data) = sample(page, index)?;
        if &row.harness_id != source || data.boot_id != boot_id {
            return None;
        }
        let process = data
            .processes
            .iter()
            .find(|process| process.pid == pid && process.start_ticks == start_ticks)?;
        Some((row, data, process))
    })
}

/// Whether the exact source/boot/pid/start identity appears in the newest
/// loaded sample for its stream. `None` means the loaded page lacks it;
/// absence in a partial sample stays unknown instead of claiming exit.
fn newest_presence(
    page: &ObservationPage,
    sample_index: usize,
    process_index: usize,
) -> Option<ProcessPresence> {
    let (source, data) = sample(page, sample_index)?;
    let process = data.processes.get(process_index)?;
    let source = &source.harness_id;
    let boot_id = data.boot_id.as_str();
    let (pid, start_ticks) = (process.pid, process.start_ticks);
    for index in 0..page.observations.len() {
        let Some((row, loaded)) = sample(page, index) else {
            continue;
        };
        if &row.harness_id != source || loaded.boot_id != boot_id {
            continue;
        }
        let present = loaded
            .processes
            .iter()
            .any(|process| process.pid == pid && process.start_ticks == start_ticks);
        return Some(if present {
            ProcessPresence::Present
        } else if loaded.processes_partial {
            ProcessPresence::Unknown
        } else {
            ProcessPresence::Exited
        });
    }
    None
}

enum ProcessPresence {
    Present,
    Exited,
    Unknown,
}

fn sample_coverage(sample: &HostSample) -> &'static str {
    if sample.processes_partial {
        "Partial"
    } else {
        "Sampled"
    }
}

fn cpu_totals(sample: &HostSample) -> Option<(u128, u128)> {
    let cpu = sample.cpu?;
    let idle = u128::from(cpu.idle_ticks?);
    let busy = [
        cpu.user_ticks,
        cpu.nice_ticks,
        cpu.system_ticks,
        cpu.io_wait_ticks,
        cpu.irq_ticks,
        cpu.soft_irq_ticks,
        cpu.steal_ticks,
    ]
    .into_iter()
    .flatten()
    .map(u128::from)
    .sum::<u128>();
    let total = idle.checked_add(busy)?;
    (total > 0).then_some((busy, total))
}

fn cpu_busy_percent(sample: &HostSample) -> Option<u128> {
    let (busy, total) = cpu_totals(sample)?;
    // One decimal place, integer arithmetic only.
    let tenths = busy.checked_mul(1000)?.checked_div(total)?;
    Some(tenths)
}

fn format_tenths_percent(tenths: u128) -> String {
    format!("{}.{}%", tenths / 10, tenths % 10)
}

fn cpu_short(sample: &HostSample) -> String {
    cpu_busy_percent(sample).map_or_else(|| "Not reported".into(), format_tenths_percent)
}

fn cpu_summary(sample: &HostSample) -> String {
    match cpu_busy_percent(sample) {
        Some(tenths) => format!(
            "{} busy since boot (reported CPU tick fields)",
            format_tenths_percent(tenths)
        ),
        None => "Not reported by this sample".into(),
    }
}

fn memory_used(sample: &HostSample) -> Option<(u64, u64)> {
    let total = sample.memory_total_bytes?;
    let available = sample.memory_available_bytes?;
    (total > 0 && available <= total).then_some((total - available, total))
}

fn memory_short(sample: &HostSample) -> String {
    memory_used(sample).map_or_else(
        || "Not reported".into(),
        |(used, total)| format!("{} / {}", memory(Some(used)), memory(Some(total))),
    )
}

fn memory_summary(sample: &HostSample) -> String {
    let Some((used, total)) = memory_used(sample) else {
        return "Not reported by this sample".into();
    };
    let percent_tenths = u128::from(used)
        .saturating_mul(1000)
        .checked_div(u128::from(total))
        .unwrap_or(0);
    format!(
        "{} used / {} total ({})",
        memory(Some(used)),
        memory(Some(total)),
        format_tenths_percent(percent_tenths)
    )
}

fn disk_summary(sample: &HostSample) -> String {
    match (sample.disk_free_bytes, sample.disk_total_bytes) {
        (Some(free), Some(total)) if total > 0 && free <= total => {
            let used = total - free;
            let percent_tenths = u128::from(used)
                .saturating_mul(1000)
                .checked_div(u128::from(total))
                .unwrap_or(0);
            format!(
                "{} free / {} total · {} used",
                memory(Some(free)),
                memory(Some(total)),
                format_tenths_percent(percent_tenths)
            )
        }
        _ => "Not reported by this host sample (no free-disk measurement retained)".into(),
    }
}

fn load_text(amount: Option<u64>) -> String {
    amount.map_or_else(
        || "—".into(),
        |value| format!("{}.{:03}", value / 1000, value % 1000),
    )
}

fn sample_summary(sample: &HostSample) -> Vec<MetricRow> {
    let mut rows = Vec::new();
    if let Some(hostname) = &sample.hostname {
        rows.push(detail("Hostname", hostname));
    }
    if let Some(platform) = sample.platform {
        rows.push(detail("Platform", platform.label()));
    }
    rows.push(detail("CPU", cpu_summary(sample)));
    rows.push(detail("Memory", memory_summary(sample)));
    rows.push(detail("Disk", disk_summary(sample)));
    if sample.load_1m_milli.is_some()
        || sample.load_5m_milli.is_some()
        || sample.load_15m_milli.is_some()
    {
        rows.push(detail(
            "Load average",
            format!(
                "1m {} · 5m {} · 15m {}",
                load_text(sample.load_1m_milli),
                load_text(sample.load_5m_milli),
                load_text(sample.load_15m_milli)
            ),
        ));
    }
    if sample.processes_partial {
        rows.push(detail(
            "Process sample",
            format!(
                "{} rows · {} (some same-user processes may be omitted)",
                sample.processes.len(),
                sample_coverage(sample)
            ),
        ));
    }
    rows
}

fn cwd_name(process: &HostProcess) -> &str {
    process.working_directory_name.as_deref().unwrap_or("—")
}

fn process_details(process: &HostProcess, sample: &HostSample) -> Vec<MetricRow> {
    vec![
        detail(
            "Process",
            format!(
                "{} · PID {} · {}",
                process.runtime.label(),
                process.pid,
                process.state.map_or("Unknown state", |state| state.label())
            ),
        ),
        detail(
            "Working directory",
            process
                .working_directory_name
                .as_deref()
                .unwrap_or("Unavailable"),
        ),
        detail(
            "Parent PID",
            process
                .parent_pid
                .map_or_else(|| "Unavailable".into(), |pid| pid.to_string()),
        ),
        detail(
            "RSS",
            format!(
                "{} · start {} ticks",
                memory(process.resident_bytes),
                process.start_ticks
            ),
        ),
        detail(
            "CPU",
            format!(
                "user {} · system {} ticks",
                counter(process.user_ticks),
                counter(process.system_ticks)
            ),
        ),
        detail(
            "Clock",
            format!("{} ticks/sec", counter(sample.clock_ticks_per_second)),
        ),
    ]
}

fn detail(label: &str, value: impl Into<String>) -> MetricRow {
    MetricRow {
        label: label.into(),
        value: value.into(),
    }
}

fn total_ticks(process: &HostProcess) -> String {
    let total = process
        .user_ticks
        .zip(process.system_ticks)
        .and_then(|(user, system)| user.checked_add(system));
    counter(total)
}

fn counter(value: Option<u64>) -> String {
    value.map_or_else(|| "unknown".into(), |number| number.to_string())
}

fn memory(bytes: Option<u64>) -> String {
    bytes.map_or_else(
        || "Not reported".into(),
        |bytes| {
            if bytes >= 1024 * 1024 * 1024 {
                let gib = bytes / (1024 * 1024 * 1024);
                let tenths = (bytes % (1024 * 1024 * 1024)) / (1024 * 1024 * 1024 / 10);
                format!("{gib}.{tenths} GiB")
            } else if bytes >= 1024 * 1024 {
                format!("{} MiB", bytes / (1024 * 1024))
            } else {
                format!("{} KiB", bytes / 1024)
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::{ExtensionId, HostProcessState, HostRuntime, ObservationIdentity};
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn process_history_marks_an_exact_process_missing_from_the_newest_loaded_sample() {
        let host = |event: &str, processes: Vec<HostProcess>| Observation {
            harness_id: ExtensionId::parse("host.a").unwrap(),
            event_id: event.into(),
            revision: 0,
            identity: ObservationIdentity::source(),
            observed_at_unix_ns: 1,
            kind: ObservationKind::HostSample(HostSample {
                boot_id: "boot-a".into(),
                hostname: Some("fixture-host.example".into()),
                platform: Some(agenturm_kernel::HostPlatform::Linux),
                clock_ticks_per_second: Some(100),
                cpu: None,
                load_1m_milli: None,
                load_5m_milli: None,
                load_15m_milli: None,
                memory_available_bytes: None,
                memory_total_bytes: None,
                disk_free_bytes: None,
                disk_total_bytes: None,
                processes_partial: false,
                processes,
            }),
        };
        let process = |pid| HostProcess {
            pid,
            parent_pid: None,
            start_ticks: 7,
            runtime: HostRuntime::Codex,
            state: Some(HostProcessState::Sleeping),
            resident_bytes: None,
            user_ticks: None,
            system_ticks: None,
            working_directory_name: Some("fixture-project".into()),
        };
        let page = ObservationPage {
            observations: vec![
                host("older", vec![process(42)]),
                host("newer", vec![process(43)]),
            ],
            ..ObservationPage::default()
        };
        // Newest first: sample 0 is `newer`, which no longer contains PID 42.
        assert!(matches!(
            newest_presence(&page, 1, 0),
            Some(ProcessPresence::Exited)
        ));
        assert!(matches!(
            newest_presence(&page, 0, 0),
            Some(ProcessPresence::Present)
        ));
        let view = HostLevel::ProcessHistory {
            sample: 1,
            process: 0,
        }
        .present(&page, &Filter::default(), false);
        assert!(view.table.context.iter().any(|row| {
            row.label == "Latest loaded sample" && row.value.contains("Not present in the newest")
        }));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| view.table.draw(frame, frame.area(), 0))
            .unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(screen.contains("exited or no"), "{screen}");
        assert!(screen.contains("Recorded process history"), "{screen}");
        let mut partial = page.clone();
        if let ObservationKind::HostSample(sample) = &mut partial.observations[1].kind {
            sample.processes_partial = true;
        }
        assert!(matches!(
            newest_presence(&partial, 1, 0),
            Some(ProcessPresence::Unknown)
        ));
    }

    #[test]
    fn recorded_age_uses_the_viewer_clock_with_future_and_zero_unknown() {
        let now = Some(Duration::from_secs(500));
        assert_eq!(recorded_age(now, 0), "Unknown on viewer clock");
        assert_eq!(
            recorded_age(None, 495_000_000_000),
            "Unknown on viewer clock"
        );
        assert_eq!(
            recorded_age(now, 501_000_000_000),
            "Unknown on viewer clock"
        );
        assert_eq!(recorded_age(now, 381_000_000_000), "1m ago on viewer clock");
        assert_eq!(
            recorded_age(now, 380_000_000_000),
            "Stale · 2m ago on viewer clock"
        );
    }

    #[test]
    fn process_history_keeps_source_boot_and_start_identity() {
        let event = |id: &str, source: &str, boot_id: &str, start_ticks| Observation {
            harness_id: ExtensionId::parse(source).unwrap(),
            event_id: id.into(),
            revision: 0,
            identity: ObservationIdentity::source(),
            observed_at_unix_ns: 0,
            kind: ObservationKind::HostSample(HostSample {
                boot_id: boot_id.into(),
                hostname: Some("fixture-host.example".into()),
                platform: Some(agenturm_kernel::HostPlatform::Linux),
                clock_ticks_per_second: Some(100),
                cpu: None,
                load_1m_milli: Some(0),
                load_5m_milli: None,
                load_15m_milli: None,
                memory_available_bytes: Some(0),
                memory_total_bytes: None,
                processes_partial: false,
                disk_free_bytes: None,
                disk_total_bytes: None,
                processes: vec![HostProcess {
                    pid: 12,
                    parent_pid: match id {
                        "selected" | "reused-pid" => Some(493),
                        "former-parent" => Some(494),
                        _ => None,
                    },
                    start_ticks,
                    runtime: HostRuntime::Codex,
                    state: Some(HostProcessState::Sleeping),
                    resident_bytes: None,
                    user_ticks: Some(0),
                    system_ticks: None,
                    working_directory_name: (id == "selected").then(|| "fixture-project".into()),
                }],
            }),
        };
        let page = ObservationPage {
            observations: vec![
                event("reused-pid", "host.a", "boot-a", 10),
                event("other-boot", "host.a", "boot-b", 11),
                event("other-source", "host.b", "boot-a", 11),
                event("same-process", "host.a", "boot-a", 11),
                event("former-parent", "host.a", "boot-a", 11),
                event("selected", "host.a", "boot-a", 11),
            ],
            ..ObservationPage::default()
        };
        let events: Vec<_> = occurrences(&page, 0, 0)
            .map(|(row, _, _)| row.event_id.as_str())
            .collect();
        assert_eq!(events, ["selected", "former-parent", "same-process"]);
        let view = HostLevel::ProcessHistory {
            sample: 0,
            process: 0,
        }
        .present(&page, &Filter::default(), false);
        let context = |label: &str| {
            view.table
                .context
                .iter()
                .find(|row| row.label == label)
                .map(|row| row.value.as_str())
        };
        assert!(
            context("Latest loaded sample")
                .is_some_and(|value| value.starts_with("Present in the newest"))
        );
        assert_eq!(context("Source"), Some("host.a"));
        let selected = &view.table.rows[0];
        assert_eq!(selected.cells[1], "fixture-project");
        assert!(
            selected
                .details
                .iter()
                .any(|row| row.label == "Working directory" && row.value == "fixture-project")
        );
        assert!(
            selected.details.iter().any(
                |row| row.label == "CPU" && row.value.contains("user 0 · system unknown ticks")
            )
        );
        assert_eq!(view.table.rows[1].cells[1], "—");
        assert!(
            view.table.rows[2]
                .details
                .iter()
                .any(|row| row.label == "Working directory" && row.value == "Unavailable")
        );
        for (row, expected) in view.table.rows.iter().zip(["493", "494", "Unavailable"]) {
            assert!(
                row.details
                    .iter()
                    .any(|row| row.label == "Parent PID" && row.value == expected)
            );
        }
        let processes = HostLevel::Processes(0).present(&page, &Filter::default(), false);
        assert_eq!(
            processes.table.spec.title,
            "Recorded host processes · not live"
        );
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| processes.table.draw(frame, frame.area(), 0))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let screen = buffer
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(
                screen.contains("Recorded host processes")
                    && screen.contains("Cwd")
                    && screen.contains("fixture-project")
                    && screen.contains("Parent PID  493"),
                "{width}×{height}: {screen}"
            );
            terminal
                .draw(|frame| view.table.draw(frame, frame.area(), 0))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let screen = buffer
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(
                screen.contains("Recorded process history")
                    && screen.contains("Source  host.a")
                    && screen.contains("Latest loaded sample"),
                "{width}×{height}: {screen}"
            );
        }

        let current = |mut sample: HostSample| {
            sample.processes.insert(
                0,
                HostProcess {
                    parent_pid: Some(494),
                    working_directory_name: Some("unrelated-project".into()),
                    start_ticks: 3,
                    ..sample.processes[0].clone()
                },
            );
            super::super::WorkResult::HostNow(Some(Box::new(CurrentHostSample {
                captured_at_unix_ns: 0,
                recorded_source: None,
                sample,
            })))
        };
        let ObservationKind::HostSample(sample) = event("selected", "host.a", "boot-a", 11).kind
        else {
            unreachable!()
        };
        let mut work = super::super::Workbench::new(current(sample.clone()), None);
        for key in std::iter::once(KeyCode::Char('/'))
            .chain(
                "CODEX 12 493 Sleeping fixture-project"
                    .chars()
                    .map(KeyCode::Char),
            )
            .chain([KeyCode::Enter])
        {
            assert!(work.host_filter_key(key));
        }
        assert_eq!(
            work.current_process_identity(),
            Some((None, "boot-a".into(), 12, 11))
        );
        assert!(work.host_filter_key(KeyCode::Esc));
        assert_eq!(work.cursor.selected(), Some(1));
        let mut next = current(sample);
        let super::super::WorkResult::HostNow(Some(capture)) = &mut next else {
            unreachable!()
        };
        capture.sample.processes.swap(0, 1);
        work.apply(next);
        assert_eq!(
            work.current_process_identity(),
            Some((None, "boot-a".into(), 12, 11))
        );
        assert_eq!(work.cursor.selected(), Some(0));

        let recorded = |source: &str, sample: HostSample| {
            let super::super::WorkResult::HostNow(Some(mut capture)) = current(sample) else {
                unreachable!()
            };
            capture.recorded_source = Some(ExtensionId::parse(source).unwrap());
            capture.captured_at_unix_ns = 10_000_000_000;
            capture
        };
        let ObservationKind::HostSample(sample) = event("selected", "host.a", "boot-a", 11).kind
        else {
            unreachable!()
        };
        let remote = recorded("host.a", sample.clone());
        let view = current_present(Some(&remote), &Filter::default());
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| view.table.draw(frame, frame.area(), 1))
                .unwrap();
            let screen = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(
                screen.contains("Recorded host sample · not live"),
                "{width}×{height}: {screen}"
            );
            if width >= 80 {
                assert!(
                    screen.contains("Source  host.a")
                        && screen.contains("Stale")
                        && screen.contains("Hostname  fixture-host.example"),
                    "{width}×{height}: {screen}"
                );
            }
            if width >= 120 {
                assert!(
                    screen.contains("Recorded  1970-01-01 00:00:10 UTC")
                        && screen.contains("CPU  Not reported by this sample")
                        && screen.contains("Memory  Not reported by this sample")
                        && screen.contains("Disk  Not reported by this host sample"),
                    "{width}×{height}: {screen}"
                );
            }
        }
        let mut work =
            super::super::Workbench::new(super::super::WorkResult::HostNow(Some(remote)), None);
        work.cursor.select(Some(1));
        work.apply(super::super::WorkResult::HostNow(Some(recorded(
            "host.a",
            sample.clone(),
        ))));
        assert_eq!(work.cursor.selected(), Some(1));
        work.apply(super::super::WorkResult::HostNow(Some(recorded(
            "host.b", sample,
        ))));
        assert_eq!(work.cursor.selected(), Some(0));

        let key = |code| {
            ratatui::crossterm::event::KeyEvent::new(
                code,
                ratatui::crossterm::event::KeyModifiers::NONE,
            )
        };
        let stream = |source, at| Observation {
            observed_at_unix_ns: at,
            ..event("selected", source, "boot-a", 11)
        };
        let inventory = |rows| {
            super::super::WorkResult::HostInventory(ObservationPage {
                observations: rows,
                ..ObservationPage::default()
            })
        };
        let mut work = super::super::Workbench::new(
            inventory(vec![stream("host.a", 10), stream("host.b", 20)]),
            None,
        );
        work.cursor.select(Some(1));
        assert!(matches!(
            work.key(key(KeyCode::Char('R'))),
            WorkInput::Command(WorkCommand::HostNow)
        ));
        work.apply(inventory(vec![stream("host.b", 20), stream("host.a", 30)]));
        assert_eq!(work.cursor.selected(), Some(0));
        assert!(matches!(work.key(key(KeyCode::Enter)), WorkInput::None));
        assert!(matches!(work.host_level, HostLevel::Processes(0)));
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| {
                    work.draw(
                        frame,
                        frame.area(),
                        false,
                        None,
                        &crate::workspace::command_center::CatalogLabels::default(),
                    )
                })
                .unwrap();
            let screen = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(
                screen.contains("Host processes")
                    && screen.contains("Source  host.a")
                    && screen.contains("Recorded age")
                    && screen.contains("Recorded  1970-01-01 00:00:00 UTC"),
                "{width}×{height}: {screen}"
            );
        }
        assert!(matches!(work.key(key(KeyCode::Esc)), WorkInput::None));
        assert!(matches!(work.host_level, HostLevel::Samples));
        assert_eq!(work.cursor.selected(), Some(0));
    }
    fn sample_with_resources() -> HostSample {
        HostSample {
            boot_id: "boot-a".into(),
            hostname: Some("fixture-host.example".into()),
            platform: Some(agenturm_kernel::HostPlatform::Linux),
            clock_ticks_per_second: Some(100),
            cpu: Some(agenturm_kernel::HostCpu {
                user_ticks: Some(30),
                nice_ticks: Some(0),
                system_ticks: Some(0),
                idle_ticks: Some(70),
                io_wait_ticks: None,
                irq_ticks: None,
                soft_irq_ticks: None,
                steal_ticks: None,
            }),
            load_1m_milli: Some(1200),
            load_5m_milli: Some(900),
            load_15m_milli: Some(700),
            memory_total_bytes: Some(8 * 1024 * 1024 * 1024),
            memory_available_bytes: Some(2 * 1024 * 1024 * 1024),
            disk_free_bytes: Some(300 * 1024 * 1024 * 1024),
            disk_total_bytes: Some(500 * 1024 * 1024 * 1024),
            processes_partial: false,
            processes: vec![HostProcess {
                pid: 12,
                parent_pid: None,
                start_ticks: 7,
                runtime: HostRuntime::Codex,
                state: Some(HostProcessState::Sleeping),
                resident_bytes: Some(128 * 1024 * 1024),
                user_ticks: None,
                system_ticks: None,
                working_directory_name: Some("fixture-project".into()),
            }],
        }
    }

    fn context_value<'a>(view: &'a Presentation, label: &str) -> Option<&'a str> {
        view.table
            .context
            .iter()
            .find(|row| row.label == label)
            .map(|row| row.value.as_str())
    }

    #[test]
    fn host_archive_without_samples_has_one_empty_reason_and_no_inspect_hint() {
        let view =
            HostLevel::Samples.present(&ObservationPage::default(), &Filter::default(), false);
        assert!(view.table.rows.is_empty());
        assert_eq!(
            view.table.spec.empty,
            "No recorded host samples are available."
        );
        assert!(!view.keys.contains("Enter"), "{}", view.keys);
        assert!(!view.keys.contains("inspect") && !view.keys.contains("choose"));
        assert!(!view.keys.contains("l latest") && !view.keys.contains("]"));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| view.table.draw(frame, frame.area(), 0))
            .unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert_eq!(
            screen
                .matches("No recorded host samples are available.")
                .count(),
            1,
            "{screen}"
        );
    }

    #[test]
    fn host_sample_shows_fresh_cpu_used_memory_disk_occupancy_and_collector_state() {
        let sample = sample_with_resources();
        let live = CurrentHostSample {
            captured_at_unix_ns: 10_000_000_000,
            recorded_source: None,
            sample: sample.clone(),
        };
        let view = current_present(Some(&live), &Filter::default());
        assert_eq!(view.table.spec.title, "Host now · live sample");
        assert!(context_value(&view, "CPU").unwrap().contains("30.0% busy"));
        assert_eq!(
            context_value(&view, "Memory").unwrap(),
            "6.0 GiB used / 8.0 GiB total (75.0%)"
        );
        assert_eq!(
            context_value(&view, "Disk").unwrap(),
            "300.0 GiB free / 500.0 GiB total · 40.0% used"
        );
        assert!(
            context_value(&view, "Collector state")
                .unwrap()
                .contains("Live local sample")
        );
        assert!(
            context_value(&view, "Load average")
                .unwrap()
                .contains("1m 1.200")
        );
        assert!(view.keys.contains("Enter inspect"));

        // A historical recorded sample is dated and never labelled live.
        let recorded = CurrentHostSample {
            captured_at_unix_ns: 10_000_000_000,
            recorded_source: Some(ExtensionId::parse("host.archive").unwrap()),
            sample,
        };
        let historical = current_present(Some(&recorded), &Filter::default());
        assert!(historical.table.spec.title.contains("not live"));
        assert_eq!(
            context_value(&historical, "Collector state").unwrap(),
            "Recorded archive · not live"
        );
        assert!(
            context_value(&historical, "Recorded")
                .unwrap()
                .starts_with("1970-01-01 00:00:10 UTC")
        );
        assert!(
            context_value(&historical, "Recorded age")
                .unwrap()
                .contains("Stale")
        );
        // Archive rows similarly show the date/age and CPU/memory cells.
        let page = ObservationPage {
            observations: vec![Observation {
                harness_id: ExtensionId::parse("host.archive").unwrap(),
                event_id: "sample".into(),
                revision: 0,
                identity: ObservationIdentity::source(),
                observed_at_unix_ns: 10_000_000_000,
                kind: ObservationKind::HostSample(recorded.sample.clone()),
            }],
            ..ObservationPage::default()
        };
        let archive = HostLevel::Samples.present(&page, &Filter::default(), false);
        assert_eq!(archive.table.rows.len(), 1);
        let cells = &archive.table.rows[0].cells;
        assert!(cells[0].starts_with("1970-01-01 00:00Z"), "{cells:?}");
        assert!(cells[0].contains("Stale"), "{cells:?}");
        assert_eq!(cells[2], "30.0%");
        assert_eq!(cells[3], "6.0 GiB / 8.0 GiB");
        assert!(
            archive.table.rows[0]
                .details
                .iter()
                .any(|row| row.label == "Collector state" && row.value.contains("not live"))
        );
        assert!(archive.table.rows[0].details.iter().any(
            |row| row.label == "Disk" && row.value.contains("300.0 GiB free / 500.0 GiB total")
        ));
        assert!(archive.keys.contains("Enter choose"));
    }

    #[test]
    fn host_empty_current_sample_and_filtered_view_drop_inspect_hints() {
        let unavailable = current_present(None, &Filter::default());
        assert_eq!(
            unavailable.table.spec.empty,
            "Current host sample is unavailable from this reader."
        );
        assert!(!unavailable.keys.contains("Enter"));
        let sample = sample_with_resources();
        let live = CurrentHostSample {
            captured_at_unix_ns: 10_000_000_000,
            recorded_source: None,
            sample,
        };
        let filter = Filter::with_query("does-not-match".into());
        let filtered = current_present(Some(&live), &filter);
        assert!(filtered.table.rows.is_empty());
        assert!(!filtered.keys.contains("Enter"));
        assert!(filtered.keys.contains("Esc"));
        // Without disk fields the sample keeps the honest absent fallback.
        let mut absent_disk = sample_with_resources();
        absent_disk.disk_free_bytes = None;
        absent_disk.disk_total_bytes = None;
        let fallback = CurrentHostSample {
            captured_at_unix_ns: 10_000_000_000,
            recorded_source: None,
            sample: absent_disk,
        };
        let view = current_present(Some(&fallback), &Filter::default());
        assert_eq!(
            context_value(&view, "Disk").unwrap(),
            "Not reported by this host sample (no free-disk measurement retained)"
        );
    }
}
