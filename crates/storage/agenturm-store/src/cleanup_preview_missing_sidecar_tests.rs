use super::*;

#[test]
fn missing_workspace_sidecar_is_unknown_for_pinned_evidence() {
    let source = std::env::temp_dir().join(format!(
        "agenturm-missing-workspace-{}.sqlite",
        std::process::id()
    ));
    let temp = PrivateSnapshotDir::create().expect("private snapshot directory");
    let loaded = load_saved_task_protection(&source, &temp, [0; 32], None);
    assert!(!loaded.pinned_dimension.verified);
    assert_eq!(loaded.pinned_dimension.state, ProtectionState::Unknown);
}
