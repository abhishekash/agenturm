#![cfg(target_os = "macos")]

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

const LABEL: &str = "com.agenturm.collector";
const PLIST_NAME: &str = "com.agenturm.collector.plist";

fn temporary_directory() -> PathBuf {
    std::env::temp_dir().join(format!(
        "agenturm-launchd-cli-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    config: PathBuf,
    database: PathBuf,
    launch_agents: PathBuf,
    plist: PathBuf,
    unrelated: PathBuf,
    log: PathBuf,
    state: PathBuf,
    path: OsString,
}

impl Fixture {
    fn new() -> Self {
        let root = temporary_directory();
        let home = root.join("home");
        let launch_agents = home.join("Library/LaunchAgents");
        fs::create_dir_all(&launch_agents).expect("create user LaunchAgents fixture");
        fs::set_permissions(&launch_agents, fs::Permissions::from_mode(0o755))
            .expect("make LaunchAgents fixture private to its owner");
        let unrelated = launch_agents.join("unrelated.plist");
        fs::write(&unrelated, "unrelated launch agent").expect("write unrelated plist");

        let fake_bin = root.join("fake bin");
        fs::create_dir_all(&fake_bin).expect("create fake launchctl directory");
        let launchctl = fake_bin.join("launchctl");
        fs::write(
            &launchctl,
            concat!(
                "#!/bin/sh\n",
                "printf '%s\\n' \"$*\" >> \"$AGENTURM_LAUNCHCTL_LOG\"\n",
                "state=\"$AGENTURM_LAUNCHCTL_STATE\"\n",
                "case \"$1\" in\n",
                "  print)\n",
                "    case \"$2\" in\n",
                "      */com.agenturm.collector)\n",
                "        if [ -f \"$state\" ]; then printf 'service loaded\\n'; exit 0; fi\n",
                "        printf 'Could not find service\\n' >&2; exit 113 ;;\n",
                "      gui/*)\n",
                "        if [ \"${AGENTURM_FAKE_DOMAIN_ABSENT:-0}\" = \"1\" ]; then\n",
                "          printf 'Could not find domain for %s\\n' \"$2\" >&2; exit 113\n",
                "        fi\n",
                "        printf 'domain %s\\n' \"$2\"; exit 0 ;;\n",
                "    esac\n",
                "    printf 'unexpected print target: %s\\n' \"$2\" >&2; exit 2 ;;\n",
                "  bootstrap)\n",
                "    if [ \"${AGENTURM_FAKE_BOOTSTRAP_FAIL:-0}\" = \"1\" ]; then\n",
                "      printf 'Bootstrap failed: 5: Input/output error\\n' >&2; exit 5\n",
                "    fi\n",
                "    : > \"$state\"; exit 0 ;;\n",
                "  bootout)\n",
                "    if [ -f \"$state\" ]; then rm -f \"$state\"; fi; exit 0 ;;\n",
                "  kickstart)\n",
                "    : > \"$state\"; exit 0 ;;\n",
                "esac\n",
                "printf 'unexpected launchctl command: %s\\n' \"$*\" >&2\n",
                "exit 2\n",
            ),
        )
        .expect("write launchctl shim");
        fs::set_permissions(&launchctl, fs::Permissions::from_mode(0o700))
            .expect("make launchctl shim executable");

        let config = root.join("sources.json");
        fs::write(
            &config,
            format!(
                r#"{{"version":1,"plugin_host":"/bin/true","sources":[{{"plugin_id":"example.rust-pi-harness","adapter":"/bin/true","source_root":"{}","source_id":"harness.pi"}}]}}"#,
                root.join("native-sources").display()
            ),
        )
        .expect("write collection config");
        let database = root.join("state data/agenturm.sqlite");
        fs::create_dir_all(database.parent().unwrap()).expect("create history directory");
        fs::write(&database, "retained history").expect("write retained history fixture");
        let log = root.join("launchctl.log");
        let state = root.join("launchctl.loaded");
        let original_path = std::env::var_os("PATH").unwrap_or_default();
        let mut path_entries = std::env::split_paths(&original_path).collect::<Vec<_>>();
        path_entries.insert(0, fake_bin);
        let path = std::env::join_paths(path_entries).expect("compose fake command PATH");
        let plist = launch_agents.join(PLIST_NAME);
        Self {
            root,
            home,
            config,
            database,
            launch_agents,
            plist,
            unrelated,
            log,
            state,
            path,
        }
    }

    fn command(&self, arguments: &[&str], environment: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_agenturm"));
        command
            .args(arguments)
            .env("HOME", &self.home)
            .env("PATH", &self.path)
            .env("AGENTURM_OTLP_PORT", "24318")
            .env("AGENTURM_LAUNCHCTL_LOG", &self.log)
            .env("AGENTURM_LAUNCHCTL_STATE", &self.state)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME");
        for (key, value) in environment {
            command.env(key, value);
        }
        command.output().expect("run Agenturm service command")
    }

    fn clear_log(&self) {
        let _ = fs::remove_file(&self.log);
    }

    fn log(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn assert_inventory_preserved(&self) {
        assert_eq!(
            fs::read_to_string(&self.unrelated).expect("read unrelated plist"),
            "unrelated launch agent"
        );
        assert_eq!(
            fs::read(&self.database).expect("read retained history"),
            b"retained history"
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn assert_plutil_lint(path: &Path) {
    let output = Command::new("plutil")
        .args(["-lint"])
        .arg(path)
        .output()
        .expect("run plutil -lint");
    assert!(
        output.status.success(),
        "plutil -lint failed: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn cli_manages_launch_agent_lifecycle_with_fake_launchctl_and_plutil_lint() {
    let fixture = Fixture::new();
    let install_args = [
        "service",
        "install",
        "--config",
        fixture.config.to_str().unwrap(),
        "--db",
        fixture.database.to_str().unwrap(),
    ];

    // First full lifecycle cycle: install, idempotent reinstall, status, remove.
    let install = fixture.command(&install_args, &[]);
    assert!(
        install.status.success(),
        "service install failed: {}",
        String::from_utf8_lossy(&install.stderr)
    );
    assert!(String::from_utf8_lossy(&install.stdout).contains("Installed and started"));
    let contents = fs::read_to_string(&fixture.plist).expect("read installed launch agent");
    assert!(contents.contains(&format!("<string>{LABEL}</string>")));
    assert!(contents.contains("<string>collect</string>"));
    assert!(contents.contains("<string>--watch</string>"));
    assert!(contents.contains("<string>2000</string>"));
    assert!(contents.contains("<key>AGENTURM_OTLP_PORT</key>"));
    assert!(contents.contains("<string>24318</string>"));
    assert!(contents.contains("<key>AGENTURM_COLLECTOR_OTLP</key>"));
    assert!(contents.contains(fixture.database.to_str().unwrap()));
    assert!(!contents.contains("/bin/sh"));
    assert_eq!(
        fs::metadata(&fixture.plist)
            .expect("inspect launch agent")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_plutil_lint(&fixture.plist);
    assert!(fixture.state.is_file());
    fixture.assert_inventory_preserved();
    let log = fixture.log();
    assert!(log.contains("print gui/"), "{log}");
    assert!(log.contains("bootstrap gui/"), "{log}");
    assert!(log.contains(fixture.plist.to_str().unwrap()), "{log}");
    assert!(!log.contains("system/"), "{log}");

    let status = fixture.command(&["service", "status"], &[]);
    assert!(
        status.status.success(),
        "service status failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(String::from_utf8_lossy(&status.stdout).contains("service loaded"));

    fixture.clear_log();
    let reinstall = fixture.command(&install_args, &[]);
    assert!(
        reinstall.status.success(),
        "repeated service install failed: {}",
        String::from_utf8_lossy(&reinstall.stderr)
    );
    let log = fixture.log();
    assert!(log.contains("bootout gui/"), "{log}");
    assert!(log.contains("bootstrap gui/"), "{log}");
    assert!(log.contains(LABEL), "{log}");
    assert!(fixture.state.is_file());
    assert_eq!(
        fs::read_to_string(&fixture.plist).expect("read updated launch agent"),
        contents
    );
    assert_plutil_lint(&fixture.plist);

    fixture.clear_log();
    let uninstall = fixture.command(&["service", "uninstall"], &[]);
    assert!(
        uninstall.status.success(),
        "service uninstall failed: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );
    assert!(!fixture.plist.exists());
    assert!(!fixture.state.exists());
    assert!(fixture.log().contains("bootout gui/"));
    assert!(fixture.log().contains(LABEL));
    assert!(fixture.launch_agents.join("unrelated.plist").is_file());
    fixture.assert_inventory_preserved();

    let not_loaded = fixture.command(&["service", "status"], &[]);
    assert!(not_loaded.status.success());
    assert!(String::from_utf8_lossy(&not_loaded.stdout).contains("not loaded"));

    // Second lifecycle cycle includes a failed bootstrap and deterministic retry.
    fixture.clear_log();
    let failed_start = fixture.command(&install_args, &[("AGENTURM_FAKE_BOOTSTRAP_FAIL", "1")]);
    assert!(!failed_start.status.success());
    let stderr = String::from_utf8_lossy(&failed_start.stderr);
    assert!(stderr.contains("launch agent was written to"), "{stderr}");
    assert!(stderr.contains(fixture.plist.to_str().unwrap()), "{stderr}");
    assert!(stderr.contains("Bootstrap failed"), "{stderr}");
    assert!(fixture.plist.is_file());
    assert!(!fixture.state.exists());
    assert_plutil_lint(&fixture.plist);

    let retry = fixture.command(&install_args, &[]);
    assert!(
        retry.status.success(),
        "service install retry failed: {}",
        String::from_utf8_lossy(&retry.stderr)
    );
    assert!(fixture.state.is_file());
    assert_plutil_lint(&fixture.plist);
    let uninstall = fixture.command(&["service", "uninstall"], &[]);
    assert!(uninstall.status.success());
    assert!(!fixture.plist.exists());
    assert!(!fixture.state.exists());
    fixture.assert_inventory_preserved();
    assert!(fixture.root.join("state data").is_dir());

    // Existing overlap refusal stays active on macOS.
    let overlapping_source_root = fixture.root.join("overlapping-source-root");
    let overlapping_config = fixture.root.join("overlapping-sources.json");
    let overlapping_database = overlapping_source_root.join("agenturm.sqlite");
    fs::write(
        &overlapping_config,
        format!(
            r#"{{"version":1,"plugin_host":"/bin/true","sources":[{{"plugin_id":"example.rust-pi-harness","adapter":"/bin/true","source_root":"{}","source_id":"harness.pi"}}]}}"#,
            overlapping_source_root.display()
        ),
    )
    .expect("write overlapping collection config");
    let overlap = fixture.command(
        &[
            "service",
            "install",
            "--config",
            overlapping_config.to_str().unwrap(),
            "--db",
            overlapping_database.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!overlap.status.success());
    assert!(String::from_utf8_lossy(&overlap.stderr).contains("must not overlap"));
    assert!(!overlapping_source_root.exists());
}

#[test]
fn cli_reports_absent_user_domain_without_creating_a_launch_agent() {
    let fixture = Fixture::new();
    let install = fixture.command(
        &[
            "service",
            "install",
            "--config",
            fixture.config.to_str().unwrap(),
            "--db",
            fixture.database.to_str().unwrap(),
        ],
        &[("AGENTURM_FAKE_DOMAIN_ABSENT", "1")],
    );
    assert!(!install.status.success());
    assert!(
        String::from_utf8_lossy(&install.stderr).contains("unavailable"),
        "{}",
        String::from_utf8_lossy(&install.stderr)
    );
    assert!(!fixture.plist.exists());

    let status = fixture.command(
        &["service", "status"],
        &[("AGENTURM_FAKE_DOMAIN_ABSENT", "1")],
    );
    assert!(status.status.success());
    let stdout = String::from_utf8_lossy(&status.stdout);
    assert!(stdout.contains("not loaded"), "{stdout}");
    assert!(stdout.contains("unavailable"), "{stdout}");

    let uninstall = fixture.command(
        &["service", "uninstall"],
        &[("AGENTURM_FAKE_DOMAIN_ABSENT", "1")],
    );
    assert!(
        uninstall.status.success(),
        "service uninstall failed: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );
    assert!(!fixture.plist.exists());
    fixture.assert_inventory_preserved();
}
