//! Current-user Darwin process sampling through the supported libproc API.
//!
//! Enumeration is bounded by entry and time budgets and records only exact
//! process identity, runtime classification, state, RSS and a validated
//! working-directory basename for same-user recognized processes. It never
//! reads environment, raw command arguments or unrelated users' process
//! contents, and no subprocess is started for a sample.

use super::{
    MAX_PROCESS_ENTRIES, PROCESS_SCAN_BUDGET, ProcessReadError, ProcessSnapshot, recognized_runtime,
};
use agenturm_kernel::{HostProcess, HostProcessState, MAX_HOST_PROCESSES};
use std::mem::{self, MaybeUninit};
use std::os::raw::c_void;
use std::path::Path;
use std::time::Instant;

const PROC_ALL_PIDS: u32 = 1;

struct EntryRead {
    process: Option<HostProcess>,
    partial: bool,
}

pub(super) fn read_snapshot() -> Result<ProcessSnapshot, ProcessReadError> {
    // SAFETY: getuid and geteuid take no arguments and only read process
    // credentials.
    let (real_uid, effective_uid) = unsafe { (libc::getuid(), libc::geteuid()) };
    if real_uid != effective_uid {
        return Err(ProcessReadError::Unavailable);
    }
    let started = Instant::now();
    let mut pids: [libc::pid_t; MAX_PROCESS_ENTRIES] = [0; MAX_PROCESS_ENTRIES];
    let capacity = pids
        .len()
        .checked_mul(mem::size_of::<libc::pid_t>())
        .ok_or(ProcessReadError::Unavailable)?;
    let capacity = libc::c_int::try_from(capacity).map_err(|_| ProcessReadError::Unavailable)?;
    // SAFETY: `pids` is valid writable storage for `capacity` bytes and
    // proc_listpids writes at most that many bytes into the buffer.
    let bytes = unsafe {
        libc::proc_listpids(
            PROC_ALL_PIDS,
            0,
            pids.as_mut_ptr().cast::<c_void>(),
            capacity,
        )
    };
    if bytes <= 0 {
        return Err(last_os_error());
    }
    let bytes = usize::try_from(bytes).map_err(|_| ProcessReadError::Unavailable)?;
    let capacity = usize::try_from(capacity).map_err(|_| ProcessReadError::Unavailable)?;
    let entry_size = mem::size_of::<libc::pid_t>();
    // A completely filled buffer may have omitted later entries; report that
    // honestly as a partial enumeration rather than expanding without bound.
    let mut partial = bytes >= capacity;
    let count = (bytes / entry_size).min(pids.len());
    let mut processes = Vec::new();
    for &pid in &pids[..count] {
        if started.elapsed() >= PROCESS_SCAN_BUDGET {
            partial = true;
            break;
        }
        let Ok(pid) = u32::try_from(pid) else {
            continue;
        };
        if pid == 0 {
            continue;
        }
        match read_process(pid, real_uid) {
            Ok(entry) => {
                partial |= entry.partial;
                if let Some(process) = entry.process {
                    if processes.len() == MAX_HOST_PROCESSES {
                        partial = true;
                        break;
                    }
                    processes.push(process);
                }
            }
            Err(_) => partial = true,
        }
    }
    processes.sort_unstable_by_key(|process| process.pid);
    Ok(ProcessSnapshot { processes, partial })
}

fn last_os_error() -> ProcessReadError {
    let code = std::io::Error::last_os_error().raw_os_error();
    if matches!(code, Some(libc::EPERM) | Some(libc::EACCES)) {
        ProcessReadError::Denied
    } else {
        ProcessReadError::Unavailable
    }
}

fn pid_arg(pid: u32) -> Result<libc::c_int, ProcessReadError> {
    libc::c_int::try_from(pid).map_err(|_| ProcessReadError::Unavailable)
}

fn bsd_info(pid: u32) -> Result<Option<libc::proc_bsdinfo>, ProcessReadError> {
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let expected = mem::size_of::<libc::proc_bsdinfo>();
    let expected_arg =
        libc::c_int::try_from(expected).map_err(|_| ProcessReadError::Unavailable)?;
    // SAFETY: `info` is valid writable storage of `expected` bytes and the
    // buffer size matches the proc_bsdinfo layout requested by the flavor.
    let written = unsafe {
        libc::proc_pidinfo(
            pid_arg(pid)?,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast::<c_void>(),
            expected_arg,
        )
    };
    if written < 0 {
        let code = std::io::Error::last_os_error().raw_os_error();
        return match code {
            Some(libc::EPERM) | Some(libc::EACCES) => Err(ProcessReadError::Denied),
            Some(libc::ESRCH) | Some(libc::ENOENT) => Ok(None),
            _ => Err(ProcessReadError::Unavailable),
        };
    }
    if written == 0 {
        return Ok(None);
    }
    if usize::try_from(written).ok() != Some(expected) {
        return Err(ProcessReadError::Unavailable);
    }
    // SAFETY: proc_pidinfo reported the full proc_bsdinfo size written.
    Ok(Some(unsafe { info.assume_init() }))
}

