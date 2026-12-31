//! Trusted registration and filesystem boundary for local trace setup.
use agenturm_protocol::tracing_setup::Harness;
use agenturm_ui::tracing_setup::{HarnessRow, Setup, classify_issue};
use std::{
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

static HARNESSES: &[&Harness] = &[
    &agenturm_claude_harness::tracing_setup::HARNESS,
    &agenturm_codex_harness::tracing_setup::HARNESS,
    &agenturm_opencode_harness::tracing_setup::HARNESS,
    &agenturm_pi_harness::tracing_setup::HARNESS,
    &agenturm_kiro_harness::tracing_setup::HARNESS,
];

pub(super) fn session_alias(service: &str) -> Option<&'static str> {
    HARNESSES
        .iter()
        .flat_map(|h| h.session_aliases)
        .find_map(|(name, key)| (*name == service).then_some(*key))
}

pub(super) struct LocalSetup {
    state: Result<PathBuf, String>,
    port: Result<u16, String>,
    check_receiver: fn(u16) -> Result<(), String>,
    providers: &'static [&'static Harness],
}
impl Default for LocalSetup {
    fn default() -> Self {
        Self {
            state: crate::cockpit_startup::state_directory(
                env::var_os("XDG_STATE_HOME").as_deref(),
                env::var_os("HOME").as_deref(),
            ),
            port: crate::trace_receiver::collector_port(),
            check_receiver: crate::trace_receiver::check_setup_receiver,
            providers: HARNESSES,
        }
    }
}

fn root(h: &Harness) -> Option<PathBuf> {
    let dir = env::var_os(h.root_env).map(PathBuf::from).or_else(|| {
        if let Some(rel) = h.default_root.strip_prefix(".config/")
            && let Some(xdg) = env::var_os("XDG_CONFIG_HOME")
        {
            return Some(PathBuf::from(xdg).join(rel));
        }
        Some(PathBuf::from(env::var_os("HOME")?).join(h.default_root))
    })?;
    dir.is_absolute().then_some(dir)
}

fn executable(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    env::split_paths(&env::var_os("PATH")?)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(name))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

fn qualified(exe: &Path, version: &str) -> bool {
    use std::os::unix::fs::DirBuilderExt;
    // Some CLIs initialize state even for --version. Probe outside the real
    // harness home and outside the current project's configuration.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let probe_dir = env::temp_dir().join(format!(
        "agenturm-version-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    if fs::DirBuilder::new()
        .mode(0o700)
        .create(&probe_dir)
        .is_err()
    {
        return false;
    }
    let mut probe = Command::new(exe);
    probe
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .env("HOME", &probe_dir)
        .current_dir(&probe_dir);
    let matches = version_matches(probe, version);
    let _ = fs::remove_dir_all(probe_dir);
    matches
}

fn version_matches(mut probe: Command, version: &str) -> bool {
    let Ok(mut child) = probe
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let mut out = String::new();
                return child
                    .stdout
                    .take()
                    .is_some_and(|s| s.take(256).read_to_string(&mut out).is_ok())
                    && out
                        .split_whitespace()
                        .any(|s| s.trim_start_matches('v') == version);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            _ => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

fn read(path: &Path) -> Result<Option<String>, String> {
    let meta = match path.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Cannot read settings".into()),
    };
    if !meta.is_file() || meta.len() > 4 * 1024 * 1024 {
        return Err("Requires a regular settings file under 4 MiB".into());
    }
    fs::read_to_string(path)
        .map(Some)
        .map_err(|error| match error.kind() {
            io::ErrorKind::PermissionDenied => "Cannot read settings · permission denied".into(),
            _ => "Cannot read settings".into(),
        })
}

