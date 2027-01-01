//! Durable, source-scoped Linux and macOS host measurements.

use serde::{Deserialize, Serialize};

pub const MAX_HOST_PROCESSES: usize = 32;

pub fn is_host_source(source: &str) -> bool {
    source
        .strip_prefix("host.")
        .is_some_and(|label| !label.is_empty())
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostSample {
    pub boot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<HostPlatform>,
    pub clock_ticks_per_second: Option<u64>,
    pub cpu: Option<HostCpu>,
    pub load_1m_milli: Option<u64>,
    pub load_5m_milli: Option<u64>,
    pub load_15m_milli: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub memory_available_bytes: Option<u64>,
    /// Free bytes available to the caller on the sampled filesystem root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_free_bytes: Option<u64>,
    /// Total bytes on the sampled filesystem root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_total_bytes: Option<u64>,
    pub processes: Vec<HostProcess>,
    pub processes_partial: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HostPlatform {
    Linux,
    #[serde(rename = "macos")]
    MacOs,
}

impl HostPlatform {
    pub fn label(self) -> &'static str {
        match self {
            Self::Linux => "Linux",
            Self::MacOs => "macOS",
        }
    }
}

/// Cumulative CPU counters across the host CPUs since this boot. Values use
/// the platform clock tick rate recorded in `HostSample::clock_ticks_per_second`
/// (Linux USER_HZ ticks and Darwin `host_processor_info` CPU ticks). Guest time
/// is included in Linux user/nice counters. Fields a platform cannot supply
/// are absent rather than zero.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostCpu {
    pub user_ticks: Option<u64>,
    pub nice_ticks: Option<u64>,
    pub system_ticks: Option<u64>,
    pub idle_ticks: Option<u64>,
    pub io_wait_ticks: Option<u64>,
    pub irq_ticks: Option<u64>,
    pub soft_irq_ticks: Option<u64>,
    pub steal_ticks: Option<u64>,
}

impl HostSample {
    pub const MAX_HOSTNAME_BYTES: usize = 64;

    pub fn valid_hostname(value: &str) -> bool {
        !value.is_empty()
            && value.len() <= Self::MAX_HOSTNAME_BYTES
            && value.split('.').all(|label| {
                label
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                    && label
                        .as_bytes()
                        .last()
                        .is_some_and(u8::is_ascii_alphanumeric)
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
    }

    pub fn is_valid(&self) -> bool {
        let disk_valid = match (self.disk_free_bytes, self.disk_total_bytes) {
            (None, None) => true,
            (Some(free), Some(total)) => total > 0 && free <= total,
            _ => false,
        };
        valid_boot_id(&self.boot_id)
            && self.hostname.as_deref().is_none_or(Self::valid_hostname)
            && self.clock_ticks_per_second.is_none_or(|value| value > 0)
            && disk_valid
            && self.processes.len() <= MAX_HOST_PROCESSES
            && self.processes.iter().all(|process| {
                process.pid > 0
                    && process
                        .parent_pid
                        .is_none_or(|pid| pid > 0 && pid != process.pid)
                    && process
                        .working_directory_name
                        .as_deref()
                        .is_none_or(HostProcess::valid_working_directory_name)
            })
            && self
                .processes
                .windows(2)
                .all(|pair| pair[0].pid < pair[1].pid)
    }
}

fn valid_boot_id(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        })
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostProcess {
    pub pid: u32,
    /// Parent PID observed during this sample. It does not identify a retained process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_pid: Option<u32>,
    pub start_ticks: u64,
    pub runtime: HostRuntime,
    pub state: Option<HostProcessState>,
    pub resident_bytes: Option<u64>,
    pub user_ticks: Option<u64>,
    pub system_ticks: Option<u64>,
    /// Basename observed during this process sample. The path is discarded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory_name: Option<String>,
}

impl HostProcess {
    pub const MAX_WORKING_DIRECTORY_NAME_BYTES: usize = 128;