fn read_process(pid: u32, uid: u32) -> Result<EntryRead, ProcessReadError> {
    let Some(first) = bsd_info(pid)? else {
        return Ok(EntryRead {
            process: None,
            partial: false,
        });
    };
    if first.pbi_pid != pid || !same_user(&first, uid) {
        return Ok(EntryRead {
            process: None,
            partial: false,
        });
    }
    if matches!(first.pbi_status, libc::SZOMB | libc::SIDL) {
        // Zombie and fork-in-progress processes are not active rows.
        return Ok(EntryRead {
            process: None,
            partial: false,
        });
    }
    let Some(name) = process_name(&first) else {
        return Ok(EntryRead {
            process: None,
            partial: false,
        });
    };
    let Some(runtime) = recognized_runtime(&name) else {
        return Ok(EntryRead {
            process: None,
            partial: false,
        });
    };
    let Some(start_ticks) = start_identity(&first) else {
        return Ok(EntryRead {
            process: None,
            partial: false,
        });
    };

    let (resident_bytes, task_partial) = match task_resident_bytes(pid) {
        Ok(Some(bytes)) => (Some(bytes), false),
        Ok(None) => (None, true),
        Err(ProcessReadError::Denied) | Err(ProcessReadError::Unavailable) => (None, true),
    };
    let working_directory_name = working_directory_name(pid);

    // Re-read identity after collecting resource evidence. A reused PID or a
    // changed executable/uid is rejected instead of inheriting the first row.
    let Some(final_info) = bsd_info(pid)? else {
        return Ok(EntryRead {
            process: None,
            partial: true,
        });
    };
    if final_info.pbi_pid != pid
        || !same_user(&final_info, uid)
        || start_identity(&final_info) != Some(start_ticks)
        || process_name(&final_info) != Some(name)
    {
        return Ok(EntryRead {
            process: None,
            partial: true,
        });
    }
    let state = match state_from_status(final_info.pbi_status) {
        Some(Some(state)) => Some(state),
        Some(None) => None,
        None => {
            return Ok(EntryRead {
                process: None,
                partial: false,
            });
        }
    };
    let parent_pid =
        (final_info.pbi_ppid != 0 && final_info.pbi_ppid != pid).then_some(final_info.pbi_ppid);
    Ok(EntryRead {
        process: Some(HostProcess {
            pid,
            parent_pid,
            start_ticks,
            runtime,
            state,
            resident_bytes,
            // Darwin libproc reports task times in a different clock contract;
            // leave the Linux tick fields absent instead of inventing a unit.
            user_ticks: None,
            system_ticks: None,
            working_directory_name,
        }),
        partial: task_partial,
    })
}

fn same_user(info: &libc::proc_bsdinfo, uid: u32) -> bool {
    info.pbi_uid == uid && info.pbi_ruid == uid && info.pbi_svuid == uid
}

fn state_from_status(status: u32) -> Option<Option<HostProcessState>> {
    if status == libc::SIDL || status == libc::SZOMB {
        return None;
    }
    let state = if status == libc::SRUN {
        Some(HostProcessState::Running)
    } else if status == libc::SSLEEP {
        Some(HostProcessState::Sleeping)
    } else if status == libc::SSTOP {
        Some(HostProcessState::Stopped)
    } else {
        None
    };
    Some(state)
}

fn process_name(info: &libc::proc_bsdinfo) -> Option<String> {
    c_buffer_text(&info.pbi_name)
        .filter(|text| !text.is_empty())
        .or_else(|| c_buffer_text(&info.pbi_comm).filter(|text| !text.is_empty()))
}

fn c_buffer_text(buffer: &[libc::c_char]) -> Option<String> {
    let bytes: Vec<u8> = buffer
        .iter()
        .take_while(|character| **character != 0)
        .map(|character| *character as u8)
        .collect();
    std::str::from_utf8(&bytes).ok().map(str::to_owned)
}

fn start_identity(info: &libc::proc_bsdinfo) -> Option<u64> {
    if info.pbi_start_tvusec >= 1_000_000 {
        return None;
    }
    let micros = info
        .pbi_start_tvsec
        .checked_mul(1_000_000)?
        .checked_add(info.pbi_start_tvusec)?;
    (micros != 0).then_some(micros)
}

fn task_resident_bytes(pid: u32) -> Result<Option<u64>, ProcessReadError> {
    let mut info = MaybeUninit::<libc::proc_taskinfo>::zeroed();
    let expected = mem::size_of::<libc::proc_taskinfo>();
    let expected_arg =
        libc::c_int::try_from(expected).map_err(|_| ProcessReadError::Unavailable)?;
    // SAFETY: `info` is valid writable storage of `expected` bytes and the
    // buffer size matches the proc_taskinfo layout requested by the flavor.
    let written = unsafe {
        libc::proc_pidinfo(
            pid_arg(pid)?,
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast::<c_void>(),
            expected_arg,
        )
    };
    if written <= 0 {
        if written < 0 {
            return Err(last_os_error());
        }
        return Ok(None);
    }
    if usize::try_from(written).ok() != Some(expected) {
        return Err(ProcessReadError::Unavailable);
    }
    // SAFETY: proc_pidinfo reported the full proc_taskinfo size written.
    let info = unsafe { info.assume_init() };
    Ok(Some(info.pti_resident_size))
}

