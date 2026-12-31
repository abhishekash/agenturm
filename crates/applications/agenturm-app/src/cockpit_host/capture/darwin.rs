//! Native Darwin host-level sampling through sysctl, getloadavg and Mach host APIs.
//!
//! Host-level readings are captured here; bounded same-user process identity
//! comes from the dedicated process sampler. An inaccessible process sample
//! remains explicitly partial rather than being reported as an empty complete
//! list. No subprocess is started for a sample.

use super::conversions::{
    CpuCounters, aggregate_cpu, available_memory_bytes, load_milli_from_f64, parse_boot_id,
    parse_hostname,
};
use agenturm_kernel::{HostCpu, HostPlatform, HostSample};
use std::ffi::CStr;
use std::mem::{self, MaybeUninit};
use std::os::raw::{c_char, c_void};
use std::ptr;

const CPU_STATES: usize = libc::CPU_STATE_MAX as usize;
const BOOT_ID_BUFFER: usize = 64;

unsafe extern "C" {
    fn mach_port_deallocate(
        task: libc::mach_port_t,
        name: libc::mach_port_t,
    ) -> libc::kern_return_t;
}

struct HostPort(libc::mach_port_t);

impl HostPort {
    #[allow(deprecated)]
    fn new() -> Option<Self> {
        // SAFETY: mach_host_self takes no arguments and returns a send right.
        let port = unsafe { libc::mach_host_self() };
        (port != 0).then_some(Self(port))
    }
}

impl Drop for HostPort {
    fn drop(&mut self) {
        let task = task_self();
        if task != 0 {
            // SAFETY: both ports are valid task/host port names owned by this
            // process; deallocating releases the reference returned above.
            let _ = unsafe { mach_port_deallocate(task, self.0) };
        }
    }
}

#[allow(deprecated)]
fn task_self() -> libc::mach_port_t {
    // SAFETY: mach_task_self has no arguments and returns a valid task port.
    unsafe { libc::mach_task_self() }
}

pub(crate) fn capture() -> Result<HostSample, String> {
    // SAFETY: getuid and geteuid have no arguments or preconditions.
    let (real_uid, effective_uid) = unsafe { (libc::getuid(), libc::geteuid()) };
    if real_uid != effective_uid {
        return Err("Host collection requires matching real and effective user IDs".into());
    }
    let boot_id = boot_id().ok_or("Cannot read the macOS boot identity")?;
    let host_port = HostPort::new();
    let total_memory = sysctl_u64(c"hw.memsize");
    let page_size = page_size();
    let available_memory = host_port
        .as_ref()
        .zip(page_size)
        .and_then(|(port, page_size)| read_available_memory(port.0, page_size))
        .map(|available| total_memory.map_or(available, |total| available.min(total)));
    let load = load_average();
    let load_milli = |index: usize| {
        load.and_then(|values| values.get(index).copied())
            .and_then(load_milli_from_f64)
    };
    let clock_ticks_per_second = clock_ticks_per_second();
    let cpu = clock_ticks_per_second
        .and(host_port.as_ref())
        .and_then(|port| cpu_ticks(port.0));
    let (processes, processes_partial) =
        crate::cockpit_host::process::darwin_host_sample().host_sample_fields();
    let (disk_free_bytes, disk_total_bytes) = disk_usage()
        .map(|(free, total)| (Some(free), Some(total)))
        .unwrap_or((None, None));
    let sample = HostSample {
        boot_id,
        hostname: hostname(),
        platform: Some(HostPlatform::MacOs),
        clock_ticks_per_second,
        cpu,
        load_1m_milli: load_milli(0),
        load_5m_milli: load_milli(1),
        load_15m_milli: load_milli(2),
        memory_total_bytes: total_memory,
        memory_available_bytes: available_memory,
        disk_free_bytes,
        disk_total_bytes,
        processes,
        processes_partial,
    };
    if !sample.is_valid() {
        return Err("Invalid macOS boot identity or host sample".into());
    }
    Ok(sample)
}

/// Free/total bytes on the sampled root filesystem. Returns None when statfs
/// cannot report usable values.
#[allow(clippy::useless_conversion)] // statfs field widths vary by libc/target.
pub(crate) fn disk_usage() -> Option<(u64, u64)> {
    use std::ffi::CString;
    let path = CString::new("/").ok()?;
    let mut stats = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: path is a valid NUL-terminated string and stats is a valid out
    // pointer for statfs.
    let result = unsafe { libc::statfs(path.as_ptr(), stats.as_mut_ptr()) };
    if result != 0 {
        return None;
    }
    // SAFETY: statfs succeeded and initialized stats.
    let stats = unsafe { stats.assume_init() };
    let block = u64::try_from(stats.f_bsize).ok().filter(|size| *size > 0)?;
    let total = u64::try_from(stats.f_blocks).ok()?.checked_mul(block)?;
    let free = u64::try_from(stats.f_bavail).ok()?.checked_mul(block)?;
    (total > 0 && free <= total).then_some((free, total))
}

