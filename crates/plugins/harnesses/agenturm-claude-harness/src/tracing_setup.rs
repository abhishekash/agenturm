use agenturm_protocol::tracing_setup::Harness;
pub const HARNESS: Harness = Harness {
    name: "Claude Code",
    executable: "claude",
    root_env: "CLAUDE_CONFIG_DIR",
    default_root: ".claude",
    detection_files: &["settings.json"],
    setting: "settings.json",
    qualified_version: "2.1.331",
    edit: Some(edit),
    unavailable: "Version has not been verified",
    session_aliases: &[],
    conflicting_env: &[
        "OTEL_EXPORTER_OTLP_ENDPOINT",
        "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
        "OTEL_EXPORTER_OTLP_HEADERS",
        "OTEL_EXPORTER_OTLP_TRACES_HEADERS",
        "OTEL_TRACES_EXPORTER",
        "OTEL_EXPORTER_OTLP_TRACES_PROTOCOL",
        "CLAUDE_CODE_ENHANCED_TELEMETRY_BETA",
        "ENABLE_ENHANCED_TELEMETRY_BETA",
        "BETA_TRACING_ENDPOINT",
        "CLAUDE_CODE_ENABLE_TELEMETRY",
        "OTEL_LOGS_EXPORTER",
        "OTEL_METRICS_EXPORTER",
        "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
        "OTEL_EXPORTER_OTLP_METRICS_HEADERS",
        "OTEL_EXPORTER_OTLP_METRICS_PROTOCOL",
    ],
};

fn edit(content: Option<&str>, port: u16, enable: bool) -> Result<Option<String>, &'static str> {
    use serde_json::{Map, Value};
    let mut settings: Map<String, Value> =
        serde_json::from_str(content.unwrap_or("{}")).map_err(|_| "Check settings.json syntax")?;
    let had_env = settings.contains_key("env");
    let env = settings
        .entry("env")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or("Check settings.json env")?;
    let endpoint = format!("http://127.0.0.1:{port}/v1/traces");
    let metric_endpoint = format!("http://127.0.0.1:{port}/v1/metrics");
    let mut keys = vec![
        ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
        ("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA", "1"),
        ("OTEL_TRACES_EXPORTER", "otlp"),
        ("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL", "http/protobuf"),
        ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", endpoint.as_str()),
    ];
    const OWNER: &str = "AGENTURM_MANAGED_LOCAL_TRACING";
    let metric_keys = [
        ("OTEL_METRICS_EXPORTER", "otlp"),
        ("OTEL_EXPORTER_OTLP_METRICS_PROTOCOL", "http/protobuf"),
        (
            "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
            metric_endpoint.as_str(),
        ),
    ];
    let mut original_env = had_env;
    if let Some(marker) = env.get(OWNER) {
        let (created, metrics_managed) = match marker.as_str() {
            Some("v1") => (false, false),
            Some("v1-created-env") => (true, false),
            Some("v2") => (false, true),
            Some("v2-created-env") => (true, true),
            _ => return Err("Tracing settings were edited"),
        };
        original_env = !created;
        if metrics_managed {
            keys.extend(metric_keys);
        }
        if !keys
            .iter()
            .all(|(k, v)| env.get(*k).and_then(Value::as_str) == Some(*v))
        {
            return Err("Tracing settings were edited");
        }
        if enable && metrics_managed {
            return Ok(content.map(str::to_owned));
        }
        for (k, _) in &keys {
            env.remove(*k);
        }
        env.remove(OWNER);
    } else if !enable {
        return Ok(content.map(str::to_owned));
    }
    if enable {
        if env.keys().any(|k| {
            k.starts_with("OTEL_") || k.contains("TELEMETRY") || k == "BETA_TRACING_ENDPOINT"
        }) {
            return Err("Existing telemetry settings");
        }
        env.insert(
            OWNER.into(),
            Value::from(if original_env { "v2" } else { "v2-created-env" }),
        );
        for (k, v) in keys.into_iter().chain(metric_keys) {
            env.insert(k.into(), Value::from(v));
        }
    } else if env.is_empty() && !original_env {
        settings.remove("env");
    }
    Ok(Some(format!(
        "{}\n",
        serde_json::to_string_pretty(&settings).map_err(|_| "Cannot encode settings")?
    )))
}