fn working_directory_name(pid: u32) -> Option<String> {
    let mut info = MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
    let expected = mem::size_of::<libc::proc_vnodepathinfo>();
    let expected_arg = libc::c_int::try_from(expected).ok()?;
    // SAFETY: `info` is valid writable storage of `expected` bytes and the
    // buffer size matches the proc_vnodepathinfo layout requested.
    let written = unsafe {
        libc::proc_pidinfo(
            pid_arg(pid).ok()?,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr().cast::<c_void>(),
            expected_arg,
        )
    };
    if written <= 0 || usize::try_from(written).ok() != Some(expected) {
        return None;
    }
    // SAFETY: proc_pidinfo reported the full proc_vnodepathinfo size written.
    let info = unsafe { info.assume_init() };
    let mut bytes = Vec::new();
    'outer: for chunk in &info.pvi_cdir.vip_path {
        for &character in chunk {
            if character == 0 {
                break 'outer;
            }
            bytes.push(character as u8);
        }
    }
    let text = std::str::from_utf8(&bytes).ok()?;
    let path = Path::new(text);
    if !path.is_absolute() {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    if !HostProcess::valid_working_directory_name(name) {
        return None;
    }
    agenturm_store::bounded_text_preview(
        name.to_owned(),
        HostProcess::MAX_WORKING_DIRECTORY_NAME_BYTES,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cockpit_host::process::{
        ProcessEvidence, ProcessIdentity, ProcessPresence, ProcessSampler, SystemProcessClock,
    };
    use agenturm_kernel::HostRuntime;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    struct OwnedChild {
        child: Child,
        root: std::path::PathBuf,
    }

    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    // Native macOS qualification test. It copies /bin/sleep to a disposable
    // executable named `codex`, spawns only that owned child, samples it,
    // reaps it, and checks its exact identity disappears. No shared machine
    // process is inspected or modified.
    #[test]
    fn native_owned_child_is_sampled_and_disappears_after_exit() {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "agenturm-darwin-process-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir(&root).expect("create disposable test directory");
        let executable = root.join("codex");
        fs::copy("/bin/sleep", &executable).expect("copy benign sleep executable");
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))
            .expect("make disposable child executable");
        let child = Command::new(&executable)
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn owned benign child");
        let mut owned = OwnedChild { child, root };
        let pid = owned.child.id();

        let deadline = Instant::now() + Duration::from_secs(3);
        let (appeared, initial_snapshot) = loop {
            let sample_started = Instant::now();
            let snapshot = read_snapshot().expect("native Darwin process sample");
            if let Some(process) = snapshot.processes.iter().find(|process| process.pid == pid) {
                eprintln!(
                    "native Darwin process sample: {} rows, partial={}, elapsed={:?}",
                    snapshot.processes.len(),
                    snapshot.partial,
                    sample_started.elapsed()
                );
                break (process.clone(), snapshot);
            }
            assert!(
                Instant::now() < deadline,
                "owned child {pid} was not sampled before deadline"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(appeared.runtime, HostRuntime::Codex);
        assert!(appeared.start_ticks > 0);
        assert!(matches!(
            appeared.state,
            Some(HostProcessState::Running | HostProcessState::Sleeping)
        ));
        assert!(appeared.resident_bytes.is_some());
        let identity = ProcessIdentity::from_process(&appeared);
        let mut sampler = ProcessSampler::new();
        let _ = sampler.sample(&SystemProcessClock, || Ok(initial_snapshot));
        assert!(matches!(
            sampler.presence(identity),
            ProcessPresence::Present(_)
        ));

        owned.child.kill().expect("stop owned child");
        owned.child.wait().expect("reap owned child");
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let snapshot = read_snapshot().expect("native Darwin process sample after exit");
            let present = snapshot
                .processes
                .iter()
                .any(|process| identity.matches(process));
            if !present {
                sampler.invalidate();
                match sampler.sample(&SystemProcessClock, || Ok(snapshot)) {
                    ProcessEvidence::Complete(_) => {
                        assert_eq!(sampler.presence(identity), ProcessPresence::Exited);
                    }
                    ProcessEvidence::Partial(_) => {
                        assert_eq!(sampler.presence(identity), ProcessPresence::Unknown);
                    }
                    ProcessEvidence::Inaccessible(_) => panic!("native sample became inaccessible"),
                }
                break;
            }
            assert!(
                Instant::now() < deadline,
                "owned child identity still present after exit"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
