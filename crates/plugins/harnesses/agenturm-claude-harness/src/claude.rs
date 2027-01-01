//! Bounded, content-free translation of one Claude Code main-transcript row.

mod worker_spawns;

use agenturm_jsonl_source::Result;
use agenturm_protocol::observation::{
    McpCall, McpMethod, claude_file_edit_summary, is_mcp_identifier, mcp_tool_labels,
};
use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::fmt::Write;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

// Leave room for the turn/usage fields and the shared JSONL cursor envelope.
// Even two maximum-length labels fit as one exact current declaration.
const MAX_MCP_CHECKPOINT_BYTES: usize = 384;
const MAX_MCP_DECLARATIONS: usize = 4;
const MAX_PRELUDE_BYTES: usize = 64 * 1024;

fn invalid(message: &'static str) -> Box<dyn Error> {
    message.into()
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))[..32].to_owned()
}

fn worker_checkpoint(worker: &str) -> String {
    if worker.is_empty() {
        "x".into()
    } else {
        digest(worker)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Context {
    pub session_id: String,
    prelude_end: Option<u64>,
    header_discovered: bool,
    legacy_admission: bool,
    pub turn_id: String,
    worker_id: String,
    last_usage_key: String,
    last_usage: [Option<u64>; 4],
    mcp: Vec<McpDeclaration>,
    worker_spawns: worker_spawns::WorkerSpawns,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct McpDeclaration {
    operation: String,
    worker: String,
    turn: String,
    /// Conflicting declarations with the same anchor withhold name linkage.
    labels: Option<(String, String)>,
}

impl McpDeclaration {
    fn wire_len(&self) -> usize {
        let (server, tool) = self.labels.as_ref().map_or(("-", "-"), |(server, tool)| {
            (server.as_str(), tool.as_str())
        });
        5 + self.operation.len() + self.worker.len() + self.turn.len() + server.len() + tool.len()
    }
}

impl Context {
    pub(crate) fn use_legacy_admission(&mut self) {
        self.legacy_admission = true;
    }

    fn mcp_checkpoint_limit(&self) -> usize {
        // The prelude checkpoint adds a length-delimited session ID. Reserve
        // six bytes for its prefix and separators, including a 3-digit length.
        let extra = self.prelude_end.map_or(0, |_| self.session_id.len() + 6);
        MAX_MCP_CHECKPOINT_BYTES - extra
    }

    fn mcp_worker(&self) -> String {
        worker_checkpoint(&self.worker_id)
    }

    fn remember_mcp(&mut self, operation: &str, labels: Option<(&str, &str)>) {
        let worker = self.mcp_worker();
        let turn = checkpoint_field(&self.turn_id);
        if let Some(call) = self
            .mcp
            .iter_mut()
            .find(|call| call.operation == operation && call.worker == worker && call.turn == turn)
        {
            if call
                .labels
                .as_ref()
                .is_some_and(|(server, tool)| Some((server.as_str(), tool.as_str())) != labels)
            {
                call.labels = None;
            }
            return;
        }
        let Some((server, tool)) = labels else { return };
        self.mcp.push(McpDeclaration {
            operation: operation.to_owned(),
            worker,
            turn: turn.to_owned(),
            labels: Some((server.to_owned(), tool.to_owned())),
        });
        while self.mcp.len() > MAX_MCP_DECLARATIONS
            || self.mcp.iter().map(McpDeclaration::wire_len).sum::<usize>()
                > self.mcp_checkpoint_limit()
        {
            self.mcp.remove(0);
        }
    }

    fn mcp_labels(&self, operation: &str) -> Option<(&str, &str)> {
        let worker = self.mcp_worker();
        let turn = checkpoint_field(&self.turn_id);
        self.mcp
            .iter()
            .find(|call| call.operation == operation && call.worker == worker && call.turn == turn)
            .and_then(|call| call.labels.as_ref())
            .map(|(server, tool)| (server.as_str(), tool.as_str()))
    }
}

pub(crate) fn header_identity(raw: &[u8]) -> Result<Context> {
    verify_binding_fields(raw)?;
    let row: Value = serde_json::from_slice(raw)?;
    match row.get("sessionId") {
        Some(session) => {
            let session = session
                .as_str()
                .filter(|id| identifier(id))
                .ok_or_else(|| invalid("invalid Claude session identity"))?;
            Ok(Context {
                session_id: session.to_owned(),
                ..Context::default()
            })
        }
        None if raw.len() <= MAX_PRELUDE_BYTES && file_history_prelude(&row) => Ok(Context {
            prelude_end: Some(raw.len() as u64),
            ..Context::default()
        }),
        None => Err(invalid("Claude main transcript first row lacks sessionId")),
    }
}

/// A typed read detects repeated binding fields before a JSON map could
/// reduce them to a single value. Other fields need no second allocation.
fn verify_binding_fields(raw: &[u8]) -> Result<()> {
    #[derive(Deserialize)]
    struct BindingFields {
        #[serde(rename = "type")]
        _kind: Option<IgnoredAny>,
        #[serde(rename = "sessionId")]
        _session: Option<IgnoredAny>,
        #[serde(rename = "agentId")]
        _worker: Option<IgnoredAny>,
    }
    if serde_json::from_slice::<BindingFields>(raw).is_err() {
        return Err(invalid("invalid or repeated Claude binding fields"));
    }
    Ok(())
}

fn file_history_prelude(row: &Value) -> bool {
    row.get("sessionId").is_none()
        && row.get("agentId").is_none()
        && initial_file_history_snapshot(row)
}

fn initial_file_history_snapshot(row: &Value) -> bool {
    row["type"].as_str() == Some("file-history-snapshot")
        && row["isSnapshotUpdate"].as_bool() == Some(false)
        && row["messageId"].as_str().is_some_and(identifier)
        && row["messageId"] == row["snapshot"]["messageId"]
        && row["snapshot"]["trackedFileBackups"].is_object()
}

fn checkpoint_field(value: &str) -> &str {
    if value.is_empty() { "x" } else { value }
}

pub(crate) fn checkpoint(context: &Context) -> String {
    let mut checkpoint = checkpoint_base(context);
    context.worker_spawns.encode(&mut checkpoint);
    checkpoint
}

fn checkpoint_base(context: &Context) -> String {
    let number = |value: Option<u64>| value.map_or("x".to_owned(), |value| value.to_string());
    let mut checkpoint = context.prelude_end.map_or_else(String::new, |_| {
        format!("p{}:{}:", context.session_id.len(), context.session_id)
    });
    write!(
        checkpoint,
        "{}.{}.{}.{}.{}.{}.{}",
        if context.header_discovered { "d" } else { "c" },
        checkpoint_field(&context.turn_id),
        checkpoint_field(&context.last_usage_key),
        number(context.last_usage[0]),
        number(context.last_usage[1]),
        number(context.last_usage[2]),
        number(context.last_usage[3])
    )
    .expect("writing a string does not fail");
    for call in &context.mcp {
        let (server, tool) = call.labels.as_ref().map_or(("-", "-"), |(server, tool)| {
            (server.as_str(), tool.as_str())
        });
        write!(
            checkpoint,
            ":{}:{}:{}:{server}:{tool}",
            call.operation, call.worker, call.turn
        )
        .expect("writing a string does not fail");
    }
    checkpoint
}

pub(crate) fn restore(context: &mut Context, checkpoint: &str) -> Result<()> {
    let checkpoint_bytes = checkpoint.len();
    let checkpoint = if context.prelude_end.is_some() {
        let shape = || invalid("invalid Claude prelude checkpoint");
        let (length, payload) = checkpoint
            .strip_prefix('p')
            .and_then(|checkpoint| checkpoint.split_once(':'))
            .ok_or_else(shape)?;
        let length: usize = length.parse().map_err(|_| shape())?;
        let (session, checkpoint) = payload.split_at_checked(length).ok_or_else(shape)?;
        let checkpoint = checkpoint.strip_prefix(':').ok_or_else(shape)?;
        if (session.is_empty() && checkpoint != "c.x.x.x.x.x.x")
            || (!session.is_empty() && !identifier(session))
        {
            return Err(shape());
        }
        context.session_id = session.to_owned();
        checkpoint
    } else {
        checkpoint
    };
    let (checkpoint, spawn_suffix) = checkpoint
        .split_once(worker_spawns::PREFIX)
        .map_or((checkpoint, None), |(base, suffix)| (base, Some(suffix)));
    let (base, mcp) = checkpoint.split_once(':').unwrap_or((checkpoint, ""));
    if checkpoint.ends_with(':') {
        return Err(invalid("invalid Claude MCP checkpoint"));
    }
    let fields: Vec<_> = base.split('.').collect();
    if fields.len() != 7 || !matches!(fields[0], "c" | "d") {
        return Err(invalid("invalid Claude turn checkpoint"));
    }
    let hash = |value: &str| {
        value == "x"
            || value.len() == 32
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    };
    if !hash(fields[1]) || !hash(fields[2]) {
        return Err(invalid("invalid Claude checkpoint identity"));
    }
    context.header_discovered = fields[0] == "d";
    context.turn_id = if fields[1] == "x" {
        String::new()
    } else {
        fields[1].to_owned()
    };
    context.last_usage_key = if fields[2] == "x" {
        String::new()
    } else {
        fields[2].to_owned()
    };
    for (index, raw) in fields[3..].iter().enumerate() {
        context.last_usage[index] = if *raw == "x" {
            None
        } else {
            let value = raw.parse::<u64>()?;
            if value > i64::MAX as u64 {
                return Err(invalid("Claude checkpoint usage exceeds range"));
            }
            Some(value)
        };
    }
    if context.last_usage_key.is_empty() && context.last_usage.iter().any(Option::is_some) {
        return Err(invalid("Claude checkpoint usage lacks identity"));
    }
    context.worker_spawns = worker_spawns::WorkerSpawns::restore(
        spawn_suffix,
        !context.turn_id.is_empty(),
        checkpoint_bytes,
    )?;
    if context.legacy_admission {
        context.worker_spawns = worker_spawns::WorkerSpawns::default();
    }
    context.mcp.clear();
    if !mcp.is_empty() {
        let fields = mcp.split(':').collect::<Vec<_>>();
        let (entries, rest) = fields.as_chunks::<5>();
        if !rest.is_empty()
            || entries.len() > MAX_MCP_DECLARATIONS
            || mcp.len() >= context.mcp_checkpoint_limit()
        {
            return Err(invalid("Claude MCP checkpoint exceeds its bounds"));
        }
        for &[operation, worker, turn, server, tool] in entries {
            if operation == "x"
                || !hash(operation)
                || !hash(worker)
                || turn != checkpoint_field(&context.turn_id)
                || context
                    .mcp
                    .iter()
                    .any(|known| known.operation == operation && known.worker == worker)
            {
                return Err(invalid("invalid Claude MCP checkpoint operation"));
            }
            let labels = if server == "-" && tool == "-" {
                None
            } else if is_mcp_identifier(server)
                && is_mcp_identifier(tool)
                && !server.contains("__")
                && !tool.contains("__")
            {
                Some((server.to_owned(), tool.to_owned()))
            } else {
                return Err(invalid("invalid Claude MCP checkpoint labels"));
            };
            context.mcp.push(McpDeclaration {
                operation: operation.to_owned(),
                worker: worker.to_owned(),
                turn: turn.to_owned(),
                labels,
            });
        }
    }
    Ok(())
}

pub(crate) fn revision(offset: u64) -> Result<u32> {
    if offset > (1 << 31) - 1 {
        return Err(invalid("Claude source offset exceeds revision budget"));
    }
    Ok(u32::try_from(offset)?)
}

fn timestamp(row: &Value) -> Result<String> {
    let raw = row
        .get("timestamp")
        .and_then(Value::as_str)
        .ok_or("Claude row lacks timestamp")?;
    let stamp = OffsetDateTime::parse(raw, &Rfc3339)?.unix_timestamp_nanos();
    if stamp < 0 || stamp > i64::MAX as i128 {
        return Err(invalid("Claude timestamp exceeds supported range"));
    }
    Ok(stamp.to_string())
}

fn identity(context: &Context, operation: Option<&str>) -> Value {
    let mut result = json!({"session_id":context.session_id});
    if !context.worker_id.is_empty() {
        result["worker_id"] = json!(context.worker_id);
    }
    if !context.turn_id.is_empty() {
        result["turn_id"] = json!(context.turn_id);
    }
    if let Some(operation) = operation {
        result["operation_id"] = json!(operation);
    }
    result
}

fn fact(
    event_id: String,
    revision: u32,
    kind: &str,
    time_ns: &str,
    context: &Context,
    operation: Option<&str>,
    payload: Value,
) -> Value {
    json!({"event_id":event_id,"revision":revision,"kind":kind,
           "time_ns":time_ns,"identity":identity(context,operation),
           "payload":payload})
}

fn has_text(content: &Value) -> bool {
    match content {
        Value::String(text) => !text.is_empty(),
        Value::Array(blocks) => blocks.iter().any(|block| {
            block.get("type").and_then(Value::as_str) == Some("text")
                && block
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.is_empty())
        }),
        _ => false,
    }
}

fn category(name: &str) -> &'static str {
    if name.starts_with("mcp__") {
        "mcp"
    } else if matches!(name, "Bash" | "bash" | "Shell" | "shell") {
        "shell"
    } else if matches!(
        name,
        "Read"
            | "Write"
            | "Edit"
            | "Glob"
            | "Grep"
            | "MultiEdit"
            | "read"
            | "write"
            | "edit"
            | "glob"
            | "grep"
    ) {
        "file"
    } else {
        "other"
    }
}

/// Narrow adapter-side validation for edit tool inputs whose native shape
/// the protocol summary helper expects. This keeps malformed edit tool calls
/// as generic file tool rows instead of reporting count-only edit facts.
fn valid_claude_file_edit_input(name: &str, input: Option<&Value>) -> bool {
    let Some(fields) = input.and_then(Value::as_object) else {
        return false;
    };
    let Some(path) = fields.get("file_path").and_then(Value::as_str) else {
        return false;
    };
    if path.is_empty() || path.len() > 512 || path.chars().any(char::is_control) {
        return false;
    }
    let has_pair = |value: &Value| {
        value.get("old_string").and_then(Value::as_str).is_some()
            && value.get("new_string").and_then(Value::as_str).is_some()
    };
    let fields_pair = || {
        fields.get("old_string").and_then(Value::as_str).is_some()
            && fields.get("new_string").and_then(Value::as_str).is_some()
    };
    match name.to_ascii_lowercase().as_str() {
        "write" => fields.get("content").and_then(Value::as_str).is_some(),
        "edit" => fields_pair(),
        "multiedit" => fields
            .get("edits")
            .and_then(Value::as_array)
            .is_some_and(|edits| {
                !edits.is_empty()
                    && edits.len() <= agenturm_protocol::observation::FileEdit::MAX_CHANGES
                    && edits.iter().all(has_pair)
            }),
        _ => false,
    }
}

fn mcp_payload((server, tool): (&str, &str), result: &str) -> Value {
    json!(McpCall {
        server: Some(server.to_owned()),
        tool: Some(tool.to_owned()),
        method: McpMethod::ToolsCall,
        duration_ns: None,
        result: result.to_owned(),
    })
}

fn append_bounded_details(facts: &mut Vec<Value>, details: Vec<Value>) -> Result<()> {
    use agenturm_jsonl_source::{MAX_STRUCTURAL_TOKENS, structural_tokens};
    // Preserve all existing facts on dense lines. Leave room for the shared
    // cursor and batch envelope within the configured host frame limits.
    const MAX_RECORDS: usize = 256;
    const MAX_BYTES: usize = 64 * 1024 - 1024;
    if details.is_empty() {
        return Ok(());
    }
    let encoded = serde_json::to_vec(facts)?;
    let mut bytes = encoded.len();
    let mut tokens = structural_tokens(&encoded);
    for detail in details {
        let encoded = serde_json::to_vec(&detail)?;
        bytes += encoded.len() + 1;
        tokens += structural_tokens(&encoded) + 1;
        if facts.len() >= MAX_RECORDS || bytes > MAX_BYTES || tokens > MAX_STRUCTURAL_TOKENS - 64 {
            break;
        }
        facts.push(detail);
    }
    Ok(())
}

fn count(value: &Value) -> Result<u64> {
    let amount = value.as_u64().ok_or("invalid Claude usage counter")?;
    if amount > i64::MAX as u64 {
        return Err(invalid("Claude usage counter exceeds supported range"));
    }
    Ok(amount)
}

fn usage(raw: &Value, context: &mut Context, key: &str) -> Result<Option<Value>> {
    let Some(fields) = raw.as_object() else {
        return Err(invalid("Claude usage is not an object"));
    };
    let incoming = [
        fields.get("input_tokens").map(count).transpose()?,
        fields.get("output_tokens").map(count).transpose()?,
        fields
            .get("cache_read_input_tokens")
            .map(count)
            .transpose()?,
        fields
            .get("cache_creation_input_tokens")
            .map(count)
            .transpose()?,
    ];
    if incoming.iter().all(Option::is_none) {
        return Ok(None);
    }
    if context.last_usage_key != key {
        context.last_usage_key = key.to_owned();
        context.last_usage = [None; 4];
    }
    for (index, value) in incoming.into_iter().enumerate() {
        if let Some(value) = value {
            context.last_usage[index] = Some(context.last_usage[index].unwrap_or(0).max(value));
        }
    }
    let mut values = Map::new();
    let [input, output, cache_read, cache_write] = context.last_usage;
    if input.is_some() || cache_read.is_some() || cache_write.is_some() {
        let total = input
            .unwrap_or(0)
            .checked_add(cache_read.unwrap_or(0))
            .and_then(|sum| sum.checked_add(cache_write.unwrap_or(0)))
            .ok_or("Claude input usage exceeds supported range")?;
        if total > i64::MAX as u64 {
            return Err(invalid("Claude input usage exceeds supported range"));
        }
        values.insert("input_tokens".to_owned(), json!(total));
    }
    if let Some(value) = output {
        values.insert("output_tokens".to_owned(), json!(value));
    }
    if let Some(value) = cache_read {
        values.insert("cache_read_tokens".to_owned(), json!(value));
    }
    if let Some(value) = cache_write {
        values.insert("cache_write_tokens".to_owned(), json!(value));
    }
    Ok((!values.is_empty()).then_some(Value::Object(values)))
}

fn blocks(content: &Value) -> Result<&[Value]> {
    match content {
        Value::Array(blocks) if blocks.len() <= 128 => Ok(blocks),
        Value::Array(_) => Err(invalid("Claude content block budget exceeded")),
        Value::String(_) | Value::Null => Ok(&[]),
        _ => Err(invalid("invalid Claude message content shape")),
    }
}

fn header_discovery(
    raw: &[u8],
    context: &mut Context,
    origin: &str,
    offset: u64,
    time_ns: Option<&str>,
) -> Option<Value> {
    #[derive(Deserialize)]
    struct Evidence<'a> {
        #[serde(rename = "type")]
        _kind: &'a str,
        #[serde(rename = "sessionId")]
        session: &'a str,
        #[serde(rename = "agentId")]
        worker: Option<&'a str>,
        timestamp: Option<&'a str>,
        #[serde(rename = "customTitle")]
        _title: Option<IgnoredAny>,
        #[serde(rename = "agentName")]
        _agent_name: Option<IgnoredAny>,
        #[serde(rename = "messageId")]
        _message: Option<IgnoredAny>,
        #[serde(rename = "isSnapshotUpdate")]
        _update: Option<IgnoredAny>,
        #[serde(rename = "snapshot")]
        _snapshot: Option<IgnoredAny>,
    }

    if context.header_discovered
        || context.legacy_admission
        || !context.turn_id.is_empty()
        || time_ns == Some("0")
        || (offset != 0 && context.prelude_end != Some(offset))
    {
        return None;
    }
    // A strict second parse prevents conflicting timestamp or owner keys
    // from being reduced to one field in the general JSON map.
    let evidence: Evidence<'_> = serde_json::from_slice(raw).ok()?;
    if evidence.session != context.session_id
        || evidence.worker.unwrap_or_default() != context.worker_id
        || evidence.timestamp.is_some() != time_ns.is_some()
    {
        return None;
    }
    context.header_discovered = true;
    Some(fact(
        format!("claude:{origin}:{offset}:discovered"),
        0,
        "session_discovered",
        time_ns.unwrap_or("0"),
        context,
        None,
        json!({}),
    ))
}