fn write(path: &Path, before: Option<&str>, after: Option<&str>) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    let parent = path.parent().ok_or("Missing settings directory")?;
    fs::create_dir_all(parent).map_err(|error| match error.kind() {
        io::ErrorKind::PermissionDenied => "Cannot create settings directory · permission denied",
        _ => "Cannot create settings directory",
    })?;
    if before == after {
        return Ok(());
    }
    // Stage in the same directory for atomic publication. Only this invocation
    // can own a freshly created staging file.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = parent.join(format!(
        ".agenturm-trace-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(|error| match error.kind() {
            io::ErrorKind::PermissionDenied => "Cannot stage settings · permission denied",
            _ => "Cannot stage settings",
        })?;
    let result = (|| {
        if let Some(after) = after {
            file.write_all(after.as_bytes())
                .and_then(|_| file.sync_all())
                .map_err(|error| match error.kind() {
                    io::ErrorKind::PermissionDenied => "Cannot save settings · permission denied",
                    _ => "Cannot save settings",
                })?;
            if before.is_some() {
                file.set_permissions(
                    path.metadata()
                        .map_err(|_| "Settings changed")?
                        .permissions(),
                )
                .map_err(|_| "Cannot preserve permissions")?;
            }
        }
        if read(path)?.as_deref() != before {
            return Err("Settings changed · reopen to retry".into());
        }
        match (before, after) {
            (_, None) => fs::remove_file(path),
            (None, Some(_)) => fs::hard_link(&temp, path),
            (Some(_), Some(_)) => fs::rename(&temp, path),
        }
        .map_err(|error| match error.kind() {
            io::ErrorKind::PermissionDenied => "Cannot publish settings · permission denied".into(),
            _ => "Cannot publish settings".into(),
        })
    })();
    let _ = fs::remove_file(temp);
    result
}

impl LocalSetup {
    fn inspect(&self, h: &Harness, change: Option<bool>) -> Option<HarnessRow> {
        let root = root(h);
        let exe = executable(h.executable);
        if exe.is_none()
            && !root.as_ref().is_some_and(|r| {
                h.detection_files.iter().any(|f| r.join(f).is_file())
                    || (h.edit.is_some() && r.join(h.setting).is_file())
            })
        {
            return None;
        }
        let endpoint = self
            .port
            .as_ref()
            .ok()
            .map(|port| format!("127.0.0.1:{port}"));
        let mut row = HarnessRow {
            id: h.executable.into(),
            name: h.name.into(),
            enabled: false,
            upgrade: false,
            available: false,
            status: String::new(),
            endpoint,
            issue: None,
        };
        let result = (|| -> Result<(), String> {
            let edit = h.edit.ok_or(h.unavailable)?;
            let path = root
                .ok_or("Missing harness configuration directory")?
                .join(h.setting);
            let port = *self.port.as_ref().map_err(Clone::clone)?;
            let before = read(&path)?;
            let mut owned_port = port;
            let off = match edit(before.as_deref(), port, false) {
                Ok(off) => off,
                Err(reason) => {
                    // A collector port change must not strand managed settings.
                    // Only an exact provider-verified inverse proves ownership.
                    let old = before
                        .as_deref()
                        .into_iter()
                        .flat_map(|s| s.split("http://127.0.0.1:").skip(1))
                        .filter_map(|s| s.split_once("/v1/traces")?.0.parse::<u16>().ok())
                        .take(8)
                        .find_map(|p| {
                            edit(before.as_deref(), p, false)
                                .ok()
                                .filter(|off| off != &before)
                                .map(|off| (p, off))
                        });
                    let (previous, off) = old.ok_or(reason)?;
                    owned_port = previous;
                    off
                }
            };
            row.enabled = off != before;
            // The provider proves ownership with its inverse. A different forward plan
            // identifies an older, trace-only setup, which still permits removal.
            let forward = if owned_port != port {
                edit(off.as_deref(), port, true)
            } else {
                edit(before.as_deref(), port, true)
            };
            row.upgrade = row.enabled && forward.as_ref().is_ok_and(|plan| plan != &before);
            if change != Some(false) && (!row.enabled || row.upgrade) {
                let ready = || {
                    let exe = exe.as_ref().ok_or("Executable unavailable")?;
                    if !qualified(exe, h.qualified_version) {
                        return Err(format!("Verified with {}", h.qualified_version));
                    }
                    if h.conflicting_env
                        .iter()
                        .any(|key| env::var_os(key).is_some())
                    {
                        return Err("Existing telemetry environment".into());
                    }
                    Ok(())
                };
                if let Err(reason) = ready() {
                    if row.enabled && change.is_none() {
                        row.available = true;
                        row.upgrade = false;
                    }
                    return Err(reason);
                }
            }
            if change == Some(false) {
                write(&path, before.as_deref(), off.as_deref())?;
                row.enabled = false;
                row.upgrade = false;
            } else if change == Some(true) {
                let updated = forward?;
                write(&path, before.as_deref(), updated.as_deref())?;
                owned_port = port;
                row.enabled = true;
                row.upgrade = false;
            } else if let Err(reason) = forward {
                row.available = row.enabled; // allow removal of owned settings
                return Err(reason.into());
            }
            row.available = true;
            if row.enabled && owned_port != port {
                row.status = if row.upgrade {
                    format!("Move to port {port} on apply")
                } else {
                    format!("Configured on port {owned_port}")
                };
                return Ok(());
            }
            row.status = if row.upgrade {
                "Add metrics on apply"
            } else if row.enabled {
                "Configured · next session"
            } else {
                "Off"
            }
            .into();
            Ok(())
        })();
        if let Err(error) = result {
            row.issue = classify_issue(&error);
            row.status = error;
        } else {
            row.issue = None;
        }
        Some(row)
    }
}

