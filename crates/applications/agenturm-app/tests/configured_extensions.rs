#![cfg(unix)]

use agenturm_app::{AgenturmApp, Command, execute_inspect_ui, parse_command};
use agenturm_kernel::{ExtensionId, ExtensionStage};
use agenturm_runtime::{
    ExtensionDataGrant, ProcessObservationExtension, ProcessObservationExtensionConfig,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().canonicalize().unwrap();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = base.join(format!(
            "agenturm D-019 configured extensions {label} {}-{nonce}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn write_executable(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn inspect_command(database: &Path, catalog: &Path, plugin_id: &str) -> Result<Command, String> {
    parse_command(&[
        "inspect".into(),
        "--db".into(),
        database.to_string_lossy().into_owned(),
        "--extension-catalog".into(),
        catalog.to_string_lossy().into_owned(),
        "--extension".into(),
        plugin_id.to_owned(),
    ])
}

fn extension_fixture() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("AGENTURM_RUNTIME_EXTENSION_FIXTURE") {
        let path = PathBuf::from(path);
        return path.is_file().then_some(path);
    }
    let executable = std::env::current_exe().ok()?;
    let debug = executable.parent()?.parent()?;
    let path = debug.join("agenturm-extension-fixture");
    path.is_file().then_some(path)
}

fn capability_grants(grants: &BTreeSet<String>) -> BTreeSet<ExtensionDataGrant> {
    grants
        .iter()
        .map(|grant| match grant.as_str() {
            "usage" => Ok(ExtensionDataGrant::Usage),
            "message-role" => Ok(ExtensionDataGrant::MessageRole),
            "tool" => Ok(ExtensionDataGrant::Tool),
            "check" => Ok(ExtensionDataGrant::Check),
            "lifecycle" => Ok(ExtensionDataGrant::Lifecycle),
            "diagnostic" => Ok(ExtensionDataGrant::Diagnostic),
            other => Err(format!("unsupported grant {other}")),
        })
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn configured_catalog_preserves_synthetic_identity_and_rejects_unsafe_cases() {
    let scratch = Scratch::new("catalog validation");
    let executable = scratch
        .0
        .join("Program Files/Independent Extension/synthetic extension");
    write_executable(&executable, b"#!/bin/sh\nexit 0\n");
    let pinned = digest(&fs::read(&executable).unwrap());
    let plugin_id = "fixture.d019-independent-extension";
    let catalog_path = scratch
        .0
        .join("Configuration Files With Spaces/extension catalog.json");
    fs::create_dir_all(catalog_path.parent().unwrap()).unwrap();
    let database = scratch.0.join("state/read-only history.sqlite");
    let write_catalog = |value: &serde_json::Value| {
        fs::write(&catalog_path, serde_json::to_vec(value).unwrap()).unwrap();
    };
    let entry = |executable: &Path, sha256: &str, features: &[&str], grants: &[&str]| {
        json!({
            "plugin_id": plugin_id,
            "executable": executable,
            "sha256": sha256,
            "protocol": 1,
            "features": features,
            "grants": grants,
        })
    };

    write_catalog(&json!({
        "version": 1,
        "extensions": [entry(
            &executable,
            &pinned,
            &["capability/1", "ui-contribution/1"],
            &["usage", "message-role"],
        )],
    }));
    let Command::Inspect(options) = inspect_command(&database, &catalog_path, plugin_id).unwrap()
    else {
        panic!("inspect options expected");
    };
    assert_eq!(options.extensions.extensions.len(), 1);
    let resolved = &options.extensions.extensions[0];
    assert_eq!(resolved.plugin_id.as_str(), plugin_id);
    assert_eq!(resolved.executable, executable.canonicalize().unwrap());
    assert_eq!(resolved.sha256, pinned);
    assert_eq!(resolved.protocol, 1);
    assert_eq!(
        resolved.features,
        BTreeSet::from(["capability/1".into(), "ui-contribution/1".into()])
    );
    assert_eq!(
        resolved.grants,
        BTreeSet::from(["message-role".into(), "usage".into()])
    );
    // The app verifies the selected artifact and registers the process
    // extension before attempting to open the missing archive.
    assert!(execute_inspect_ui(&options).is_err());
    assert!(!database.exists());

    write_catalog(&json!({
        "version": 1,
        "extensions": [entry(
            &scratch.0.join("missing executable path/extension"),
            &pinned,
            &["capability/1"],
            &["usage"],
        )],
    }));
    let error = inspect_command(&database, &catalog_path, plugin_id).unwrap_err();
    assert!(error.contains("cannot resolve executable"), "{error}");

    // A changed artifact after the catalog was resolved must fail pinning
    // before any database is opened or executable is launched.
    write_catalog(&json!({
        "version": 1,
        "extensions": [entry(
            &executable,
            &pinned,
            &["capability/1", "ui-contribution/1"],
            &["usage", "message-role"],
        )],
    }));
    let Command::Inspect(options) = inspect_command(&database, &catalog_path, plugin_id).unwrap()
    else {
        panic!("inspect options expected");
    };
    let marker = scratch.0.join("changed configured extension ran");
    write_executable(
        &executable,
        format!("#!/bin/sh\nprintf changed > '{}'\n", marker.display()).as_bytes(),
    );
    let error = execute_inspect_ui(&options).unwrap_err();
    assert!(error.contains("SHA-256 mismatch"), "{error}");
    assert!(!database.exists());
    assert!(!marker.exists());

    write_catalog(&json!({
        "version": 1,
        "extensions": [entry(
            &executable,
            &pinned,
            &["capability/1"],
            &["raw-content"],
        )],
    }));
    let error = inspect_command(&database, &catalog_path, plugin_id).unwrap_err();
    assert!(
        error.contains("invalid process extension grants"),
        "{error}"
    );

    write_catalog(&json!({
        "version": 1,
        "extensions": [entry(
            &executable,
            &pinned,
            &["capability/1", "unknown/1"],
            &["usage"],
        )],
    }));
    let error = inspect_command(&database, &catalog_path, plugin_id).unwrap_err();
    assert!(
        error.contains("invalid process extension features"),
        "{error}"
    );

    fs::write(&catalog_path, vec![b' '; 64 * 1024 + 1]).unwrap();
    let error = inspect_command(&database, &catalog_path, plugin_id).unwrap_err();
    assert!(error.contains("64 KiB limit"), "{error}");
}

#[test]
fn independent_process_extension_runs_through_configuration_and_registration() {
    let Some(fixture) = extension_fixture() else {
        eprintln!("skipping configured extension fixture: set AGENTURM_RUNTIME_EXTENSION_FIXTURE");
        return;
    };
    let scratch = Scratch::new("independent process extension");
    let executable = scratch
        .0
        .join("Program Files/Synthetic Independent Extension/agenturm-synthetic-extension");
    if let Some(parent) = executable.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::copy(&fixture, &executable).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let pinned = digest(&fs::read(&executable).unwrap());
    let plugin_id = "fixture.d019-independent-extension";
    let catalog_path = scratch
        .0
        .join("Configuration Files With Spaces/extension catalog.json");
    fs::create_dir_all(catalog_path.parent().unwrap()).unwrap();
    fs::write(
        &catalog_path,
        serde_json::to_vec(&json!({
            "version": 1,
            "extensions": [{
                "plugin_id": plugin_id,
                "executable": executable,
                "sha256": pinned,
                "protocol": 1,
                "features": ["capability/1", "ui-contribution/1"],
                "grants": ["usage", "message-role"],
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    let database = scratch.0.join("state/history.sqlite");
    let Command::Inspect(options) = inspect_command(&database, &catalog_path, plugin_id).unwrap()
    else {
        panic!("inspect options expected");
    };
    let mut app = AgenturmApp::empty_composition();
    for entry in &options.extensions.extensions {
        let extension = ProcessObservationExtension::new(ProcessObservationExtensionConfig {
            plugin_id: entry.plugin_id.clone(),
            executable: entry.executable.clone(),
            sha256: entry.sha256.clone(),
            features: entry.features.iter().cloned().collect(),
            grants: capability_grants(&entry.grants),
        })
        .unwrap();
        app.register_observation_extension(entry.plugin_id.clone(), extension)
            .unwrap();
    }
    let id = ExtensionId::parse(plugin_id).unwrap();
    let snapshot = app.refresh();
    assert!(snapshot.failures.is_empty(), "{:?}", snapshot.failures);
    assert_eq!(snapshot.metrics[&id][0].label, "fixture metric");
    assert_eq!(snapshot.metrics[&id][0].value, "0");
    assert_eq!(snapshot.panes[&id].title, "Fixture pane");
    assert_eq!(snapshot.panes[&id].rows[0].value, "0");

    let marker = scratch.0.join("changed independent extension ran");
    fs::write(
        &executable,
        format!("#!/bin/sh\nprintf changed > '{}'\n", marker.display()),
    )
    .unwrap();
    let snapshot = app.refresh();
    assert!(!snapshot.metrics.contains_key(&id));
    let failure = snapshot
        .failures
        .iter()
        .find(|failure| failure.extension_id == id)
        .expect("changed artifact failure");
    assert_eq!(failure.stage, ExtensionStage::ObservationExtension);
    assert!(failure.message.contains("SHA-256 mismatch"), "{failure:?}");
    assert!(!marker.exists());

    fs::remove_file(&executable).unwrap();
    let snapshot = app.refresh();
    let failure = snapshot
        .failures
        .iter()
        .find(|failure| failure.extension_id == id)
        .expect("missing executable failure");
    assert_eq!(failure.stage, ExtensionStage::ObservationExtension);
    assert!(
        failure.message.contains("executable is unavailable"),
        "{failure:?}"
    );
}
