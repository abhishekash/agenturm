use agenturm_kernel::{
    ExtensionId, Observation, ObservationExtension, ObservationExtensionInput, ObservationIdentity,
    ObservationKind, ObservationScope, ObservationSelectionScope,
};
use agenturm_runtime::{
    ExtensionDataGrant, ProcessObservationExtension, ProcessObservationExtensionConfig,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn executable_hash() -> (PathBuf, String) {
    let executable = PathBuf::from(env!("CARGO_BIN_EXE_agenturm-extension-fixture"));
    let digest = Sha256::digest(std::fs::read(&executable).unwrap());
    let pin = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    (executable, pin)
}

fn config(plugin_id: &str) -> ProcessObservationExtensionConfig {
    let (executable, sha256) = executable_hash();
    let grant = if plugin_id == "example.no-read" {
        ExtensionDataGrant::Lifecycle
    } else {
        ExtensionDataGrant::Usage
    };
    ProcessObservationExtensionConfig {
        plugin_id: ExtensionId::parse(plugin_id).unwrap(),
        executable,
        sha256,
        features: vec!["capability/1".into(), "ui-contribution/1".into()],
        grants: BTreeSet::from([grant]),
    }
}

fn input() -> Observation {
    Observation {
        harness_id: ExtensionId::parse("harness.pi").unwrap(),
        event_id: "must-not-cross-process".into(),
        revision: 3,
        identity: ObservationIdentity {
            scope: ObservationScope::Session,
            session_id: Some("must-not-cross-process".into()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns: 123,
        kind: ObservationKind::Usage {
            input_tokens: Some(9),
            output_tokens: Some(2),
            cache_read_tokens: None,
            cache_write_tokens: None,
            total_tokens: Some(11),
        },
    }
}

#[test]
fn process_extension_handshake_projection_and_atomic_outputs_work() {
    let plugin = ProcessObservationExtension::new(config("example.extension")).unwrap();
    let observations = [input()];
    let output = plugin
        .evaluate(&ObservationExtensionInput {
            observations: &observations,
            snapshot_id: 41,
            observations_truncated: false,
            selection_scope: ObservationSelectionScope::Filtered,
        })
        .unwrap();
    assert_eq!(output.metrics[0].label, "fixture metric");
    assert_eq!(output.metrics[0].value, "1");
    assert_eq!(output.pane.unwrap().title, "Fixture pane");
}

#[test]
fn process_extension_rejects_extra_frame_and_cleans_child() {
    let plugin = ProcessObservationExtension::new(config("example.extra")).unwrap();
    let observations = [input()];
    let error = plugin
        .evaluate(&ObservationExtensionInput {
            observations: &observations,
            snapshot_id: 1,
            observations_truncated: false,
            selection_scope: ObservationSelectionScope::Latest,
        })
        .unwrap_err();
    assert!(error.contains("extra frame"));
}

#[test]
fn process_extension_deadline_kills_hanging_child() {
    let plugin = ProcessObservationExtension::new(config("example.hanging")).unwrap();
    let observations = [input()];
    let error = plugin
        .evaluate(&ObservationExtensionInput {
            observations: &observations,
            snapshot_id: 1,
            observations_truncated: false,
            selection_scope: ObservationSelectionScope::Latest,
        })
        .unwrap_err();
    assert!(error.contains("deadline"));
}

#[test]
fn escaped_descendant_retaining_stdout_cannot_block_evaluation_cleanup() {
    let plugin = ProcessObservationExtension::new(config("example.descendant")).unwrap();
    let observations = [input()];
    let started = std::time::Instant::now();
    let error = plugin
        .evaluate(&ObservationExtensionInput {
            observations: &observations,
            snapshot_id: 1,
            observations_truncated: false,
            selection_scope: ObservationSelectionScope::Latest,
        })
        .unwrap_err();
    assert!(error.contains("deadline"));
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn process_extension_rejects_bad_handshake_oversize_and_nonzero_exit() {
    for (plugin_id, expected) in [
        ("example.bad-handshake", "handshake mismatch"),
        ("example.malformed", "invalid extension response"),
        ("example.oversized", "frame length is invalid"),
        ("example.nonzero", "exited unsuccessfully"),
    ] {
        let plugin = ProcessObservationExtension::new(config(plugin_id)).unwrap();
        let observations = [input()];
        let error = plugin
            .evaluate(&ObservationExtensionInput {
                observations: &observations,
                snapshot_id: 1,
                observations_truncated: false,
                selection_scope: ObservationSelectionScope::Latest,
            })
            .unwrap_err();
        assert!(error.contains(expected), "{plugin_id}: {error}");
    }
}

#[test]
fn process_extension_request_write_obeys_deadline_when_child_stops_reading() {
    let plugin = ProcessObservationExtension::new(config("example.no-read")).unwrap();
    let observations = (0..500)
        .map(|_| {
            let mut observation = input();
            observation.kind = ObservationKind::Lifecycle {
                state: "s".repeat(64),
                reason_code: Some("r".repeat(64)),
            };
            observation
        })
        .collect::<Vec<_>>();
    let error = plugin
        .evaluate(&ObservationExtensionInput {
            observations: &observations,
            snapshot_id: 1,
            observations_truncated: false,
            selection_scope: ObservationSelectionScope::Latest,
        })
        .unwrap_err();
    assert!(error.contains("deadline"));
}

#[cfg(unix)]
fn hex_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(unix)]
struct Scratch(PathBuf);

#[cfg(unix)]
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
            "agenturm d019 extension {label} {}-{nonce}-{sequence}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn install_fixture(&self) -> (PathBuf, String) {
        let directory = self.0.join("Program Files/Independent Extension");
        std::fs::create_dir_all(&directory).unwrap();
        let executable = directory.join("synthetic extension fixture");
        std::fs::copy(
            env!("CARGO_BIN_EXE_agenturm-extension-fixture"),
            &executable,
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let digest = hex_digest(&std::fs::read(&executable).unwrap());
        (executable, digest)
    }
}

#[cfg(unix)]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
fn custom_config(
    plugin_id: &str,
    executable: PathBuf,
    sha256: String,
    features: &[&str],
    grants: &[ExtensionDataGrant],
) -> ProcessObservationExtensionConfig {
    ProcessObservationExtensionConfig {
        plugin_id: ExtensionId::parse(plugin_id).unwrap(),
        executable,
        sha256,
        features: features
            .iter()
            .map(|feature| (*feature).to_owned())
            .collect(),
        grants: grants.iter().copied().collect(),
    }
}

#[cfg(unix)]
#[test]
fn synthetic_independent_extension_runs_from_path_with_spaces() {
    let scratch = Scratch::new("synthetic spaces");
    let (executable, sha256) = scratch.install_fixture();
    let plugin = ProcessObservationExtension::new(custom_config(
        "fixture.d019-independent-extension",
        executable,
        sha256,
        &["capability/1", "ui-contribution/1"],
        &[ExtensionDataGrant::Usage, ExtensionDataGrant::MessageRole],
    ))
    .unwrap();
    let observations = [input()];
    let output = plugin
        .evaluate(&ObservationExtensionInput {
            observations: &observations,
            snapshot_id: 19,
            observations_truncated: false,
            selection_scope: ObservationSelectionScope::Latest,
        })
        .unwrap();
    assert_eq!(output.metrics.len(), 1);
    assert_eq!(output.metrics[0].label, "fixture metric");
    assert_eq!(output.metrics[0].value, "1");
    let pane = output.pane.expect("declared pane");
    assert_eq!(pane.title, "Fixture pane");
    assert_eq!(pane.rows[0].value, "1");
}

#[cfg(unix)]
#[test]
fn missing_changed_and_oversized_artifacts_fail_before_spawn() {
    let scratch = Scratch::new("artifact pinning");
    let missing = scratch.0.join("Missing Executable/extension");
    let error = ProcessObservationExtension::new(custom_config(
        "fixture.d019-missing",
        missing,
        "a".repeat(64),
        &["capability/1"],
        &[],
    ))
    .err()
    .expect("missing executable must fail");
    assert!(error.contains("cannot be resolved"), "{error}");

    let (executable, sha256) = scratch.install_fixture();
    let plugin = ProcessObservationExtension::new(custom_config(
        "fixture.d019-changed",
        executable.clone(),
        sha256,
        &["capability/1"],
        &[ExtensionDataGrant::Usage],
    ))
    .unwrap();
    let marker = scratch.0.join("changed artifact was executed");
    std::fs::write(
        &executable,
        format!("#!/bin/sh\nprintf changed > '{}'\n", marker.display()),
    )
    .unwrap();
    let observations = [input()];
    let error = plugin
        .evaluate(&ObservationExtensionInput {
            observations: &observations,
            snapshot_id: 1,
            observations_truncated: false,
            selection_scope: ObservationSelectionScope::Latest,
        })
        .unwrap_err();
    assert!(error.contains("SHA-256 mismatch"), "{error}");
    assert!(
        !marker.exists(),
        "changed artifact must not be executed after pinning"
    );

    let oversized = scratch.0.join("oversized-extension");
    let file = std::fs::File::create(&oversized).unwrap();
    file.set_len(64 * 1024 * 1024 + 1).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&oversized, std::fs::Permissions::from_mode(0o700)).unwrap();
    let plugin = ProcessObservationExtension::new(custom_config(
        "fixture.d019-oversized-artifact",
        oversized,
        "a".repeat(64),
        &["capability/1"],
        &[],
    ))
    .unwrap();
    let error = plugin
        .evaluate(&ObservationExtensionInput {
            observations: &observations,
            snapshot_id: 1,
            observations_truncated: false,
            selection_scope: ObservationSelectionScope::Latest,
        })
        .unwrap_err();
    assert!(error.contains("bounded regular file"), "{error}");
}

#[cfg(unix)]
#[test]
fn invalid_extension_declarations_are_rejected() {
    let scratch = Scratch::new("invalid declarations");
    let (executable, sha256) = scratch.install_fixture();
    let cases = [
        (
            custom_config(
                "fixture.d019-relative",
                PathBuf::from("relative/extension"),
                sha256.clone(),
                &["capability/1"],
                &[],
            ),
            "must be absolute",
        ),
        (
            custom_config(
                "fixture.d019-bad-sha",
                executable.clone(),
                "A".repeat(64),
                &["capability/1"],
                &[],
            ),
            "SHA-256 pin is invalid",
        ),
        (
            custom_config(
                "fixture.d019-missing-feature",
                executable.clone(),
                sha256.clone(),
                &["ui-contribution/1"],
                &[],
            ),
            "feature declaration is invalid",
        ),
        (
            custom_config(
                "fixture.d019-unknown-feature",
                executable.clone(),
                sha256.clone(),
                &["capability/1", "unknown/1"],
                &[],
            ),
            "feature declaration is invalid",
        ),
        (
            custom_config(
                "fixture.d019-duplicate-feature",
                executable.clone(),
                sha256,
                &["capability/1", "capability/1"],
                &[],
            ),
            "feature declaration is invalid",
        ),
    ];
    for (config, expected) in cases {
        let error = ProcessObservationExtension::new(config)
            .err()
            .expect("invalid declaration must fail");
        assert!(error.contains(expected), "{error} vs {expected}");
    }
}