impl Setup for LocalSetup {
    fn first_launch(&self) -> bool {
        self.state
            .as_ref()
            .is_ok_and(|s| !s.join("tracing-onboarding-v1").exists())
    }
    fn remember(&self) -> Result<(), String> {
        let dir = self.state.as_ref().map_err(Clone::clone)?;
        fs::create_dir_all(dir)
            .and_then(|_| {
                fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(dir.join("tracing-onboarding-v1"))
            })
            .map(|_| ())
            .map_err(|_| "Could not remember tracing preference".into())
    }
    fn list(&self) -> Vec<HarnessRow> {
        self.providers
            .iter()
            .filter_map(|h| self.inspect(h, None))
            .collect()
    }
    fn apply(&self, id: &str, enabled: bool) -> Result<HarnessRow, String> {
        let h = self
            .providers
            .iter()
            .find(|h| h.executable == id)
            .ok_or("Unknown harness")?;
        if enabled {
            (self.check_receiver)(*self.port.as_ref().map_err(Clone::clone)?)?;
        }
        let dir = self.state.as_ref().map_err(Clone::clone)?;
        fs::create_dir_all(dir).map_err(|_| "Cannot create preference directory")?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("tracing-setup.lock"))
            .map_err(|_| "Cannot lock tracing settings")?;
        lock.try_lock()
            .map_err(|_| "Another cockpit is applying settings")?;
        let row = self
            .inspect(h, Some(enabled))
            .ok_or("Harness disappeared")?;
        if row.available && row.enabled == enabled {
            Ok(row)
        } else {
            Err(row.status)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fixture_edit(
        before: Option<&str>,
        port: u16,
        on: bool,
    ) -> Result<Option<String>, &'static str> {
        let current = format!("127.0.0.1:{port}");
        if before == Some("fixture-legacy-traces") {
            return Ok(on.then_some(current));
        }
        agenturm_protocol::tracing_setup::extension(before, current, on)
    }
    static FIXTURE: Harness = Harness {
        name: "Another agent",
        executable: "fixture-agent",
        root_env: "FIXTURE_ROOT",
        default_root: ".fixture",
        detection_files: &["settings"],
        setting: "settings",
        qualified_version: "1.0",
        edit: Some(fixture_edit),
        unavailable: "Unavailable",
        conflicting_env: &[],
        session_aliases: &[],
    };
    #[test]
    fn registered_setup_in_disposable_home() {
        if env::var_os("AGENTURM_TEST_SETUP_CHILD").is_none() {
            let home = env::temp_dir().join(format!(
                "agenturm-setup-test-{}-{:?}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&home).unwrap();
            let result = Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tracing_setup::tests::registered_setup_in_disposable_home",
                ])
                .env_clear()
                .env("HOME", &home)
                .env("PATH", &home)
                .env("AGENTURM_TEST_SETUP_CHILD", "1")
                .status()
                .unwrap();
            fs::remove_dir_all(home).unwrap();
            assert!(result.success());
            return;
        }
        static PROVIDERS: &[&Harness] = &[&FIXTURE];
        let setup = LocalSetup {
            providers: PROVIDERS,
            check_receiver: |_| Ok(()),
            ..LocalSetup::default()
        };
        let home = PathBuf::from(env::var_os("HOME").unwrap());
        fs::create_dir(home.join(".fixture")).unwrap();
        fs::write(home.join(".fixture/transcript.jsonl"), "old history").unwrap();
        assert!(setup.first_launch());
        assert!(setup.list().is_empty());
        let file = home.join("fixture-agent");
        fs::write(&file, "#!/bin/sh\necho 0.8\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!setup.list()[0].available);
        fs::write(&file, "#!/bin/sh\necho 1.0\n").unwrap();
        let row = setup.list().remove(0);
        assert!(row.available && !row.enabled);
        let path = home.join(".fixture/settings");
        assert!(setup.apply(&row.id, true).unwrap().enabled);
        assert_eq!(fs::read_to_string(&path).unwrap(), "127.0.0.1:14318");
        fs::write(&path, "fixture-legacy-traces").unwrap();
        assert!(setup.list()[0].upgrade);
        assert!(setup.apply(&row.id, true).unwrap().enabled);
        assert!(!setup.list()[0].upgrade);
        assert_eq!(fs::read_to_string(&path).unwrap(), "127.0.0.1:14318");
        fs::write(&path, "user-owned").unwrap();
        assert!(setup.apply(&row.id, false).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "user-owned");
        fs::write(&path, "127.0.0.1:14318").unwrap();
        assert!(!setup.apply(&row.id, false).unwrap().enabled);
        assert!(!path.exists());
        setup.remember().unwrap();
        assert!(!setup.first_launch());
    }
    #[test]
    fn native_exporters_round_trip_and_leave_conflicts_alone() {
        let codex = &agenturm_codex_harness::tracing_setup::HARNESS;
        let edit = codex.edit.unwrap();
        let before = "# comment\n[otel]\nlog_user_prompt = false\n";
        let on = edit(Some(before), 1234, true).unwrap().unwrap();
        assert!(on.contains("[otel.metrics_exporter.otlp-http]"));
        let legacy = on
            .split("\n# Agenturm local metrics export")
            .next()
            .unwrap();
        assert_eq!(
            edit(Some(legacy), 1234, true).unwrap().as_deref(),
            Some(on.as_str())
        );
        assert!(edit(Some("[otel]\nmetrics_exporter = 'none'"), 1234, true).is_err());
        assert_eq!(
            edit(Some(&on), 1234, false).unwrap().as_deref(),
            Some(before)
        );
        assert!(edit(Some("[otel]\ntrace_exporter = 'none'"), 1234, true).is_err());
        assert!(edit(Some(&on.replace("binary", "json")), 1234, false).is_err());
        let edit = agenturm_claude_harness::tracing_setup::HARNESS
            .edit
            .unwrap();
        let before = r#"{"env":{"MY_SETTING":"secret"},"model":"keep"}"#;
        let on = edit(Some(before), 1234, true).unwrap().unwrap();
        let mut legacy: serde_json::Value = serde_json::from_str(&on).unwrap();
        let env = legacy["env"].as_object_mut().unwrap();
        assert_eq!(
            env["OTEL_EXPORTER_OTLP_METRICS_ENDPOINT"],
            "http://127.0.0.1:1234/v1/metrics"
        );
        env.retain(|key, _| !key.contains("METRICS"));
        env.insert("AGENTURM_MANAGED_LOCAL_TRACING".into(), "v1".into());
        assert_eq!(
            edit(Some(&legacy.to_string()), 1234, true)
                .unwrap()
                .as_deref(),
            Some(on.as_str())
        );
        let off = edit(Some(&on), 1234, false).unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&off).unwrap(),
            serde_json::from_str::<serde_json::Value>(before).unwrap()
        );
        assert!(
            edit(
                Some(r#"{"env":{"OTEL_EXPORTER_OTLP_HEADERS":"private"}}"#),
                1234,
                true
            )
            .is_err()
        );
    }
}
