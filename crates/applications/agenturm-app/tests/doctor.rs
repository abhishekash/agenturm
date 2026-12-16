#![cfg(unix)]

use agenturm_store::Store;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

const SENTINEL: &str = "doctor-private-session-sentinel";

fn scratch(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "agenturm-doctor-cli-{label}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&path).unwrap();
    path
}

fn fixture(root: &Path) -> (PathBuf, PathBuf) {
    let bundle = root.join("bundle");
    let bin = bundle.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let app = bin.join("agenturm");
    fs::copy(env!("CARGO_BIN_EXE_agenturm"), &app).unwrap();
    fs::set_permissions(&app, fs::Permissions::from_mode(0o755)).unwrap();
    let host = bin.join("agenturm-plugin-host");
    fs::write(&host, b"synthetic host").unwrap();
    fs::set_permissions(&host, fs::Permissions::from_mode(0o755)).unwrap();
    let adapter_relative = "bin/agenturm-synthetic-harness";
    let adapter = bundle.join(adapter_relative);
    fs::write(&adapter, b"synthetic adapter").unwrap();
    let digest = format!("{:x}", Sha256::digest(fs::read(&adapter).unwrap()));
    fs::write(
        bundle.join("agenturm-plugins.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "plugins": [{
                "plugin_id": "fixture.synthetic-harness",
                "adapter": adapter_relative,
                "sha256": digest,
                "protocol": 1,
                "features": ["source-adapter/1", "configured-root/1"],
                "observation_format": "agenturm-observations/1",
                "discovery": {
                    "namespace": "synthetic",
                    "default_root": ".synthetic/sessions",
                    "shape": "jsonl_tree"
                }
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    (app, home)
}

fn history_path(home: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    let directory = home.join("Library/Application Support/Agenturm/Rust");
    #[cfg(not(target_os = "macos"))]
    let directory = home.join(".local/state/agenturm-rust");
    directory.join("history.sqlite")
}

fn write_session(home: &Path) {
    let root = home.join(".synthetic/sessions");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("session.jsonl"),
        format!("{{\"private\":\"{SENTINEL}\"}}\n"),
    )
    .unwrap();
}

fn run_doctor(app: &Path, home: &Path, json: bool) -> Output {
    let mut command = Command::new(app);
    command.arg("doctor");
    if json {
        command.arg("--json");
    }
    command
        .env_clear()
        .env("HOME", home)
        .env("PATH", "")
        .output()
        .unwrap()
}

fn inventory(root: &Path) -> BTreeMap<PathBuf, (String, u32)> {
    let mut entries = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            let mode = metadata.permissions().mode();
            if metadata.is_dir() {
                entries.insert(relative, (String::new(), mode));
                pending.push(path);
            } else if metadata.is_file() {
                let mut file = File::open(&path).unwrap();
                let mut hasher = Sha256::new();
                let mut buffer = [0u8; 64 * 1024];
                loop {
                    let read = file.read(&mut buffer).unwrap();
                    if read == 0 {
                        break;
                    }
                    hasher.update(&buffer[..read]);
                }
                entries.insert(relative, (format!("{:x}", hasher.finalize()), mode));
            }
        }
    }
    entries
}

#[test]
fn built_doctor_good_fixture_human_json_stable_and_read_only() {
    let root = scratch("good");
    let (app, home) = fixture(&root);
    write_session(&home);
    let db = history_path(&home);
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    drop(Store::open(&db).unwrap());
    let before = inventory(&root);

    let first = run_doctor(&app, &home, true);
    assert_eq!(
        first.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let json: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["overall"], "ok");
    assert_eq!(json["exit_code"], 0);
    let checks = json["checks"].as_array().unwrap();
    assert!(checks.iter().all(|check| {
        check["id"].is_string()
            && check["status"].is_string()
            && check["detail"].is_string()
            && (check["action"].is_string() || check["action"].is_null())
            && check["blocking"].is_boolean()
    }));
    let check = |id: &str| {
        checks
            .iter()
            .find(|check| check["id"] == id)
            .unwrap_or_else(|| panic!("missing {id}"))
    };
    assert_eq!(check("source.synthetic")["status"], "available");
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        assert_eq!(check("capability.prompt_history")["status"], "available");
        assert_eq!(
            check("capability.prompt_history")["detail"],
            "verified local prompt history is compiled for this platform"
        );
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        assert_eq!(check("capability.prompt_history")["status"], "unsupported");
        assert_eq!(
            check("capability.prompt_history")["detail"],
            "verified local prompt history is not compiled for this platform"
        );
    }
    assert_eq!(check("history_store")["status"], "available");
    assert_eq!(check("history_sessions")["status"], "available");
    assert!(
        check("history_sessions")["detail"]
            .as_str()
            .unwrap()
            .contains("0 sessions")
    );
    assert_eq!(check("recorded_sources")["status"], "available");
    let text = String::from_utf8_lossy(&first.stdout);
    assert!(!text.contains(SENTINEL));
    assert!(!text.contains(home.to_str().unwrap()));
    assert!(!text.contains("session.jsonl"));

    let second = run_doctor(&app, &home, true);
    assert_eq!(second.status.code(), Some(0));
    assert_eq!(first.stdout, second.stdout);

    let human = run_doctor(&app, &home, false);
    assert_eq!(human.status.code(), Some(0));
    let human = String::from_utf8(human.stdout).unwrap();
    assert!(human.starts_with("Agenturm doctor: ok\n"));
    assert!(human.contains("[available] source.synthetic:"));
    assert!(human.contains("[available] history_store:"));
    assert!(!human.contains(SENTINEL));
    assert!(!human.contains(home.to_str().unwrap()));
    assert!(!human.contains("session.jsonl"));

    assert_eq!(before, inventory(&root));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn built_doctor_denied_fixture_exits_nonzero_in_both_modes_and_preserves_inventory() {
    let root = scratch("denied");
    let (app, home) = fixture(&root);
    write_session(&home);
    let db = history_path(&home);
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    drop(Store::open(&db).unwrap());
    let source_root = home.join(".synthetic/sessions");
    let original_mode = fs::metadata(&source_root).unwrap().permissions().mode() & 0o777;
    let before = inventory(&root);
    fs::set_permissions(&source_root, fs::Permissions::from_mode(0o000)).unwrap();

    let json_output = run_doctor(&app, &home, true);
    assert_eq!(json_output.status.code(), Some(1));
    let json: Value = serde_json::from_slice(&json_output.stdout).unwrap();
    assert_eq!(json["overall"], "attention");
    assert_eq!(json["exit_code"], 1);
    let source = json["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["id"] == "source.synthetic")
        .unwrap();
    assert_eq!(source["status"], "denied");
    assert_eq!(source["blocking"], true);

    let human = run_doctor(&app, &home, false);
    assert_eq!(human.status.code(), Some(1));
    let human = String::from_utf8(human.stdout).unwrap();
    assert!(human.starts_with("Agenturm doctor: attention needed\n"));
    assert!(human.contains("[denied!] source.synthetic:"));
    assert!(human.contains("action:"));
    assert!(!human.contains(SENTINEL));
    assert!(!human.contains(home.to_str().unwrap()));

    fs::set_permissions(&source_root, fs::Permissions::from_mode(original_mode)).unwrap();
    assert_eq!(before, inventory(&root));
    fs::remove_dir_all(root).unwrap();
}
