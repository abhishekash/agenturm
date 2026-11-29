use agenturm_protocol::tracing_setup::Harness;
pub const HARNESS: Harness = Harness {
    name: "Pi",
    executable: "pi",
    root_env: "PI_CODING_AGENT_DIR",
    default_root: ".pi/agent",
    detection_files: &["settings.json"],
    setting: "extensions/agenturm-tracing.ts",
    qualified_version: "1.7.0",
    edit: Some(edit),
    unavailable: "Version has not been verified",
    session_aliases: &[],
    conflicting_env: &[],
};

fn edit(content: Option<&str>, port: u16, enable: bool) -> Result<Option<String>, &'static str> {
    let script = agenturm_protocol::tracing_setup::extension_script(
        include_str!("agenturm-tracing.ts"),
        port,
    );
    agenturm_protocol::tracing_setup::extension(content, script, enable)
}
