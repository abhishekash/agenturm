//! Platform-native host sampling for explicit local and broker collectors.

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod conversions {
    use agenturm_kernel::{HostCpu, HostSample};

    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub(super) struct CpuCounters {
        pub(super) user: u64,
        pub(super) system: u64,
        pub(super) idle: u64,
        pub(super) nice: u64,
    }

    pub(super) fn available_memory_bytes(
        free_pages: u64,
        inactive_pages: u64,
        speculative_pages: u64,
        page_size: u64,
    ) -> Option<u64> {
        if page_size == 0 {
            return None;
        }
        let pages = free_pages
            .checked_add(inactive_pages)?
            .checked_add(speculative_pages)?;
        pages.checked_mul(page_size)
    }

    pub(super) fn load_milli_from_f64(value: f64) -> Option<u64> {
        if !value.is_finite() || value < 0.0 {
            return None;
        }
        let milli = (value * 1000.0).round();
        if !milli.is_finite() || milli < 0.0 || milli >= u64::MAX as f64 {
            return None;
        }
        Some(milli as u64)
    }

    pub(super) fn aggregate_cpu(
        counters: impl IntoIterator<Item = CpuCounters>,
    ) -> Option<HostCpu> {
        let mut any = false;
        let (mut user, mut system, mut idle, mut nice) = (0_u64, 0_u64, 0_u64, 0_u64);
        for cpu in counters {
            any = true;
            user = user.checked_add(cpu.user)?;
            system = system.checked_add(cpu.system)?;
            idle = idle.checked_add(cpu.idle)?;
            nice = nice.checked_add(cpu.nice)?;
        }
        any.then_some(HostCpu {
            user_ticks: Some(user),
            nice_ticks: Some(nice),
            system_ticks: Some(system),
            idle_ticks: Some(idle),
            io_wait_ticks: None,
            irq_ticks: None,
            soft_irq_ticks: None,
            steal_ticks: None,
        })
    }

    fn trim_native_terminator(mut raw: &[u8]) -> &[u8] {
        for suffix in [b"\0".as_slice(), b"\r".as_slice(), b"\n".as_slice()] {
            if let Some(rest) = raw.strip_suffix(suffix) {
                raw = rest;
            }
        }
        raw
    }

    pub(super) fn parse_boot_id(raw: &[u8]) -> Option<String> {
        let text = std::str::from_utf8(trim_native_terminator(raw)).ok()?;
        let lower = text.to_ascii_lowercase();
        let valid = lower.len() == 36
            && lower.bytes().enumerate().all(|(index, byte)| match index {
                8 | 13 | 18 | 23 => byte == b'-',
                _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
            });
        valid.then_some(lower)
    }

    pub(super) fn parse_hostname(raw: &[u8]) -> Option<String> {
        let text = std::str::from_utf8(trim_native_terminator(raw)).ok()?;
        HostSample::valid_hostname(text).then(|| text.to_owned())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn memory_page_conversion_uses_bytes_and_rejects_overflow_or_zero_pages() {
            assert_eq!(available_memory_bytes(10, 20, 30, 4096), Some(60 * 4096));
            assert_eq!(available_memory_bytes(0, 0, 0, 16_384), Some(0));
            assert_eq!(available_memory_bytes(u64::MAX, 1, 0, 4096), None);
            assert_eq!(available_memory_bytes(1, 0, 0, 0), None);
            assert_eq!(
                available_memory_bytes(4_000_000_000_000_000_000, 0, 0, 16),
                None
            );
        }

        #[test]
        fn cpu_counter_conversion_matches_darwin_states_and_rejects_overflow() {
            let cpu = aggregate_cpu([
                CpuCounters {
                    user: 1,
                    system: 2,
                    idle: 3,
                    nice: 4,
                },
                CpuCounters {
                    user: 10,
                    system: 20,
                    idle: 30,
                    nice: 40,
                },
            ])
            .unwrap();
            assert_eq!(
                cpu,
                HostCpu {
                    user_ticks: Some(11),
                    nice_ticks: Some(44),
                    system_ticks: Some(22),
                    idle_ticks: Some(33),
                    io_wait_ticks: None,
                    irq_ticks: None,
                    soft_irq_ticks: None,
                    steal_ticks: None,
                }
            );
            assert_eq!(aggregate_cpu(std::iter::empty()), None);
            assert_eq!(
                aggregate_cpu([
                    CpuCounters {
                        user: u64::MAX,
                        ..CpuCounters::default()
                    },
                    CpuCounters {
                        user: 1,
                        ..CpuCounters::default()
                    },
                ]),
                None
            );
        }

        #[test]
        fn load_milli_conversion_rounds_and_rejects_absent_or_overflowing_values() {
            assert_eq!(load_milli_from_f64(0.0), Some(0));
            assert_eq!(load_milli_from_f64(1.25), Some(1250));
            assert_eq!(load_milli_from_f64(1.0006), Some(1001));
            for invalid in [
                f64::NAN,
                f64::INFINITY,
                f64::NEG_INFINITY,
                -0.1,
                1e30,
                u64::MAX as f64,
            ] {
                assert_eq!(load_milli_from_f64(invalid), None, "{invalid}");
            }
        }

        #[test]
        fn boot_id_and_hostname_parsing_trim_terminators_and_validate_labels() {
            let boot = "abcdef12-3456-7890-abcd-ef1234567890";
            assert_eq!(parse_boot_id(boot.as_bytes()), Some(boot.into()));
            assert_eq!(
                parse_boot_id(format!("{}\0", boot.to_ascii_uppercase()).as_bytes()),
                Some(boot.into())
            );
            assert_eq!(
                parse_boot_id(format!("{boot}\n").as_bytes()),
                Some(boot.into())
            );
            for invalid in [
                "",
                "abcdef12-3456-7890-abcd-ef123456789",
                "abcdef12-3456-7890-abcd-ef1234567890\0\0",
                "gdef012-3456-7890-abcd-ef1234567890",
                "abcdef12_3456_7890_abcd_ef1234567890",
            ] {
                assert_eq!(parse_boot_id(invalid.as_bytes()), None, "{invalid:?}");
            }
            assert!(parse_boot_id(b"abcdef12-3456-7890-abcd-ef1234567890\n\xff").is_none());

            assert_eq!(
                parse_hostname(b"collector-1.example\0"),
                Some("collector-1.example".into())
            );
            assert_eq!(
                parse_hostname(b"collector-1.example\n"),
                Some("collector-1.example".into())
            );
            for invalid in ["", "host\n\n", "host\0\0", "path/host", "host\t"] {
                assert_eq!(parse_hostname(invalid.as_bytes()), None, "{invalid:?}");
            }
            assert_eq!(parse_hostname(&[b'n'; 65]), None);
            assert_eq!(parse_hostname(&[b'n'; 64]), Some("n".repeat(64)));
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    // Numeric Linux procfs sampling for explicit local and broker collectors.

    use crate::cockpit_host::process::{MAX_PROCESS_ENTRIES, PROCESS_SCAN_BUDGET};
    use crate::cockpit_host::{proc_field, read_kib, read_proc};
    use agenturm_kernel::{
        HostCpu, HostPlatform, HostProcess, HostProcessState, HostRuntime, HostSample,
        MAX_HOST_PROCESSES,
    };
    use std::fs::{File, OpenOptions};
    use std::io::{BufRead, BufReader, Read};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Path;
    use std::time::Instant;

    /// Free/total bytes on the sampled root filesystem. Returns None when the
    /// platform cannot read the filesystem statistics.
    #[allow(clippy::useless_conversion)] // statvfs field widths vary by libc/target.
    pub(crate) fn disk_usage() -> Option<(u64, u64)> {
        use std::ffi::CString;
        let path = CString::new("/").ok()?;
        let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: path is a valid NUL-terminated string and stats is a valid
        // out pointer for statvfs.
        let result = unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) };
        if result != 0 {
            return None;
        }
        // SAFETY: statvfs succeeded and initialized stats.
        let stats = unsafe { stats.assume_init() };
        let block = u64::try_from(stats.f_frsize)
            .ok()
            .filter(|size| *size > 0)?;
        let total = u64::try_from(stats.f_blocks).ok()?.checked_mul(block)?;
        let free = u64::try_from(stats.f_bavail).ok()?.checked_mul(block)?;
        (total > 0 && free <= total).then_some((free, total))
    }

    pub(crate) fn capture() -> Result<HostSample, String> {
        // SAFETY: these calls take no pointers and cannot mutate application state.
        let (uid, effective, hz) = unsafe {
            (
                libc::getuid(),
                libc::geteuid(),
                libc::sysconf(libc::_SC_CLK_TCK),
            )
        };
        if uid != effective {
            return Err("Host collection requires matching real and effective user IDs".into());
        }
        let root = Path::new("/proc");
        let boot_id = read_proc(root.join("sys/kernel/random/boot_id"))
            .ok_or("Cannot read the Linux boot identity")?;
        let load = read_proc(root.join("loadavg"));
        let mut load = load.as_deref().unwrap_or_default().split_whitespace();
        let memory = read_proc(root.join("meminfo"));
        let (processes, processes_partial) = processes(root, uid)?;
        let (disk_free_bytes, disk_total_bytes) = disk_usage()
            .map(|(free, total)| (Some(free), Some(total)))
            .unwrap_or((None, None));
        let sample = HostSample {
            boot_id: boot_id.trim().into(),
            hostname: hostname(),
            platform: Some(HostPlatform::Linux),
            clock_ticks_per_second: u64::try_from(hz).ok().filter(|hz| *hz > 0),
            cpu: host_cpu(&root.join("stat")),
            load_1m_milli: load.next().and_then(load_milli),
            load_5m_milli: load.next().and_then(load_milli),
            load_15m_milli: load.next().and_then(load_milli),
            memory_total_bytes: memory.as_deref().and_then(|text| bytes(text, "MemTotal")),
            memory_available_bytes: memory
                .as_deref()
                .and_then(|text| bytes(text, "MemAvailable")),
            disk_free_bytes,
            disk_total_bytes,
            processes,
            processes_partial,
        };
        if !sample.is_valid() {
            return Err("Invalid Linux boot identity or process sample".into());
        }
        Ok(sample)
    }

    pub(crate) fn hostname() -> Option<String> {
        read_hostname(File::open("/proc/sys/kernel/hostname").ok()?)
    }

    fn read_hostname(input: impl Read) -> Option<String> {
        let mut text = String::new();
        input
            .take((HostSample::MAX_HOSTNAME_BYTES + 2) as u64)
            .read_to_string(&mut text)
            .ok()?;
        if text.ends_with('\n') {
            text.pop();
        }
        HostSample::valid_hostname(&text).then_some(text)
    }

    fn bytes(text: &str, field: &str) -> Option<u64> {
        read_kib(text, field)?.checked_mul(1024)
    }

    fn host_cpu(path: &Path) -> Option<HostCpu> {
        let mut line = String::new();
        BufReader::new(File::open(path).ok()?.take(1024))
            .read_line(&mut line)
            .ok()?;
        if !line.ends_with('\n') {
            return None;
        }
        let mut fields = line.strip_prefix("cpu ")?.split_whitespace();
        let mut tick = || fields.next().and_then(|field| field.parse::<u64>().ok());
        Some(HostCpu {
            user_ticks: tick(),
            nice_ticks: tick(),
            system_ticks: tick(),
            idle_ticks: tick(),
            io_wait_ticks: tick(),
            irq_ticks: tick(),
            soft_irq_ticks: tick(),
            steal_ticks: tick(),
        })
    }

    fn load_milli(value: &str) -> Option<u64> {
        let (whole, fraction) = value.split_once('.')?;
        let scale = match fraction.len() {
            1 => 100,
            2 => 10,
            3 => 1,
            _ => return None,
        };
        whole
            .parse::<u64>()
            .ok()?
            .checked_mul(1000)?
            .checked_add(fraction.parse::<u64>().ok()? * scale)
    }

    fn processes(root: &Path, uid: u32) -> Result<(Vec<HostProcess>, bool), String> {
        let mut rows = Vec::new();
        let mut partial = false;
        let started = Instant::now();
        for (index, entry) in std::fs::read_dir(root)
            .map_err(|_| "Cannot scan Linux procfs")?
            .enumerate()
        {
            if index == MAX_PROCESS_ENTRIES || started.elapsed() >= PROCESS_SCAN_BUDGET {
                partial = true;
                break;
            }
            let Ok(entry) = entry else {
                partial = true;
                continue;
            };
            let name = entry.file_name();
            let Some(pid) = name
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
                .filter(|pid| *pid > 0)
            else {
                continue;
            };
            // The held procfs directory refers to this process instance, even if
            // the path at /proc/<pid> is reused after it exits.
            let Ok(directory) = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(entry.path())
            else {
                continue;
            };
            if !directory
                .metadata()
                .is_ok_and(|metadata| metadata.uid() == uid)
            {
                continue;
            }
            if let Some(row) = process(&directory, pid, uid) {
                if rows.len() == MAX_HOST_PROCESSES {
                    partial = true;
                    break;
                }
                rows.push(row);
            }
        }
        rows.sort_unstable_by_key(|row| row.pid);
        Ok((rows, partial))
    }

    fn process(directory: &File, pid: u32, uid: u32) -> Option<HostProcess> {
        let path = format!("/proc/self/fd/{}", directory.as_raw_fd());
        let process = Path::new(&path);
        let status = read_proc(process.join("status"))?;
        if !owns_status(&status, uid) {
            return None;
        }
        let name = proc_field(&status, "Name")?;
        let runtime = recognized_runtime(name).or_else(|| {
            let executable = name
                .starts_with("agenturm-")
                .then(|| std::fs::read_link(process.join("exe")).ok())
                .flatten()?;
            recognized_runtime(executable.file_name()?.to_str()?)
        })?;
        let first = read_proc(process.join("stat"))?;
        let start_ticks = parse_stat(&first, pid)?.start_ticks;
        let working_directory_name = match runtime {
            HostRuntime::Codex
            | HostRuntime::Pi
            | HostRuntime::Claude
            | HostRuntime::Kiro
            | HostRuntime::OpenCode => std::fs::read_link(process.join("cwd"))
                .ok()
                .and_then(|path| working_directory_name(&path)),
            _ => None,
        };
        let status = read_proc(process.join("status"))?;
        if !owns_status(&status, uid) || proc_field(&status, "Name") != Some(name) {
            return None;
        }
        let final_stat = read_proc(process.join("stat"))?;
        let stat = parse_stat(&final_stat, pid)?;
        if start_ticks != stat.start_ticks
            || !directory
                .metadata()
                .is_ok_and(|metadata| metadata.uid() == uid)
        {
            return None;
        }
        Some(HostProcess {
            pid,
            parent_pid: stat.parent_pid,
            start_ticks,
            runtime,
            state: stat.state,
            resident_bytes: bytes(&status, "VmRSS"),
            user_ticks: stat.user_ticks,
            system_ticks: stat.system_ticks,
            working_directory_name,
        })
    }

    fn working_directory_name(target: &Path) -> Option<String> {
        if !target.is_absolute() || target.as_os_str().as_bytes().ends_with(b" (deleted)") {
            return None;
        }
        let name = target.file_name()?.to_str()?;
        if !HostProcess::valid_working_directory_name(name) {
            return None;
        }
        agenturm_store::bounded_text_preview(
            name.to_owned(),
            HostProcess::MAX_WORKING_DIRECTORY_NAME_BYTES,
        )
        .ok()
    }

    fn owns_status(text: &str, uid: u32) -> bool {
        let mut ids = proc_field(text, "Uid")
            .unwrap_or_default()
            .split_whitespace();
        (0..4).all(|_| ids.next().and_then(|id| id.parse::<u32>().ok()) == Some(uid))
    }

    struct ProcessStat {
        start_ticks: u64,
        parent_pid: Option<u32>,
        state: Option<HostProcessState>,
        user_ticks: Option<u64>,
        system_ticks: Option<u64>,
    }

    fn parse_stat(stat: &str, expected_pid: u32) -> Option<ProcessStat> {
        let (identity, fields) = stat.rsplit_once(") ")?;
        let (pid, _) = identity.split_once(" (")?;
        let pid: u32 = pid.parse().ok()?;
        if pid != expected_pid {
            return None;
        }
        let mut fields = fields.split_whitespace();
        let state = match fields.next()? {
            "R" => Some(HostProcessState::Running),
            "S" => Some(HostProcessState::Sleeping),
            "D" => Some(HostProcessState::Uninterruptible),
            "T" => Some(HostProcessState::Stopped),
            "t" => Some(HostProcessState::Tracing),
            "I" => Some(HostProcessState::Idle),
            "P" => Some(HostProcessState::Parked),
            "Z" | "X" | "x" => return None,
            _ => None,
        };
        let parent_pid = match fields.next()?.parse::<u32>().ok()? {
            0 => None,
            parent if parent != pid => Some(parent),
            _ => return None,
        };
        let user_ticks = fields.nth(9)?.parse().ok();
        let system_ticks = fields.next()?.parse().ok();
        let start_ticks = fields.nth(6)?.parse().ok()?;
        Some(ProcessStat {
            start_ticks,
            parent_pid,
            state,
            user_ticks,
            system_ticks,
        })
    }

    pub(crate) fn recognized_runtime(name: &str) -> Option<HostRuntime> {
        crate::cockpit_host::process::recognized_runtime(name)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::ffi::OsStr;

        #[test]
        fn hostname_capture_reads_only_a_bounded_label_and_optional_final_newline() {
            assert_eq!(
                read_hostname(&b"collector-1.example\n"[..]),
                Some("collector-1.example".into())
            );
            assert_eq!(
                read_hostname("n".repeat(64).as_bytes()),
                Some("n".repeat(64))
            );
            for invalid in [
                "\n",
                "host\n\n",
                " host\n",
                "path/host\n",
                "host\t\n",
                &"n".repeat(65),
            ] {
                assert_eq!(read_hostname(invalid.as_bytes()), None);
            }
            assert_eq!(read_hostname(&b"abc\xff\n"[..]), None);
        }

        #[test]
        fn process_stat_parses_parent_after_a_name_containing_parentheses() {
            let stat_line = |parent: &str| {
                format!(
                    "145 (odd) process (name)) S {parent} 1 2 0 -1 0 3 0 1 0 17 19 0 0 20 0 1 0 12345"
                )
            };
            let stat = parse_stat(&stat_line("293"), 145).unwrap();
            assert_eq!(stat.parent_pid, Some(293));
            assert_eq!(stat.state, Some(HostProcessState::Sleeping));
            assert_eq!(stat.user_ticks, Some(17));
            assert_eq!(stat.system_ticks, Some(19));
            assert_eq!(stat.start_ticks, 12345);
            assert!(
                parse_stat(&stat_line("0"), 145)
                    .unwrap()
                    .parent_pid
                    .is_none()
            );
            assert!(parse_stat(&stat_line("293"), 146).is_none());
            assert!(parse_stat(&stat_line("145"), 145).is_none());
            assert!(parse_stat(&stat_line("-1"), 145).is_none());
        }

        #[test]
        fn process_label_keeps_only_a_safe_sampled_basename() {
            assert_eq!(
                working_directory_name(Path::new("/home/operator/作業 tree")),
                Some("作業 tree".into())
            );
            let nested =
                working_directory_name(Path::new("/home/operator/private-project/src")).unwrap();
            assert_eq!(nested, "src");
            assert!(!nested.contains('/'));
            assert!(!nested.contains("private-project"));
            for path in [
                "relative/project",
                "/",
                "/root/project (deleted)",
                "/root/a\nname",
                "/root/a\u{202e}name",
                "/root/ghp_private",
            ] {
                assert_eq!(working_directory_name(Path::new(path)), None);
            }
            let invalid_utf8 = Path::new(OsStr::from_bytes(b"/root/\xff"));
            assert_eq!(working_directory_name(invalid_utf8), None);
        }

        #[test]
        fn disk_usage_reports_consistent_free_and_total_for_root() {
            let (free, total) = disk_usage().expect("root filesystem statistics");
            assert!(total > 0);
            assert!(free <= total);
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) use linux::{capture, disk_usage, hostname};

#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "macos")]
pub(crate) use darwin::{capture, disk_usage};
