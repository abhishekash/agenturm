use agenturm_protocol::tracing_setup::Harness;
pub const HARNESS: Harness = Harness {
    name: "Kiro",
    executable: "kiro-cli",
    root_env: "KIRO_HOME",
    default_root: ".kiro",
    detection_files: &["settings/cli.json"],
    setting: "",
    qualified_version: "",
    edit: None,
    unavailable: "Trace setup unavailable",
    session_aliases: &[],
    conflicting_env: &[],
};
