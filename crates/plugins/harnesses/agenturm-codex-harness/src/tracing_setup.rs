use agenturm_protocol::tracing_setup::Harness;
pub const HARNESS: Harness = Harness {
    name: "Codex",
    executable: "codex",
    root_env: "CODEX_HOME",
    default_root: ".codex",
    detection_files: &["config.toml"],
    setting: "config.toml",
    qualified_version: "0.172.0",
    edit: Some(edit),
    unavailable: "Version has not been verified",
    session_aliases: &[
        ("codex_exec", "thread_id"),
        ("codex_cli_rs", "thread_id"),
        ("codex_tui", "thread_id"),
        ("codex_app_server", "thread_id"),
    ],
    conflicting_env: &[
        "OTEL_EXPORTER_OTLP_ENDPOINT",
        "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
        "OTEL_EXPORTER_OTLP_HEADERS",
        "OTEL_EXPORTER_OTLP_TRACES_HEADERS",
    ],
};

fn edit(content: Option<&str>, port: u16, enable: bool) -> Result<Option<String>, &'static str> {
    let original = content.unwrap_or("");
    let parse = |s: &str| {
        s.parse::<toml_edit::DocumentMut>()
            .map_err(|_| "Check config.toml syntax")
    };
    let doc = parse(original)?;
    let marker = "# Agenturm local trace export";
    let block = format!(
        "\n{marker}\n[otel.trace_exporter.otlp-http]\nendpoint = \"http://127.0.0.1:{port}/v1/traces\"\nprotocol = \"binary\"\nheaders = {{}}\n# End Agenturm local trace export\n"
    );
    let exporter = |d: &toml_edit::DocumentMut| {
        d.get("otel")
            .and_then(|t| t.get("trace_exporter"))
            .is_some()
    };
    if let Some(index) = original.find(&block) {
        let mut restored = original.to_owned();
        restored.replace_range(index..index + block.len(), "");
        let fields = doc
            .get("otel")
            .and_then(|x| x.get("trace_exporter"))
            .and_then(|x| x.as_table_like());
        if !fields.is_some_and(|x| {
            x.len() == 1
                && x.get("otlp-http")
                    .and_then(|x| x.as_table_like())
                    .is_some_and(|x| x.len() == 3)
        }) || exporter(&parse(&restored)?)
        {
            return Err("Exporter was edited");
        }
        return Ok(Some(if enable {
            original.to_owned()
        } else {
            restored
        }));
    }
    if original.contains(marker) || exporter(&doc) {
        return Err("Existing trace exporter");
    }
    if !enable {
        return Ok(content.map(str::to_owned));
    }
    let updated = format!("{original}{block}");
    if !exporter(&parse(&updated)?) {
        return Err("Cannot add trace exporter");
    }
    Ok(Some(updated))
}
