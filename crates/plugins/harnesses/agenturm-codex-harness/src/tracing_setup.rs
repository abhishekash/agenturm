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
        "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
        "OTEL_EXPORTER_OTLP_METRICS_HEADERS",
        "OTEL_EXPORTER_OTLP_METRICS_PROTOCOL",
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
    let metric_marker = "# Agenturm local metrics export";
    let metrics = format!(
        "\n{metric_marker}\n[otel.metrics_exporter.otlp-http]\nendpoint = \"http://127.0.0.1:{port}/v1/metrics\"\nprotocol = \"binary\"\nheaders = {{}}\n# End Agenturm local metrics export\n"
    );
    let mut updated = original.to_owned();
    for (field, marker, managed) in [
        ("trace_exporter", marker, &block),
        ("metrics_exporter", metric_marker, &metrics),
    ] {
        let exporter = doc.get("otel").and_then(|otel| otel.get(field));
        if original.contains(managed) {
            let restored = updated.replacen(managed, "", 1);
            // A marker inside a string, or extra fields added to our table, is not ours.
            let exact = exporter.and_then(|x| x.as_table_like()).is_some_and(|x| {
                x.len() == 1
                    && x.get("otlp-http")
                        .and_then(|x| x.as_table_like())
                        .is_some_and(|x| x.len() == 3)
            });
            if !exact
                || parse(&restored)?
                    .get("otel")
                    .and_then(|t| t.get(field))
                    .is_some()
            {
                return Err("Exporter was edited");
            }
            if !enable {
                updated = restored;
            }
        } else if original.contains(marker) {
            return Err("Exporter was edited");
        } else if enable {
            if exporter.is_some() {
                return Err("Existing telemetry exporter");
            }
            updated.push_str(managed);
        }
    }
    let parsed = parse(&updated)?;
    if enable
        && !["trace_exporter", "metrics_exporter"]
            .iter()
            .all(|field| parsed.get("otel").and_then(|t| t.get(*field)).is_some())
    {
        return Err("Cannot add telemetry exporters");
    }
    Ok(if updated == original {
        content.map(str::to_owned)
    } else {
        Some(updated)
    })
}