fn sysctl_u64(name: &CStr) -> Option<u64> {
    let mut value = 0_u64;
    let mut size = mem::size_of::<u64>();
    // SAFETY: `value` and `size` are valid out parameters for the requested
    // 64-bit scalar, and no new value is written.
    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut value as *mut u64).cast::<c_void>(),
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    (result == 0 && size == mem::size_of::<u64>()).then_some(value)
}

fn boot_id() -> Option<String> {
    let mut buffer = [0_u8; BOOT_ID_BUFFER];
    let mut size = buffer.len();
    // SAFETY: `buffer` and `size` are valid writable storage bounded by the
    // slice length; no value is written.
    let result = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            buffer.as_mut_ptr().cast::<c_void>(),
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    if result != 0 || size == 0 || size > buffer.len() {
        return None;
    }
    parse_boot_id(&buffer[..size])
}

fn hostname() -> Option<String> {
    let mut buffer = [0_u8; HostSample::MAX_HOSTNAME_BYTES + 2];
    // SAFETY: `buffer` is valid writable storage of the length passed.
    let result = unsafe { libc::gethostname(buffer.as_mut_ptr().cast::<c_char>(), buffer.len()) };
    if result != 0 {
        return None;
    }
    let length = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    parse_hostname(&buffer[..length])
}

fn page_size() -> Option<u64> {
    // SAFETY: sysconf takes no pointers and only reads system configuration.
    let value = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    u64::try_from(value).ok().filter(|value| *value > 0)
}

fn clock_ticks_per_second() -> Option<u64> {
    // SAFETY: sysconf takes no pointers and only reads system configuration.
    let value = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    u64::try_from(value).ok().filter(|value| *value > 0)
}

fn load_average() -> Option<[f64; 3]> {
    let mut values = [0.0_f64; 3];
    // SAFETY: getloadavg writes at most the requested three doubles into the
    // valid array pointer.
    let count = unsafe { libc::getloadavg(values.as_mut_ptr(), 3) };
    (count == 3).then_some(values)
}

fn read_available_memory(host: libc::host_t, page_size: u64) -> Option<u64> {
    let mut info = MaybeUninit::<libc::vm_statistics64>::zeroed();
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: the output pointer targets a writable vm_statistics64 and the
    // count matches the structure's declared Mach message count.
    let result = unsafe {
        libc::host_statistics64(
            host,
            libc::HOST_VM_INFO64,
            info.as_mut_ptr().cast::<libc::integer_t>(),
            &mut count,
        )
    };
    if result != libc::KERN_SUCCESS {
        return None;
    }
    // SAFETY: host_statistics64 succeeded and initialized the structure.
    let info = unsafe { info.assume_init() };
    available_memory_bytes(
        u64::from(info.free_count),
        u64::from(info.inactive_count),
        u64::from(info.speculative_count),
        page_size,
    )
}