    pub fn valid_working_directory_name(value: &str) -> bool {
        !value.is_empty()
            && value.len() <= Self::MAX_WORKING_DIRECTORY_NAME_BYTES
            && value.trim() == value
            && !matches!(value, "." | "..")
            && !value.ends_with(" (deleted)")
            && !value.chars().any(|character| {
                character.is_control()
                    || matches!(character, '/' | '\\' | '\u{061c}' | '\u{200e}' | '\u{200f}'
                        | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HostRuntime {
    Agenturm,
    PluginHost,
    StorageService,
    CodexAdapter,
    PiAdapter,
    ClaudeAdapter,
    KiroAdapter,
    OpenCodeAdapter,
    Connector,
    Codex,
    Pi,
    Claude,
    Kiro,
    OpenCode,
}

impl HostRuntime {
    pub fn label(self) -> &'static str {
        match self {
            Self::Agenturm => "Agenturm",
            Self::PluginHost => "Plugin host",
            Self::StorageService => "Storage service",
            Self::CodexAdapter => "Codex adapter",
            Self::PiAdapter => "Pi adapter",
            Self::ClaudeAdapter => "Claude adapter",
            Self::KiroAdapter => "Kiro adapter",
            Self::OpenCodeAdapter => "OpenCode adapter",
            Self::Connector => "Connector",
            Self::Codex => "Codex",
            Self::Pi => "Pi",
            Self::Claude => "Claude",
            Self::Kiro => "Kiro",
            Self::OpenCode => "OpenCode",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HostProcessState {
    Running,
    Sleeping,
    Uninterruptible,
    Stopped,
    Tracing,
    Idle,
    Parked,
}

impl HostProcessState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Sleeping => "Sleeping",
            Self::Uninterruptible => "Uninterruptible",
            Self::Stopped => "Stopped",
            Self::Tracing => "Tracing stop",
            Self::Idle => "Idle",
            Self::Parked => "Parked",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_host_sample_round_trips_without_hostname_and_rejects_unsafe_labels() {
        let prior = serde_json::json!({
            "boot_id": "11111111-1111-1111-1111-111111111111",
            "clock_ticks_per_second": null, "cpu": null, "load_1m_milli": null,
            "load_5m_milli": null, "load_15m_milli": null, "memory_total_bytes": null,
            "memory_available_bytes": null, "processes": [], "processes_partial": false,
        });
        let sample: HostSample = serde_json::from_value(prior.clone()).unwrap();
        assert!(sample.hostname.is_none() && sample.platform.is_none() && sample.is_valid());
        assert_eq!(serde_json::to_value(sample).unwrap(), prior);
        let mut linux = prior.clone();
        linux["platform"] = serde_json::json!("linux");
        let sample: HostSample = serde_json::from_value(linux.clone()).unwrap();
        assert_eq!(sample.platform, Some(HostPlatform::Linux));
        assert_eq!(HostPlatform::Linux.label(), "Linux");
        assert_eq!(serde_json::to_value(sample).unwrap(), linux);
        let mut macos = prior.clone();
        macos["platform"] = serde_json::json!("macos");
        let sample: HostSample = serde_json::from_value(macos.clone()).unwrap();
        assert_eq!(sample.platform, Some(HostPlatform::MacOs));
        assert_eq!(HostPlatform::MacOs.label(), "macOS");
        assert_eq!(serde_json::to_value(sample).unwrap(), macos);
        linux["platform"] = serde_json::json!("unknown");
        assert!(serde_json::from_value::<HostSample>(linux).is_err());
        for valid in ["capture-1", "node.example", "UPPER-1", &"n".repeat(64)] {
            let mut named = prior.clone();
            named["hostname"] = serde_json::json!(valid);
            let parsed: HostSample = serde_json::from_value(named.clone()).unwrap();
            assert!(parsed.is_valid(), "{valid:?}");
            assert_eq!(serde_json::to_value(parsed).unwrap(), named);
        }
        for invalid in [
            "",
            ".",
            "a..b",
            "a.-b",
            "-a",
            "a-",
            "a/b",
            "a\\b",
            " a",
            "a\n",
            "a\u{202e}",
            &"n".repeat(65),
        ] {
            let mut named = prior.clone();
            named["hostname"] = serde_json::json!(invalid);
            assert!(
                !serde_json::from_value::<HostSample>(named)
                    .unwrap()
                    .is_valid(),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn legacy_host_process_payload_round_trips_without_a_directory_or_parent() {
        let prior = serde_json::json!({"pid":12,"start_ticks":1,"runtime":"codex","state":null,
            "resident_bytes":null,"user_ticks":null,"system_ticks":null});
        let process: HostProcess = serde_json::from_value(prior.clone()).unwrap();
        assert!(process.working_directory_name.is_none());
        assert!(process.parent_pid.is_none());
        assert_eq!(serde_json::to_value(process).unwrap(), prior);
    }

    #[test]
    fn retained_host_sample_preserves_only_a_valid_parent_pid() {
        let mut retained = serde_json::json!({
            "boot_id": "11111111-1111-1111-1111-111111111111", "processes_partial": false,
            "processes": [{"pid":12,"parent_pid":9,"start_ticks":1,"runtime":"codex",
                "state":null,"resident_bytes":null,"user_ticks":null,"system_ticks":null}]
        });
        let sample: HostSample = serde_json::from_value(retained.clone()).unwrap();
        assert!(sample.is_valid());
        assert_eq!(sample.processes[0].parent_pid, Some(9));
        let restored: HostSample =
            serde_json::from_slice(&serde_json::to_vec(&sample).unwrap()).unwrap();
        assert_eq!(restored, sample);
        for invalid in [0, 12] {
            retained["processes"][0]["parent_pid"] = serde_json::json!(invalid);
            let sample: HostSample = serde_json::from_value(retained.clone()).unwrap();
            assert!(!sample.is_valid());
        }
    }

    #[test]
    fn working_directory_labels_cannot_be_paths_or_controls() {
        assert!(HostProcess::valid_working_directory_name("作業 tree"));
        for invalid in [
            "",
            "/home/user/repo",
            "project (deleted)",
            "a\\b",
            "..",
            " spaced",
            "a\u{202e}b",
            "line\nfeed",
        ] {
            assert!(!HostProcess::valid_working_directory_name(invalid));
        }
        assert!(!HostProcess::valid_working_directory_name(&"x".repeat(129)));
    }
    #[test]
    fn host_disk_fields_are_optional_validated_and_round_trip() {
        let prior = serde_json::json!({
            "boot_id": "11111111-1111-1111-1111-111111111111",
            "clock_ticks_per_second": null, "cpu": null, "load_1m_milli": null,
            "load_5m_milli": null, "load_15m_milli": null, "memory_total_bytes": null,
            "memory_available_bytes": null, "processes": [], "processes_partial": false,
        });
        let old: HostSample = serde_json::from_value(prior.clone()).unwrap();
        assert_eq!(old.disk_free_bytes, None);
        assert_eq!(old.disk_total_bytes, None);
        assert_eq!(serde_json::to_value(&old).unwrap(), prior);

        let mut with_disk = prior.clone();
        with_disk["disk_free_bytes"] = serde_json::json!(300_u64);
        with_disk["disk_total_bytes"] = serde_json::json!(500_u64);
        let sample: HostSample = serde_json::from_value(with_disk.clone()).unwrap();
        assert_eq!(sample.disk_free_bytes, Some(300));
        assert_eq!(sample.disk_total_bytes, Some(500));
        assert!(sample.is_valid());
        assert_eq!(serde_json::to_value(&sample).unwrap(), with_disk);

        // Zero total, free greater than total, or only one half are invalid.
        for (free, total) in [
            (Some(0), Some(0)),
            (Some(501), Some(500)),
            (Some(1), None),
            (None, Some(500)),
        ] {
            let mut invalid = prior.clone();
            if let Some(free) = free {
                invalid["disk_free_bytes"] = serde_json::json!(free);
            }
            if let Some(total) = total {
                invalid["disk_total_bytes"] = serde_json::json!(total);
            }
            let sample: HostSample = serde_json::from_value(invalid).unwrap();
            assert!(!sample.is_valid(), "{free:?}/{total:?}");
        }
        // Full disk with zero free bytes remains a valid measurement.
        let mut full = prior;
        full["disk_free_bytes"] = serde_json::json!(0_u64);
        full["disk_total_bytes"] = serde_json::json!(500_u64);
        let sample: HostSample = serde_json::from_value(full).unwrap();
        assert!(sample.is_valid());
    }
}
