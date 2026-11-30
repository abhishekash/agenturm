use agenturm_protocol::tracing_setup::Harness;
pub const HARNESS: Harness = Harness {
    name: "OpenCode",
    executable: "opencode",
    root_env: "OPENCODE_CONFIG_DIR",
    default_root: ".config/opencode",
    detection_files: &["opencode.json", "opencode.jsonc"],
    setting: "plugins/agenturm-tracing.ts",
    qualified_version: "2.2.5",
    edit: Some(edit),
    unavailable: "Version has not been verified",
    session_aliases: &[],
    conflicting_env: &["OTEL_EXPORTER_OTLP_ENDPOINT"],
};

fn edit(content: Option<&str>, port: u16, enable: bool) -> Result<Option<String>, &'static str> {
    let script = agenturm_protocol::tracing_setup::extension_script(
        include_str!("agenturm-tracing.ts"),
        port,
    );
    agenturm_protocol::tracing_setup::extension(content, script, enable)
}