// Darwin exposes cumulative 32-bit CPU ticks since boot. Each sample records
// the counters as observed without a cross-sample delta, so a first sample or
// a reset across boots (distinct boot_id) never subtracts an earlier value;
// checked aggregation rejects overflow instead of wrapping.
fn cpu_ticks(host: libc::host_t) -> Option<HostCpu> {
    let mut cpu_count: libc::natural_t = 0;
    let mut info: libc::processor_info_array_t = ptr::null_mut();
    let mut info_count: libc::mach_msg_type_number_t = 0;
    // SAFETY: all out pointers are valid; `host` is a live host port. On
    // success the kernel returns a vm_allocate'd integer array below.
    let result = unsafe {
        libc::host_processor_info(
            host,
            libc::PROCESSOR_CPU_LOAD_INFO,
            &mut cpu_count,
            &mut info,
            &mut info_count,
        )
    };
    if result != libc::KERN_SUCCESS || info.is_null() {
        return None;
    }
    let bytes = (info_count as usize).saturating_mul(mem::size_of::<libc::integer_t>());
    let cpu = (|| {
        let cpus = usize::try_from(cpu_count).ok()?;
        let values = usize::try_from(info_count).ok()?;
        let expected = cpus.checked_mul(CPU_STATES)?;
        if cpus == 0 || values != expected {
            return None;
        }
        // SAFETY: host_processor_info initialized `expected` integer entries at
        // `info`; the slice borrows them only until vm_deallocate below.
        let values = unsafe { std::slice::from_raw_parts(info, expected) };
        let counters = values
            .as_chunks::<CPU_STATES>()
            .0
            .iter()
            .map(|chunk| CpuCounters {
                user: u64::from(chunk[libc::CPU_STATE_USER as usize] as u32),
                system: u64::from(chunk[libc::CPU_STATE_SYSTEM as usize] as u32),
                idle: u64::from(chunk[libc::CPU_STATE_IDLE as usize] as u32),
                nice: u64::from(chunk[libc::CPU_STATE_NICE as usize] as u32),
            });
        aggregate_cpu(counters)
    })();
    let task = task_self();
    if task != 0 && bytes != 0 {
        // SAFETY: the array was allocated by host_processor_info for this task
        // and must be released with its byte length exactly once.
        let _ = unsafe { libc::vm_deallocate(task, info as libc::vm_address_t, bytes) };
    }
    cpu
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn sysctl_tool(name: &str) -> String {
        let output = Command::new("/usr/sbin/sysctl")
            .args(["-n", name])
            .output()
            .expect("run /usr/sbin/sysctl");
        assert!(
            output.status.success(),
            "sysctl -n {name} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("sysctl output is UTF-8")
    }

    fn parse_loadavg_tool(text: &str) -> [f64; 3] {
        let values = text
            .trim()
            .trim_start_matches('{')
            .trim_end_matches('}')
            .split_whitespace()
            .map(|value| value.parse::<f64>().expect("load average value"))
            .collect::<Vec<_>>();
        assert_eq!(values.len(), 3, "load average shape: {text:?}");
        [values[0], values[1], values[2]]
    }

    fn parse_vm_stat_tool(text: &str) -> (u64, u64, u64, u64) {
        let page_size = text
            .lines()
            .next()
            .and_then(|line| line.split("page size of ").nth(1))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok())
            .expect("vm_stat page size");
        let field = |prefix: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(prefix))
                .and_then(|rest| rest.trim().trim_end_matches('.').parse::<u64>().ok())
                .unwrap_or_else(|| panic!("vm_stat field {prefix:?}"))
        };
        (
            page_size,
            field("Pages free:"),
            field("Pages inactive:"),
            field("Pages speculative:"),
        )
    }

    // Native macOS qualification test. The runtime SDK gates `capture` to
    // Darwin, so run this on a Mac: `cargo test --locked -p agenturm-app --lib
    // cockpit_host::capture::darwin`.
    //
    // Tolerances vs system tools:
    // - boot ID, hostname and total memory are stable and must match exactly;
    // - load averages are allowed to differ by up to 0.05 absolute because the
    //   sample and `sysctl vm.loadavg` are separate reads;
    // - available memory (`free + inactive + speculative` pages, the same
    //   `vm_stat` definition) is allowed to differ by 10% or 64 MiB, whichever
    //   is larger, because other processes can change it between reads.
    #[test]
    fn native_sample_matches_system_tools_within_documented_tolerances() {
        let sample = capture().expect("native macOS host sample");
        assert_eq!(sample.platform, Some(HostPlatform::MacOs));
        assert!(sample.is_valid());

        assert_eq!(
            parse_boot_id(sysctl_tool("kern.bootsessionuuid").as_bytes()),
            Some(sample.boot_id.clone())
        );
        let total = sysctl_tool("hw.memsize")
            .trim()
            .parse::<u64>()
            .expect("hw.memsize");
        assert_eq!(sample.memory_total_bytes, Some(total));
        assert_eq!(
            parse_hostname(sysctl_tool("kern.hostname").as_bytes()),
            sample.hostname
        );

        let expected_load = parse_loadavg_tool(&sysctl_tool("vm.loadavg"));
        let recorded_load = [
            sample.load_1m_milli,
            sample.load_5m_milli,
            sample.load_15m_milli,
        ];
        for (recorded, expected) in recorded_load.into_iter().zip(expected_load) {
            let recorded = recorded.expect("recorded load average") as f64 / 1000.0;
            assert!(
                (recorded - expected).abs() <= 0.05,
                "load average {recorded} vs system tool {expected}"
            );
        }

        let vm_stat = Command::new("/usr/bin/vm_stat")
            .output()
            .expect("run /usr/bin/vm_stat");
        assert!(vm_stat.status.success());
        let vm_stat = String::from_utf8(vm_stat.stdout).expect("vm_stat output is UTF-8");
        let (page_size, free, inactive, speculative) = parse_vm_stat_tool(&vm_stat);
        let expected_available = (free + inactive + speculative) * page_size;
        let recorded_available = sample
            .memory_available_bytes
            .expect("recorded available memory");
        let tolerance = (expected_available / 10).max(64 * 1024 * 1024);
        assert!(
            recorded_available.abs_diff(expected_available) <= tolerance,
            "available memory {recorded_available} vs vm_stat {expected_available}"
        );
        assert!(recorded_available <= total);

        let cpu = sample.cpu.expect("recorded host CPU");
        assert!(sample.clock_ticks_per_second.is_some_and(|value| value > 0));
        assert!(cpu.user_ticks.is_some());
        assert!(cpu.nice_ticks.is_some());
        assert!(cpu.system_ticks.is_some());
        assert!(cpu.idle_ticks.is_some());
        assert!(cpu.idle_ticks.is_some_and(|value| value > 0));
        assert_eq!(cpu.io_wait_ticks, None);
        assert_eq!(cpu.irq_ticks, None);
        assert_eq!(cpu.soft_irq_ticks, None);
        assert_eq!(cpu.steal_ticks, None);
    }
}