pub(crate) fn resume_verified_header(
    raw: &[u8],
    context: &mut Context,
    origin: &str,
) -> Result<Option<Value>> {
    if context.header_discovered || context.session_id.is_empty() || !context.turn_id.is_empty() {
        return Ok(None);
    }
    let (facts, next) = translate_line(raw, context, origin, 0)?;
    let discovery = facts
        .into_iter()
        .find(|row| row["kind"] == "session_discovered");
    if discovery.is_some() {
        *context = next;
    }
    Ok(discovery)
}

/// Translate an entire line; the shared runtime commits its cursor only if
/// every returned fact fits in one acknowledged batch.
pub(crate) fn translate_line(
    raw: &[u8],
    context: &Context,
    origin: &str,
    offset: u64,
) -> Result<(Vec<Value>, Context)> {
    if context.prelude_end.is_some() {
        verify_binding_fields(raw)?;
    }
    let row: Value = serde_json::from_slice(raw)?;
    let kind = row
        .get("type")
        .and_then(Value::as_str)
        .ok_or("Claude row lacks type")?;
    let mut next = context.clone();
    if next.session_id.is_empty() {
        let prelude_end = next
            .prelude_end
            .ok_or_else(|| invalid("Claude session identity is unavailable"))?;
        if offset == 0 && raw.len() as u64 == prelude_end && file_history_prelude(&row) {
            return Ok((Vec::new(), next));
        }
        if offset != prelude_end || kind != "user" {
            return Err(invalid(
                "Claude file-history prelude must be followed by a user record",
            ));
        }
        next.session_id = row
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|id| identifier(id))
            .ok_or_else(|| invalid("Claude user record after the prelude lacks a valid sessionId"))?
            .to_owned();
    }
    if let Some(session) = row.get("sessionId")
        && session.as_str() != Some(next.session_id.as_str())
    {
        return Err(invalid("Claude session identity changed inside one file"));
    }
    let worker = row.get("agentId").and_then(Value::as_str);
    if row.get("agentId").is_some() && !worker.is_some_and(identifier) {
        return Err(invalid("invalid Claude worker identity"));
    }
    let row_key = row.get("uuid").and_then(Value::as_str).unwrap_or("");
    if row_key.len() > 512 {
        return Err(invalid("Claude row identity exceeds limit"));
    }
    let base = if row_key.is_empty() {
        format!("claude:{origin}:offset-{offset}")
    } else {
        format!("claude:{origin}:{}", digest(row_key))
    };
    let revision = revision(offset)?;
    let time_ns = if matches!(kind, "user" | "assistant") {
        timestamp(&row)?
    } else {
        row.get("timestamp")
            .map_or(Ok("0".to_owned()), |_| timestamp(&row))?
    };
    next.worker_id = worker.unwrap_or("").to_owned();
    if !matches!(kind, "user" | "assistant") {
        let presence_metadata = match kind {
            "custom-title" => row["customTitle"].is_string(),
            "agent-name" => row["agentName"].is_string(),
            "file-history-snapshot" => initial_file_history_snapshot(&row),
            _ => false,
        };
        // Only these verified metadata headers may report unknown time.
        // A supplied timestamp was validated above, including null rejection.
        let reported_time = row.get("timestamp").map(|_| time_ns.as_str());
        if presence_metadata
            && let Some(discovery) = header_discovery(raw, &mut next, origin, offset, reported_time)
        {
            return Ok((vec![discovery], next));
        }

        return Ok((
            vec![json!({"event_id":format!("{base}:unsupported"),
            "revision":revision,"kind":"diagnostic","time_ns":time_ns,
            "payload":{"code":"unsupported_claude_row","severity":"info"}})],
            next,
        ));
    }
    let message = row
        .get("message")
        .and_then(Value::as_object)
        .ok_or("Claude message is not an object")?;
    let content = message.get("content").unwrap_or(&Value::Null);
    let blocks = blocks(content)?;
    let mut facts = Vec::new();
    let mut details = Vec::new();
    if kind == "user" {
        let tool_results: Vec<_> = blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
            .collect();
        if tool_results.is_empty() && has_text(content) {
            next.turn_id = digest(if row_key.is_empty() { &base } else { row_key });
            next.mcp.clear();
            if !next.legacy_admission {
                next.worker_spawns =
                    worker_spawns::WorkerSpawns::start_turn(raw, &next.session_id, &next.worker_id);
            }
            facts.push(fact(
                format!("{base}:message"),
                revision,
                "message",
                &time_ns,
                &next,
                None,
                json!({"role":"user"}),
            ));
            facts.push(fact(
                format!("{base}:lifecycle"),
                revision,
                "lifecycle",
                &time_ns,
                &next,
                None,
                json!({"state":"running"}),
            ));
        } else if tool_results.is_empty() {
            if message
                .get("role")
                .is_none_or(|role| role.as_str() == Some("user"))
                && let Some(discovery) =
                    header_discovery(raw, &mut next, origin, offset, Some(&time_ns))
            {
                facts.push(discovery);
            } else {
                facts.push(json!({"event_id":format!("{base}:unsupported-user"),
                "revision":revision,"kind":"diagnostic","time_ns":time_ns,
                "payload":{"code":"unsupported_claude_user","severity":"info"}}));
            }
        }
        for (index, block) in tool_results.iter().enumerate() {
            let operation = block
                .get("tool_use_id")
                .and_then(Value::as_str)
                .ok_or("Claude tool result lacks tool_use_id")?;
            if operation.is_empty() || operation.len() > 512 {
                return Err(invalid("invalid Claude tool result identity"));
            }
            let failed = match block.get("is_error") {
                None => false,
                Some(Value::Bool(failed)) => *failed,
                Some(_) => return Err(invalid("Claude tool result has invalid is_error")),
            };
            let operation = digest(operation);
            let labels = next.mcp_labels(&operation);
            let result = if failed { "failed" } else { "succeeded" };
            facts.push(fact(
                format!("{base}:tool-result-{index}"),
                revision,
                "tool",
                &time_ns,
                &next,
                Some(&operation),
                json!({"category":if labels.is_some() { "mcp" } else { "other" }, "result":result}),
            ));
            if let Some(labels) = labels {
                details.push(fact(
                    format!("{base}:mcp-result-{index}"),
                    revision,
                    "mcp_call",
                    &time_ns,
                    &next,
                    Some(&operation),
                    mcp_payload(labels, result),
                ));
            }
            facts.push(fact(
                format!("{base}:lifecycle-{index}"),
                revision,
                "lifecycle",
                &time_ns,
                &next,
                None,
                json!({"state":"running"}),
            ));
        }
    } else {
        if has_text(content) {
            facts.push(fact(
                format!("{base}:message"),
                revision,
                "message",
                &time_ns,
                &next,
                None,
                json!({"role":"assistant"}),
            ));
        }
        if let Some(raw_usage) = message.get("usage") {
            let message_key = message
                .get("id")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .unwrap_or(&base);
            if message_key.len() > 512 {
                return Err(invalid("Claude model message identity exceeds limit"));
            }
            let key = digest(message_key);
            if let Some(counters) = usage(raw_usage, &mut next, &key)? {
                facts.push(fact(
                    format!("claude:{origin}:usage:{key}"),
                    revision,
                    "usage",
                    &time_ns,
                    &next,
                    None,
                    counters,
                ));
            }
        }
        for (index, block) in blocks.iter().enumerate() {
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            let operation = block
                .get("id")
                .and_then(Value::as_str)
                .ok_or("Claude tool use lacks ID")?;
            if operation.is_empty() || operation.len() > 512 {
                return Err(invalid("invalid Claude tool use identity"));
            }
            let operation = digest(operation);
            let name = block.get("name").and_then(Value::as_str).unwrap_or("");
            let labels = mcp_tool_labels(name);
            next.remember_mcp(&operation, labels);
            facts.push(fact(
                format!("{base}:tool-use-{index}"),
                revision,
                "tool",
                &time_ns,
                &next,
                Some(&operation),
                json!({"category":category(name),"result":"started"}),
            ));
            if let Some(labels) = labels {
                details.push(fact(
                    format!("{base}:mcp-use-{index}"),
                    revision,
                    "mcp_call",
                    &time_ns,
                    &next,
                    Some(&operation),
                    mcp_payload(labels, "started"),
                ));
            }
            // A recognized file-edit tool_use also reports its edit-count
            // summary. The input's paths and content stay in the transcript;
            // a malformed input withholds the summary without failing the
            // line, and a summary outside an active turn cannot satisfy the
            // operation identity the host requires of file edits.
            if !next.turn_id.is_empty()
                && valid_claude_file_edit_input(name, block.get("input"))
                && let Some(edit) = claude_file_edit_summary(name, block.get("input"))
            {
                details.push(fact(
                    format!("{base}:file-edit-{index}"),
                    revision,
                    "file_edit",
                    &time_ns,
                    &next,
                    Some(&operation),
                    json!(edit),
                ));
            }
        }
        match message.get("stop_reason").and_then(Value::as_str) {
            Some("end_turn" | "stop_sequence") => facts.push(fact(
                format!("{base}:lifecycle"),
                revision,
                "lifecycle",
                &time_ns,
                &next,
                None,
                json!({"state":"completed"}),
            )),
            Some("tool_use") => facts.push(fact(
                format!("{base}:lifecycle"),
                revision,
                "lifecycle",
                &time_ns,
                &next,
                None,
                json!({"state":"running"}),
            )),
            Some("max_tokens") => facts.push(fact(
                format!("{base}:lifecycle"),
                revision,
                "lifecycle",
                &time_ns,
                &next,
                None,
                json!({"state":"failed","reason_code":"claude_max_tokens"}),
            )),
            Some("pause") => facts.push(fact(
                format!("{base}:lifecycle"),
                revision,
                "lifecycle",
                &time_ns,
                &next,
                None,
                json!({"state":"paused","reason_code":"claude_paused"}),
            )),
            Some("error" | "refusal") => facts.push(fact(
                format!("{base}:lifecycle"),
                revision,
                "lifecycle",
                &time_ns,
                &next,
                None,
                json!({"state":"failed","reason_code":"claude_error"}),
            )),
            Some("cancelled" | "canceled" | "abort") => facts.push(fact(
                format!("{base}:lifecycle"),
                revision,
                "lifecycle",
                &time_ns,
                &next,
                None,
                json!({"state":"interrupted","reason_code":"claude_cancelled"}),
            )),
            Some(_) | None => {
                facts.push(json!({"event_id":format!("{base}:unsupported-stop"),
                    "revision":revision,"kind":"diagnostic","time_ns":time_ns,
                    "payload":{"code":"unsupported_claude_stop_reason","severity":"warning"}}));
            }
        }
    }
    for (index, block) in blocks.iter().enumerate() {
        let supported = matches!(
            (kind, block.get("type").and_then(Value::as_str)),
            ("user", Some("text" | "tool_result")) | ("assistant", Some("text" | "tool_use"))
        );
        if !supported {
            facts.push(
                json!({"event_id":format!("{base}:unsupported-block-{index}"),
                "revision":revision,"kind":"diagnostic","time_ns":time_ns,
                "payload":{"code":"unsupported_claude_block","severity":"info"}}),
            );
        }
    }
    append_bounded_details(&mut facts, details)?;
    if !next.legacy_admission && !next.turn_id.is_empty() {
        if kind == "assistant"
            && blocks.iter().any(|block| {
                block["type"].as_str() == Some("tool_use")
                    && (next.worker_spawns.is_tracking()
                        || matches!(block["name"].as_str(), Some("Agent" | "Task")))
            })
        {
            next.worker_spawns
                .note_declarations(raw, &next.session_id, &next.worker_id);
        } else if kind == "user"
            && next.worker_spawns.is_tracking()
            && row["toolUseResult"].is_object()
            && blocks.len() == 1
            && let Some((operation, outcome)) =
                next.worker_spawns
                    .take_result(raw, &next.session_id, &next.worker_id)
        {
            let detail = match outcome {
                worker_spawns::WorkerOutcome::Spawned(spawn) => fact(
                    format!("{base}:worker-spawn"),
                    revision,
                    "worker_spawn",
                    &time_ns,
                    &next,
                    Some(&operation),
                    json!(spawn),
                ),
                worker_spawns::WorkerOutcome::Launched(launch) => fact(
                    format!("{base}:worker-launch"),
                    revision,
                    "worker_launch",
                    &time_ns,
                    &next,
                    Some(&operation),
                    json!(launch),
                ),
            };
            append_bounded_details(&mut facts, vec![detail])?;
        }
        if next.worker_spawns.has_turn_owner() {
            let base_bytes = checkpoint_base(&next).len();
            next.worker_spawns.enforce_checkpoint_budget(base_bytes);
        }
    }
    Ok((facts, next))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NATIVE_WORKER_PROMPT: &[u8] = br#"{"type":"user","sessionId":"session","agentId":"parent","uuid":"turn","timestamp":"2026-10-24T12:00:00Z","message":{"role":"user","content":"private prompt"}}"#;
    const NATIVE_WORKER_DECLARATION: &[u8] = br#"{"type":"assistant","sessionId":"session","agentId":"parent","uuid":"declaration","timestamp":"2026-10-24T12:00:01Z","message":{"role":"assistant","content":[{"type":"tool_use","name":"Agent","id":"toolu_agent1","input":{"prompt":"private launch"}}]}}"#;
    const NATIVE_WORKER_RESULT: &str = r#"{"type":"user","sessionId":"session","agentId":"parent","uuid":"completion","sourceToolAssistantUUID":"declaration","timestamp":"2026-10-24T12:00:02Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_agent1","content":"private result"}]},"toolUseResult":{"status":"completed","agentId":"child","content":"private evidence"}}"#;
    const NATIVE_WORKER_ASYNC_RESULT: &str = r#"{"type":"user","sessionId":"session","agentId":"parent","uuid":"launch","sourceToolAssistantUUID":"declaration","timestamp":"2026-10-24T12:00:02Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_agent1","content":"private result"}]},"toolUseResult":{"isAsync":true,"status":"async_launched","agentId":"child","description":"side quest","resolvedModel":"claude-sonnet","prompt":"private prompt","outputFile":"/tmp/claude/child-output","canReadOutputFile":true,"canContinueAgent":true}}"#;

    fn worker_prompt() -> Context {
        let header = header_identity(NATIVE_WORKER_PROMPT).unwrap();
        translate_line(NATIVE_WORKER_PROMPT, &header, "fixture", 0)
            .unwrap()
            .1
    }

    fn has_spawn(facts: &[Value]) -> bool {
        facts.iter().any(|fact| fact["kind"] == "worker_spawn")
    }

    #[test]
    fn worker_spawn_uses_exact_native_declaration_and_result_across_checkpoint() {
        let prompt = worker_prompt();
        let old = checkpoint_base(&prompt);
        assert!(!old.contains(worker_spawns::PREFIX));
        let (facts, context) =
            translate_line(NATIVE_WORKER_DECLARATION, &prompt, "fixture", 10).unwrap();
        assert!(!has_spawn(&facts));
        let saved = checkpoint(&context);
        assert!(saved.contains(worker_spawns::PREFIX));
        for private in ["private", "parent", "declaration", "toolu_agent1"] {
            assert!(!saved.contains(private));
        }
        let mut resumed = header_identity(NATIVE_WORKER_PROMPT).unwrap();
        restore(&mut resumed, &saved).unwrap();
        assert_eq!(checkpoint(&resumed), saved);
        let (facts, consumed) =
            translate_line(NATIVE_WORKER_RESULT.as_bytes(), &resumed, "fixture", 20).unwrap();
        let spawn = facts
            .iter()
            .find(|row| row["kind"] == "worker_spawn")
            .unwrap();
        assert_eq!(
            spawn["identity"],
            json!({
                "session_id":"session","worker_id":"parent","turn_id":digest("turn"),
                "operation_id":digest("toolu_agent1"),
            })
        );
        assert_eq!(spawn["payload"], json!({"child_worker_id":"child"}));
        assert!(!spawn.to_string().contains("private"));
        restore(&mut resumed, &checkpoint(&consumed)).unwrap();
        let repeated =
            translate_line(NATIVE_WORKER_RESULT.as_bytes(), &resumed, "fixture", 30).unwrap();
        assert!(!has_spawn(&repeated.0));
    }

    #[test]
    fn worker_launch_uses_exact_native_declaration_and_async_result() {
        let prompt = worker_prompt();
        let (_, context) =
            translate_line(NATIVE_WORKER_DECLARATION, &prompt, "fixture", 10).unwrap();
        let (facts, _) = translate_line(
            NATIVE_WORKER_ASYNC_RESULT.as_bytes(),
            &context,
            "fixture",
            20,
        )
        .unwrap();
        assert!(!has_spawn(&facts));
        let launch = facts
            .iter()
            .find(|row| row["kind"] == "worker_launch")
            .unwrap();
        assert!(
            launch["event_id"]
                .as_str()
                .unwrap()
                .ends_with(":worker-launch")
        );
        assert_eq!(
            launch["identity"],
            json!({
                "session_id":"session","worker_id":"parent","turn_id":digest("turn"),
                "operation_id":digest("toolu_agent1"),
            })
        );
        assert_eq!(launch["payload"], json!({"child_worker_id":"child"}));
        assert!(!launch.to_string().contains("private"));
        for (from, to) in [
            (r#""isAsync":true"#, r#""isAsync":false"#),
            (r#""isAsync":true,"#, ""),
            (r#""status":"async_launched""#, r#""status":"queued""#),
            (r#""agentId":"child","#, ""),
        ] {
            let raw = NATIVE_WORKER_ASYNC_RESULT.replace(from, to);
            assert_ne!(raw, NATIVE_WORKER_ASYNC_RESULT);
            let (_, fresh) =
                translate_line(NATIVE_WORKER_DECLARATION, &prompt, "fixture", 11).unwrap();
            let (facts, _) = translate_line(raw.as_bytes(), &fresh, "fixture", 20).unwrap();
            assert!(!has_spawn(&facts));
            assert!(!facts.iter().any(|row| row["kind"] == "worker_launch"));
        }
    }

    #[test]
    fn worker_spawn_unsupported_or_ambiguous_evidence_withholds_only_relationship() {
        let prompt = worker_prompt();
        let (_, context) =
            translate_line(NATIVE_WORKER_DECLARATION, &prompt, "fixture", 10).unwrap();
        for (from, to) in [
            (r#""sourceToolAssistantUUID":"declaration","#, ""),
            (
                r#""sourceToolAssistantUUID":"declaration""#,
                r#""sourceToolAssistantUUID":"different""#,
            ),
            (
                r#""sourceToolAssistantUUID":"declaration""#,
                r#""sourceToolAssistantUUID":"other","sourceToolAssistantUUID":"declaration""#,
            ),
            (
                r#""tool_use_id":"toolu_agent1""#,
                r#""tool_use_id":"other""#,
            ),
            (
                r#""tool_use_id":"toolu_agent1""#,
                r#""tool_use_id":"toolu_agent1","is_error":true"#,
            ),
            (r#""status":"completed""#, r#""status":"async_launched""#),
            (r#""agentId":"child""#, r#""agentId":"parent""#),
            (
                r#""agentId":"child""#,
                r#""agentId":"child","agentId":"other""#,
            ),
            (r#""agentId":"parent""#, r#""agentId":"other-parent""#),
            (r#""agentId":"child""#, r#""agentId":"not a valid id""#),
        ] {
            let raw = NATIVE_WORKER_RESULT.replace(from, to);
            assert_ne!(raw, NATIVE_WORKER_RESULT);
            let (facts, _) = translate_line(raw.as_bytes(), &context, "fixture", 20).unwrap();
            assert!(!has_spawn(&facts));
            assert!(facts.iter().any(|row| row["kind"] == "tool"));
        }
        let same_operation = translate_line(NATIVE_WORKER_DECLARATION, &context, "fixture", 11)
            .unwrap()
            .1;
        let unrelated = std::str::from_utf8(NATIVE_WORKER_DECLARATION)
            .unwrap()
            .replace(r#""Agent""#, r#""Explore""#);
        let unrelated_context = translate_line(unrelated.as_bytes(), &prompt, "fixture", 12)
            .unwrap()
            .1;
        let new_turn = std::str::from_utf8(NATIVE_WORKER_PROMPT)
            .unwrap()
            .replace(r#""uuid":"turn""#, r#""uuid":"new-turn""#);
        let renewed = translate_line(new_turn.as_bytes(), &context, "fixture", 13)
            .unwrap()
            .1;
        let other_worker = new_turn.replace(r#""agentId":"parent""#, r#""agentId":"other-parent""#);
        let other_worker = translate_line(other_worker.as_bytes(), &prompt, "fixture", 15)
            .unwrap()
            .1;
        let other_worker = translate_line(NATIVE_WORKER_DECLARATION, &other_worker, "fixture", 16)
            .unwrap()
            .1;
        let mut old = prompt.clone();
        restore(&mut old, &checkpoint_base(&prompt)).unwrap();
        let old = translate_line(NATIVE_WORKER_DECLARATION, &old, "fixture", 17)
            .unwrap()
            .1;
        let duplicate = std::str::from_utf8(NATIVE_WORKER_DECLARATION)
            .unwrap()
            .replace(r#"{"type":"tool_use","name":"Agent""#, r#"{"type":"tool_use","name":"Bash","id":"toolu_agent1"},{"type":"tool_use","name":"Agent""#);
        let duplicate = translate_line(duplicate.as_bytes(), &prompt, "fixture", 18)
            .unwrap()
            .1;
        let mut legacy = prompt.clone();
        legacy.use_legacy_admission();
        let legacy = translate_line(NATIVE_WORKER_DECLARATION, &legacy, "fixture", 14)
            .unwrap()
            .1;
        for scope in [
            prompt,
            same_operation,
            unrelated_context,
            renewed,
            other_worker,
            old,
            duplicate,
            legacy,
        ] {
            let (facts, _) =
                translate_line(NATIVE_WORKER_RESULT.as_bytes(), &scope, "fixture", 20).unwrap();
            assert!(!has_spawn(&facts));
        }
    }

    #[test]
    fn worker_spawn_checkpoint_overflow_withholds_turn_without_rearming() {
        let mut context = worker_prompt();
        for index in 1..=4 {
            let raw = std::str::from_utf8(NATIVE_WORKER_DECLARATION)
                .unwrap()
                .replace("toolu_agent1", &format!("toolu_agent{index}"));
            context = translate_line(raw.as_bytes(), &context, "fixture", 10 + index)
                .unwrap()
                .1;
        }
        let saved = checkpoint(&context);
        assert!(!saved.contains(worker_spawns::PREFIX));
        restore(&mut context, &saved).unwrap();
        let context = translate_line(NATIVE_WORKER_DECLARATION, &context, "fixture", 30)
            .unwrap()
            .1;
        let (facts, _) =
            translate_line(NATIVE_WORKER_RESULT.as_bytes(), &context, "fixture", 40).unwrap();
        assert!(!has_spawn(&facts));
    }

    #[test]
    fn qualified_mcp_names_require_exact_safe_boundaries() {
        assert_eq!(
            mcp_tool_labels("mcp__server.name__safe-tool"),
            Some(("server.name", "safe-tool"))
        );
        for name in [
            "mcp__bad path__tool",
            "mcp__server__/secret",
            "mcp__server__tool__extra",
            "mcp__server__",
            "mcp__",
            "Read",
        ] {
            assert_eq!(mcp_tool_labels(name), None);
        }
        assert!(mcp_tool_labels(&format!("mcp__{}__tool", "s".repeat(129))).is_none());
    }

    #[test]
    fn bounded_mcp_checkpoint_withholds_ambiguous_or_cross_worker_linkage() {
        let mut context = header_identity(br#"{"sessionId":"session"}"#).unwrap();
        context.turn_id = digest("active-turn");
        context.worker_id = "worker-one".into();
        context.last_usage_key = digest("message");
        context.last_usage = [Some(i64::MAX as u64); 4];
        let operation = digest("call");
        let server = "s".repeat(128);
        let tool = "t".repeat(128);
        context.remember_mcp(&operation, Some((&server, &tool)));
        let saved = checkpoint(&context);
        assert!(saved.len() + 261 <= agenturm_jsonl_source::MAX_CURSOR);

        let mut restored = header_identity(br#"{"sessionId":"session"}"#).unwrap();
        restore(&mut restored, &saved).unwrap();
        assert!(restored.mcp_labels(&operation).is_none());
        restored.worker_id = "worker-one".into();
        assert_eq!(
            restored.mcp_labels(&operation),
            Some((server.as_str(), tool.as_str()))
        );
        restored.remember_mcp(&operation, Some(("another", "tool")));
        assert!(restored.mcp_labels(&operation).is_none());
        let mut restored_again = restored.clone();
        restore(&mut restored_again, &checkpoint(&restored)).unwrap();
        assert!(restored_again.mcp_labels(&operation).is_none());

        let legacy = saved.split_once(':').unwrap().0;
        restore(&mut restored_again, legacy).unwrap();
        assert!(restored_again.mcp.is_empty());
        assert!(restore(&mut restored_again, &format!("{legacy}:")).is_err());
    }

    #[test]
    fn dense_result_rows_keep_the_preexisting_record_budget() {
        let mut context = header_identity(br#"{"sessionId":"session"}"#).unwrap();
        context.remember_mcp(&digest("operation"), Some(("server", "tool")));
        let results = vec![json!({"type":"tool_result","tool_use_id":"operation"}); 128];
        let row = json!({
            "type":"user","sessionId":"session","timestamp":"2026-10-24T12:00:00Z",
            "message":{"content":results},
        });
        let (facts, _) =
            translate_line(&serde_json::to_vec(&row).unwrap(), &context, "origin", 1).unwrap();
        assert_eq!(facts.len(), 256);
        assert_eq!(
            facts.iter().filter(|fact| fact["kind"] == "tool").count(),
            128
        );
    }

    #[test]
    fn tool_and_usage_payloads_never_copy_private_content() {
        let context = header_identity(
            br#"{"type":"user","sessionId":"session","timestamp":"2026-10-24T12:00:00Z"}"#,
        )
        .unwrap();
        let (facts, _) = translate_line(br#"{"type":"assistant","sessionId":"session","uuid":"a","timestamp":"2026-10-24T12:00:01Z","message":{"id":"msg_1","content":[{"type":"text","text":"private reply"},{"type":"tool_use","id":"call-1","name":"Bash","input":{"command":"private command"}}],"usage":{"input_tokens":3,"output_tokens":4,"cache_read_input_tokens":2,"cache_creation_input_tokens":1},"stop_reason":"tool_use"}}"#, &context, "origin", 42).unwrap();
        let serialized = serde_json::to_string(&facts).unwrap();
        assert!(!serialized.contains("private"));
        assert_eq!(facts[1]["payload"]["input_tokens"], 6);
        assert_eq!(facts[2]["payload"]["category"], "shell");
    }

    #[test]
    fn file_edit_summaries_report_counts_without_paths_or_content() {
        let mut context = header_identity(br#"{"sessionId":"session"}"#).unwrap();
        context.turn_id = digest("active-turn");
        let edit_row = |name: &str, input: Value| {
            json!({
                "type":"assistant","sessionId":"session","uuid":"assistant","agentId":"main",
                "timestamp":"2026-10-24T12:00:01Z",
                "message":{"content":[
                    {"type":"tool_use","id":"call-1","name":name,"input":input}
                ]}
            })
            .to_string()
            .into_bytes()
        };
        for (name, input, summary) in [
            (
                "Write",
                json!({"file_path":"fixture/created.txt","content":"private file content"}),
                json!({"added":1,"updated":0,"deleted":0,"moved":0}),
            ),
            (
                "write",
                json!({"file_path":"fixture/created.txt","content":"private file content"}),
                json!({"added":1,"updated":0,"deleted":0,"moved":0}),
            ),
            (
                "Edit",
                json!({"file_path":"fixture/lib.rs","old_string":"private old text","new_string":"private new text"}),
                json!({"added":0,"updated":1,"deleted":0,"moved":0}),
            ),
            (
                "MultiEdit",
                json!({"file_path":"fixture/lib.rs","edits":[
                    {"old_string":"private first old","new_string":"private first new"},
                    {"old_string":"private second old","new_string":"private second new"},
                    {"old_string":"private third old","new_string":"private third new"}
                ]}),
                json!({"added":0,"updated":3,"deleted":0,"moved":0}),
            ),
        ] {
            let (facts, _) =
                translate_line(&edit_row(name, input), &context, "origin", 42).unwrap();
            let edit = facts
                .iter()
                .find(|fact| fact["kind"] == "file_edit")
                .unwrap_or_else(|| panic!("{name} should report a file edit summary"));
            assert_eq!(edit["payload"], summary, "{name}");
            assert_eq!(edit["identity"]["turn_id"], digest("active-turn"));
            assert_eq!(edit["identity"]["operation_id"], digest("call-1"), "{name}");
            let tool = facts.iter().find(|fact| fact["kind"] == "tool").unwrap();
            assert_eq!(edit["identity"], tool["identity"], "{name}");
            assert_eq!(tool["payload"]["category"], "file", "{name}");
            let serialized = serde_json::to_string(&facts).unwrap();
            assert!(!serialized.contains("fixture/"), "{name}");
            assert!(!serialized.contains("private"), "{name}");
        }
    }

    #[test]
    fn malformed_file_edit_inputs_withhold_the_summary_without_failing_the_line() {
        let mut context = header_identity(br#"{"sessionId":"session"}"#).unwrap();
        context.turn_id = digest("active-turn");
        let edit_row = |input: Value| {
            json!({
                "type":"assistant","sessionId":"session","uuid":"assistant",
                "timestamp":"2026-10-24T12:00:01Z",
                "message":{"content":[
                    {"type":"tool_use","id":"call-1","name":"MultiEdit","input":input}
                ]}
            })
            .to_string()
            .into_bytes()
        };
        let empty_edits = json!({"file_path":"fixture/lib.rs","edits":[]});
        let oversized = json!({"file_path":"fixture/lib.rs",
            "edits":vec![json!({"old_string":"a","new_string":"b"}); 257]});
        for (name, input) in [
            ("missing input", json!(null)),
            ("scalar input", json!("private scalar")),
            ("missing file path", json!({"content":"private content"})),
            (
                "empty file path",
                json!({"file_path":"","content":"private content"}),
            ),
            ("non string file path", json!({"file_path":7})),
            ("empty edit list", empty_edits),
            ("oversized edit list", oversized),
        ] {
            let raw = if name == "missing input" {
                br#"{"type":"assistant","sessionId":"session","uuid":"assistant","timestamp":"2026-10-24T12:00:01Z","message":{"content":[{"type":"tool_use","id":"call-1","name":"MultiEdit"}]}}"#.to_vec()
            } else {
                edit_row(input)
            };
            let (facts, _) = translate_line(&raw, &context, "origin", 42)
                .unwrap_or_else(|_| panic!("{name} must not fail the line"));
            assert!(
                facts.iter().all(|fact| fact["kind"] != "file_edit"),
                "{name} must withhold the summary"
            );
            assert!(facts.iter().any(|fact| fact["kind"] == "tool"), "{name}");
        }
        // A shell tool is never a file edit, and no active turn withholds
        // every edit summary regardless of the input shape.
        for (name, raw) in [
            (
                "shell tool",
                br#"{"type":"assistant","sessionId":"session","uuid":"assistant","timestamp":"2026-10-24T12:00:01Z","message":{"content":[{"type":"tool_use","id":"call-1","name":"Bash","input":{"file_path":"fixture/not-an-edit.sh"}}]}}"#.to_vec(),
            ),
            (
                "read tool",
                br#"{"type":"assistant","sessionId":"session","uuid":"assistant","timestamp":"2026-10-24T12:00:01Z","message":{"content":[{"type":"tool_use","id":"call-1","name":"Read","input":{"file_path":"fixture/lib.rs"}}]}}"#.to_vec(),
            ),
            (
                "mcp tool",
                br#"{"type":"assistant","sessionId":"session","uuid":"assistant","timestamp":"2026-10-24T12:00:01Z","message":{"content":[{"type":"tool_use","id":"call-1","name":"mcp__server__edit","input":{"file_path":"fixture/lib.rs"}}]}}"#.to_vec(),
            ),
        ] {
            let (facts, _) = translate_line(&raw, &context, "origin", 42).unwrap();
            assert!(
                facts.iter().all(|fact| fact["kind"] != "file_edit"),
                "{name} must not report a file edit"
            );
        }
        let turnless = header_identity(br#"{"sessionId":"session"}"#).unwrap();
        assert!(turnless.turn_id.is_empty());
        let (facts, _) = translate_line(
            br#"{"type":"assistant","sessionId":"session","uuid":"assistant","timestamp":"2026-10-24T12:00:01Z","message":{"content":[{"type":"tool_use","id":"call-1","name":"Write","input":{"file_path":"fixture/created.txt","content":"private content"}}]}}"#,
            &turnless,
            "origin",
            42,
        )
        .unwrap();
        assert!(facts.iter().all(|fact| fact["kind"] != "file_edit"));
    }

    #[test]
    fn file_edit_requires_complete_input_shape_and_read_tools_never_report_edits() {
        let mut context = header_identity(br#"{"sessionId":"session"}"#).unwrap();
        context.turn_id = digest("active-turn");
        let tool_row = |name: &str, input: Value| -> Vec<u8> {
            json!({
                "type":"assistant","sessionId":"session","uuid":"assistant",
                "timestamp":"2026-10-24T12:00:01Z",
                "message":{"content":[{"type":"tool_use","id":"call-1","name":name,"input":input}]}
            })
            .to_string()
            .into_bytes()
        };
        // Recognized tools with incomplete shapes stay generic tool rows.
        for (name, input) in [
            ("Write", json!({"file_path":"fixture/a.txt"})),
            (
                "Edit",
                json!({"file_path":"fixture/a.rs","old_string":"old"}),
            ),
            (
                "MultiEdit",
                json!({"file_path":"fixture/a.rs","edits":[{"old_string":"old"}]}),
            ),
            ("Read", json!({"file_path":"fixture/a.rs"})),
            ("Glob", json!({"pattern":"src/**"})),
            (
                "Write",
                json!({"file_path":"bad\npath","content":"private"}),
            ),
        ] {
            let (facts, _) = translate_line(&tool_row(name, input), &context, "origin", 7).unwrap();
            assert!(
                facts.iter().all(|fact| fact["kind"] != "file_edit"),
                "{name} must not report an edit for incomplete or read-only input"
            );
            assert!(facts.iter().any(|fact| fact["kind"] == "tool"));
        }
        // Complete Write input still reports exactly the count-only summary.
        let (facts, _) = translate_line(
            &tool_row(
                "Write",
                json!({"file_path":"fixture/a.txt","content":"private content"}),
            ),
            &context,
            "origin",
            7,
        )
        .unwrap();
        let edit = facts
            .iter()
            .find(|fact| fact["kind"] == "file_edit")
            .unwrap();
        assert_eq!(
            edit["payload"],
            json!({"added":1,"updated":0,"deleted":0,"moved":0})
        );
        assert!(!serde_json::to_string(&facts).unwrap().contains("fixture/"));
    }

    #[test]
    fn tool_result_with_malformed_error_flag_refuses_before_ack() {
        let context = header_identity(br#"{"type":"user","sessionId":"session"}"#).unwrap();
        assert!(translate_line(br#"{"type":"user","sessionId":"session","timestamp":"2026-10-24T12:00:01Z","message":{"content":[{"type":"tool_result","tool_use_id":"call-1","is_error":"false","content":"private output"}]}}"#, &context, "origin", 42).is_err());
        let (succeeded, _) = translate_line(br#"{"type":"user","sessionId":"session","timestamp":"2026-10-24T12:00:01Z","message":{"content":[{"type":"tool_result","tool_use_id":"call-1","content":"private output"}]}}"#, &context, "origin", 42).unwrap();
        assert_eq!(succeeded[0]["payload"]["result"], "succeeded");
        let (failed, _) = translate_line(br#"{"type":"user","sessionId":"session","timestamp":"2026-10-24T12:00:01Z","message":{"content":[{"type":"tool_result","tool_use_id":"call-1","is_error":true,"content":"private output"}]}}"#, &context, "origin", 42).unwrap();
        assert_eq!(failed[0]["payload"]["result"], "failed");
    }

    #[test]
    fn shared_session_worker_does_not_infer_parentage_or_a_check_from_shell_text() {
        let context =
            header_identity(br#"{"type":"user","sessionId":"session","agentId":"worker"}"#)
                .unwrap();
        let (facts, _) = translate_line(
            br#"{"type":"user","sessionId":"session","agentId":"worker","isSidechain":true,"parentUuid":"another-message","uuid":"result","timestamp":"2026-10-24T12:00:01Z","message":{"content":[{"type":"tool_result","tool_use_id":"call-1","content":"private stdout reports success"}]},"toolUseResult":{"stdout":"private stdout reports success","stderr":"","interrupted":false,"noOutputExpected":false}}"#,
            &context,
            "origin",
            42,
        )
        .unwrap();
        assert_eq!(facts[0]["identity"]["session_id"], "session");
        assert_eq!(facts[0]["identity"]["worker_id"], "worker");
        assert!(
            facts
                .iter()
                .all(|fact| matches!(fact["kind"].as_str(), Some("tool" | "lifecycle")))
        );
        assert!(
            !serde_json::to_string(&facts)
                .unwrap()
                .contains("private stdout")
        );
    }

    #[test]
    fn checkpoint_persists_stream_maxima_and_rejects_malformed_state() {
        let mut context = header_identity(br#"{"type":"user","sessionId":"session"}"#).unwrap();
        context.turn_id = digest("turn");
        let first = json!({"input_tokens":3,"output_tokens":2});
        assert_eq!(
            usage(&first, &mut context, &digest("msg"))
                .unwrap()
                .unwrap()["input_tokens"],
            3
        );
        let saved = checkpoint(&context);
        assert!(saved.len() < 200);
        let mut restored = header_identity(br#"{"type":"user","sessionId":"session"}"#).unwrap();
        restore(&mut restored, &saved).unwrap();
        assert_eq!(restored.turn_id, context.turn_id);
        let lower = json!({"input_tokens":1,"output_tokens":1});
        let corrected = usage(&lower, &mut restored, &digest("msg"))
            .unwrap()
            .unwrap();
        assert_eq!(corrected["input_tokens"], 3);
        assert_eq!(corrected["output_tokens"], 2);
        assert!(restore(&mut restored, "c.bad").is_err());
    }

    #[test]
    fn max_tokens_is_terminal_and_unhandled_blocks_keep_coverage_visible() {
        let context = header_identity(br#"{"type":"user","sessionId":"session"}"#).unwrap();
        let (facts, _) = translate_line(
            br#"{"type":"assistant","sessionId":"session","uuid":"a","timestamp":"2026-10-24T12:00:01Z","message":{"content":[{"type":"thinking","thinking":"private"}],"stop_reason":"max_tokens"}}"#,
            &context, "origin", 42).unwrap();
        assert!(facts.iter().any(|fact| fact["kind"] == "lifecycle"
            && fact["payload"]["state"] == "failed"
            && fact["payload"]["reason_code"] == "claude_max_tokens"));
        assert_eq!(
            facts
                .iter()
                .filter(|fact| fact["kind"] == "diagnostic")
                .count(),
            1
        );
        assert!(!serde_json::to_string(&facts).unwrap().contains("private"));
    }
}
