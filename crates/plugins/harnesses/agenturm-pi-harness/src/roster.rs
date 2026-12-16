use agenturm_jsonl_source::cursor_proof;
use agenturm_roster_api::{LabelRead, Reader, SessionLabel};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::MetadataExt;

pub const SESSION_LABELS: Reader = Reader {
    format: "pi-session-info/1",
    default_plugin: "example.rust-pi-harness",
    read: |request| read(request).into_iter().collect(),
    companions_current: None,
};

const MAX_HEADER: usize = 64 * 1024;
const MAX_RECORD: usize = 1024 * 1024;
const MAX_PREFIX: u64 = 16 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    #[serde(default, deserialize_with = "present_id")]
    session_id: Option<String>,
    #[serde(default, deserialize_with = "present_id")]
    agent_id: Option<String>,
    cwd: Option<String>,
}

#[derive(Deserialize)]
struct EntryKind {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct MessageEntry {
    message: Message,
}

#[derive(Deserialize)]
struct Message {
    role: String,
    content: serde_json::Value,
}

/// A bounded, single-line fallback title read from the first user request.
/// Only used when the session has no explicit native name.
fn inferred_title(content: &serde_json::Value) -> Option<String> {
    let text = match content {
        serde_json::Value::String(text) => text.as_str(),
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .find_map(|block| block.get("text").and_then(serde_json::Value::as_str))?,
        _ => return None,
    };
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && line.chars().any(char::is_alphanumeric))?;
    if line.starts_with('<') && line.contains('>') {
        return None;
    }
    let mut title = String::new();
    for character in line.chars().take(80) {
        title.push(if character.is_control() {
            ' '
        } else {
            character
        });
    }
    let mut title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    while title.ends_with(['?', '.', '!', ' ']) {
        title.pop();
    }
    for prefix in [
        "are there ",
        "is there ",
        "can you ",
        "could you ",
        "would you ",
        "please ",
        "where are we with ",
        "how do i ",
        "how do we ",
        "help me ",
    ] {
        if title.to_ascii_lowercase().starts_with(prefix) && title.len() > prefix.len() {
            title = title[prefix.len()..].trim_start().to_owned();
            break;
        }
    }
    let mut characters = title.chars();
    if let Some(first) = characters.next() {
        title = first.to_uppercase().collect::<String>() + characters.as_str();
    }
    (!title.is_empty()).then_some(title)
}

fn inference_enabled() -> bool {
    #[cfg(test)]
    if TEST_INFER.with(std::cell::Cell::get) {
        return true;
    }
    std::env::var_os("AGENTURM_INFER_TASK_NAMES").is_some_and(|value| value == "1")
}

#[cfg(test)]
thread_local! {
    static TEST_INFER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionInfo {
    #[serde(default, deserialize_with = "present_id")]
    session_id: Option<String>,
    #[serde(default, deserialize_with = "present_id")]
    agent_id: Option<String>,
    name: Option<String>,
}

fn present_id<'de, D: serde::Deserializer<'de>>(field: D) -> Result<Option<String>, D::Error> {
    String::deserialize(field).map(Some)
}

fn line(input: &mut impl BufRead, buf: &mut Vec<u8>, max: usize) -> Option<usize> {
    buf.clear();
    let n = input.take((max + 1) as u64).read_until(b'\n', buf).ok()?;
    (n <= max && (n == 0 || buf.last() == Some(&b'\n'))).then_some(n)
}

fn read(request: LabelRead<'_>) -> Option<(String, SessionLabel)> {
    let proof = cursor_proof(request.cursor).ok()??;
    let stamp = request.file.metadata().ok()?;
    if proof.version != 2
        || (proof.device, proof.inode) != (stamp.dev(), stamp.ino())
        || proof.offset == 0
        || proof.offset > stamp.len()
    {
        return None;
    }
    let mut input = BufReader::new(request.file.take(proof.offset));
    let mut buf = Vec::new();
    let header_bytes = line(&mut input, &mut buf, MAX_HEADER)? as u64;
    if format!("{:x}", Sha256::digest(&buf)) != proof.header_digest {
        return None;
    }
    let header: Header = serde_json::from_slice(&buf).ok()?;
    let session = header.session_id.unwrap_or(header.id);
    let worker = header.agent_id.filter(|s| !s.is_empty());
    if header.kind != "session" || request.owners.get(&session) != Some(&worker) {
        return None;
    }

    let mut label = SessionLabel {
        workspace: header.cwd,
        updated_at_unix_ns: stamp
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok()),
        ..Default::default()
    };
    let rest = proof.offset.checked_sub(header_bytes)?;
    if rest > MAX_PREFIX || rest > *request.byte_budget {
        label.partial_title = true;
        return Some((session, label)); // cwd is independently authenticated by the header.
    }
    *request.byte_budget -= rest;
    let mut hash = Sha256::new();
    hash.update(&buf);
    let mut bytes = header_bytes;
    // Native sessions without an explicit name can opt in to a bounded label
    // from the first request. Off by default: prompt text must not enter an
    // always-visible roster without the operator's explicit choice.
    let infer = inference_enabled();
    let mut inferred = None;
    while bytes < proof.offset {
        let Some(n) = line(&mut input, &mut buf, MAX_RECORD).filter(|n| *n > 0) else {
            label.title = None;
            label.partial_title = true;
            return Some((session, label));
        };
        bytes += n as u64;
        hash.update(&buf);
        match serde_json::from_slice::<EntryKind>(&buf)
            .ok()?
            .kind
            .as_str()
        {
            "session" => return None, // never carry a name into another session
            "session_info" => {
                let row: SessionInfo = serde_json::from_slice(&buf).ok()?;
                if row.session_id.as_deref().is_none_or(|s| s == session)
                    && row
                        .agent_id
                        .as_deref()
                        .is_none_or(|a| Some(a) == worker.as_deref())
                {
                    label.title = row.name; // later renames and clears supersede the previous name
                }
            }
            "message" if infer && inferred.is_none() => {
                if let Ok(row) = serde_json::from_slice::<MessageEntry>(&buf)
                    && row.message.role == "user"
                {
                    inferred = inferred_title(&row.message.content);
                }
            }
            _ => {} // ignore all unrelated fields, including assistant/tool bodies
        }
    }
    if bytes != proof.offset || format!("{:x}", hash.finalize()) != proof.digest {
        return None;
    }
    // An explicit native name always wins. Otherwise use the first request as
    // a bounded display label; it is local prompt text, never copied elsewhere.
    if label.title.is_none() {
        label.title = inferred;
    }
    Some((session, label))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_roster_api::{LabelRead, Labels};
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "agenturm-pi-roster-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct Inference;

    impl Inference {
        fn enable() -> Self {
            TEST_INFER.set(true);
            Self
        }
    }

    impl Drop for Inference {
        fn drop(&mut self) {
            TEST_INFER.set(false);
        }
    }

    fn hex(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn cursor_for(path: &Path, prefix: &[u8]) -> String {
        let stamp = fs::metadata(path).unwrap();
        let header = prefix
            .split_inclusive(|byte| *byte == b'\n')
            .next()
            .unwrap_or(prefix);
        format!(
            "v2:{}:{}:{}:{}:{}:{}:",
            stamp.dev(),
            stamp.ino(),
            prefix.len(),
            hex(prefix),
            hex(header),
            hex(b"fixture"),
        )
    }

    fn labels(
        path: &Path,
        cursor: &str,
        owners: &BTreeMap<String, Option<String>>,
        mut budget: u64,
    ) -> Labels {
        let mut file = fs::File::open(path).unwrap();
        (SESSION_LABELS.read)(LabelRead {
            path,
            file: &mut file,
            cursor,
            owners,
            byte_budget: &mut budget,
        })
    }

    fn owner(worker: Option<&str>) -> BTreeMap<String, Option<String>> {
        BTreeMap::from([("owner".to_owned(), worker.map(str::to_owned))])
    }

    fn read(transcript: &str) -> Option<SessionLabel> {
        let scratch = Scratch::new();
        let path = scratch.0.join("session.jsonl");
        fs::write(&path, transcript).unwrap();
        let cursor = cursor_for(&path, transcript.as_bytes());
        labels(&path, &cursor, &owner(None), u64::MAX).remove("owner")
    }

    #[test]
    fn first_user_request_names_an_unnamed_session_and_explicit_names_win() {
        let header = concat!(
            r#"{"type":"session","id":"owner","cwd":"/work/agenturm"}"#,
            "\n",
        );
        let prompt = concat!(
            r#"{"type":"message","message":{"role":"system","content":""}}"#,
            "\n",
            r#"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"Fix sparse trace navigation\nwithout scanning all history"}]}}"#,
            "\n",
            r#"{"type":"message","message":{"role":"assistant","content":[]}}"#,
            "\n",
        );
        // Prompt-derived names are opt-in so the default roster stays metadata-only.
        assert!(read(&format!("{header}{prompt}")).unwrap().title.is_none());
        let _inference = Inference::enable();
        let inferred = read(&format!("{header}{prompt}")).unwrap();
        assert_eq!(
            inferred.title.as_deref(),
            Some("Fix sparse trace navigation")
        );
        let question = read(&format!(
            "{header}{}",
            concat!(
                r#"{"type":"message","message":{"role":"user","content":"are there uncommitted changes in main ?"}}"#,
                "\n",
            )
        ))
        .unwrap();
        assert_eq!(
            question.title.as_deref(),
            Some("Uncommitted changes in main")
        );

        let named = read(&format!(
            "{header}{prompt}{}",
            concat!(
                r#"{"type":"session_info","sessionId":"owner","name":"Explicit native name"}"#,
                "\n",
            )
        ))
        .unwrap();
        assert_eq!(named.title.as_deref(), Some("Explicit native name"));
    }

    #[test]
    fn committed_rename_unicode_cwd_and_exact_scope_are_returned() {
        let scratch = Scratch::new();
        let path = scratch.0.join("session.jsonl");
        let workspace = "/work/draft review – ünïcode";
        let transcript = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            json!({
                "type": "session", "id": "header-id", "sessionId": "owner",
                "agentId": "worker", "cwd": workspace,
            }),
            json!({
                "type": "session_info", "sessionId": "other",
                "name": "Other session must be ignored",
            }),
            json!({
                "type": "session_info", "agentId": "sibling",
                "name": "Sibling worker must be ignored",
            }),
            json!({"type": "session_info", "name": "Old label"}),
            json!({
                "type": "session_info", "sessionId": "owner", "agentId": "worker",
                "name": "Pi rename – 日本語 🚀",
            }),
        );
        fs::write(&path, &transcript).unwrap();
        let cursor = cursor_for(&path, transcript.as_bytes());
        let exact = labels(&path, &cursor, &owner(Some("worker")), u64::MAX);
        assert_eq!(exact.len(), 1);
        let label = &exact["owner"];
        assert_eq!(label.title.as_deref(), Some("Pi rename – 日本語 🚀"));
        assert_eq!(label.workspace.as_deref(), Some(workspace));
        assert!(!label.partial_title);
        assert!(labels(&path, &cursor, &owner(None), u64::MAX).is_empty());
        assert!(labels(&path, &cursor, &owner(Some("sibling")), u64::MAX).is_empty());
        assert!(
            labels(
                &path,
                &cursor,
                &BTreeMap::from([("header-id".to_owned(), Some("worker".to_owned()))]),
                u64::MAX,
            )
            .is_empty()
        );
    }

    #[test]
    fn header_id_cwd_clear_and_cross_session_records_are_bounded() {
        let scratch = Scratch::new();
        let path = scratch.0.join("session.jsonl");
        let header = format!("{}\n", json!({"type": "session", "id": "plain-id"}));
        let transcript = format!(
            "{header}{}\n{}\n",
            json!({"type": "session_info", "name": "Header id title"}),
            json!({"type": "session_info", "name": null}),
        );
        fs::write(&path, &transcript).unwrap();
        let cursor = cursor_for(&path, transcript.as_bytes());
        let owners = BTreeMap::from([("plain-id".to_owned(), None)]);
        let cleared = labels(&path, &cursor, &owners, u64::MAX);
        assert_eq!(cleared.len(), 1);
        assert_eq!(cleared["plain-id"].title, None);
        assert_eq!(cleared["plain-id"].workspace, None);
        assert!(!cleared["plain-id"].partial_title);

        let titled = format!(
            "{header}{}\n",
            json!({"type": "session_info", "name": "Header id title"}),
        );
        fs::write(&path, &titled).unwrap();
        let titled_cursor = cursor_for(&path, titled.as_bytes());
        let label = &labels(&path, &titled_cursor, &owners, u64::MAX)["plain-id"];
        assert_eq!(label.title.as_deref(), Some("Header id title"));
        assert_eq!(label.workspace, None);

        let wrong_kind = format!(
            "{}\n{}\n",
            json!({"type": "not-session", "id": "plain-id"}),
            json!({"type": "session_info", "name": "Must not label"}),
        );
        fs::write(&path, &wrong_kind).unwrap();
        let wrong_cursor = cursor_for(&path, wrong_kind.as_bytes());
        assert!(labels(&path, &wrong_cursor, &owners, u64::MAX).is_empty());

        let second_session = format!(
            "{header}{}\n{}\n",
            json!({"type": "session_info", "name": "First session name"}),
            json!({"type": "session", "id": "other"}),
        );
        fs::write(&path, &second_session).unwrap();
        let second_cursor = cursor_for(&path, second_session.as_bytes());
        assert!(labels(&path, &second_cursor, &owners, u64::MAX).is_empty());
    }

    #[test]
    fn appended_rename_does_not_change_an_older_valid_prefix() {
        let scratch = Scratch::new();
        let path = scratch.0.join("session.jsonl");
        let header = format!(
            "{}\n",
            json!({
                "type": "session", "id": "owner", "agentId": "worker", "cwd": "/work/pi",
            }),
        );
        let committed = format!(
            "{header}{}\n",
            json!({
                "type": "session_info", "sessionId": "owner", "agentId": "worker",
                "name": "Committed old name",
            }),
        );
        fs::write(&path, &committed).unwrap();
        let old_cursor = cursor_for(&path, committed.as_bytes());
        let extended = format!(
            "{committed}{}\n",
            json!({
                "type": "session_info", "sessionId": "owner", "agentId": "worker",
                "name": "Appended uncommitted rename",
            }),
        );
        fs::write(&path, &extended).unwrap();
        let owners = owner(Some("worker"));
        let prefix = labels(&path, &old_cursor, &owners, u64::MAX);
        assert_eq!(prefix.len(), 1);
        assert_eq!(prefix["owner"].title.as_deref(), Some("Committed old name"));
        assert!(!prefix["owner"].partial_title);
        let new_cursor = cursor_for(&path, extended.as_bytes());
        let full = labels(&path, &new_cursor, &owners, u64::MAX);
        assert_eq!(
            full["owner"].title.as_deref(),
            Some("Appended uncommitted rename")
        );
    }

    #[test]
    fn same_length_edit_and_truncated_final_record_cannot_supply_a_label() {
        let scratch = Scratch::new();
        let path = scratch.0.join("session.jsonl");
        let header = format!(
            "{}\n",
            json!({"type": "session", "id": "owner", "cwd": "/work/pi"}),
        );
        let committed = format!(
            "{header}{}\n",
            json!({"type": "session_info", "name": "Alpha name"}),
        );
        fs::write(&path, &committed).unwrap();
        let cursor = cursor_for(&path, committed.as_bytes());
        assert_eq!(
            labels(&path, &cursor, &owner(None), u64::MAX)["owner"]
                .title
                .as_deref(),
            Some("Alpha name")
        );
        let edited = committed.replace("Alpha name", "Bravo name");
        assert_eq!(edited.len(), committed.len());
        fs::write(&path, &edited).unwrap();
        assert!(labels(&path, &cursor, &owner(None), u64::MAX).is_empty());

        let truncated = format!(
            "{header}{}\n{}",
            json!({"type": "session_info", "name": "Earlier valid"}),
            r#"{"type":"session_info","name":"Trunc"#,
        );
        fs::write(&path, &truncated).unwrap();
        let truncated_cursor = cursor_for(&path, truncated.as_bytes());
        let bounded = labels(&path, &truncated_cursor, &owner(None), u64::MAX);
        let label = &bounded["owner"];
        assert_eq!(label.title, None);
        assert!(label.partial_title);
        assert_eq!(label.workspace.as_deref(), Some("/work/pi"));
    }

    #[test]
    fn cursor_identity_proofs_are_required() {
        let scratch = Scratch::new();
        let path = scratch.0.join("session.jsonl");
        let header = format!(
            "{}\n",
            json!({
                "type": "session", "id": "header-id", "sessionId": "owner",
                "agentId": "worker", "cwd": "/work/pi",
            }),
        );
        let transcript = format!(
            "{header}{}\n",
            json!({
                "type": "session_info", "sessionId": "owner", "agentId": "worker",
                "name": "Exact worker title",
            }),
        );
        fs::write(&path, &transcript).unwrap();
        let cursor = cursor_for(&path, transcript.as_bytes());
        let owners = owner(Some("worker"));
        assert_eq!(
            labels(&path, &cursor, &owners, u64::MAX)["owner"]
                .title
                .as_deref(),
            Some("Exact worker title")
        );
        assert!(labels(&path, "", &owners, u64::MAX).is_empty());
        assert!(labels(&path, "v2:not-a-cursor", &owners, u64::MAX).is_empty());

        let stamp = fs::metadata(&path).unwrap();
        let digest = hex(transcript.as_bytes());
        let header_digest = hex(header.as_bytes());
        let generation = hex(b"fixture");
        for forged in [
            format!(
                "v2:{}:{}:0:{digest}:{header_digest}:{generation}:",
                stamp.dev(),
                stamp.ino(),
            ),
            format!(
                "v2:{}:{}:{}:{digest}:{header_digest}:{generation}:",
                stamp.dev(),
                stamp.ino(),
                transcript.len() + 1,
            ),
            format!(
                "v2:{}:{}:{}:{digest}:{header_digest}:{generation}:",
                stamp.dev() + 1,
                stamp.ino(),
                transcript.len(),
            ),
            format!(
                "v2:{}:{}:{}:{digest}:{}:{generation}:",
                stamp.dev(),
                stamp.ino(),
                transcript.len(),
                hex(b"wrong header"),
            ),
            format!(
                "v2:{}:{}:{}:{}:{header_digest}:{generation}:",
                stamp.dev(),
                stamp.ino(),
                transcript.len(),
                hex(b"wrong full prefix"),
            ),
        ] {
            assert!(
                labels(&path, &forged, &owners, u64::MAX).is_empty(),
                "forged cursor must be refused: {forged}"
            );
        }
    }

    #[test]
    fn header_record_prefix_and_shared_budget_caps_hold() {
        let scratch = Scratch::new();
        let path = scratch.0.join("session.jsonl");
        let header = format!(
            "{}\n",
            json!({"type": "session", "id": "owner", "cwd": "/work/pi"}),
        );

        let oversized_header = format!(
            "{}\n",
            json!({
                "type": "session", "id": "owner", "cwd": "/work/pi",
                "padding": "x".repeat(MAX_HEADER),
            }),
        );
        fs::write(&path, &oversized_header).unwrap();
        let cursor = cursor_for(&path, oversized_header.as_bytes());
        assert!(labels(&path, &cursor, &owner(None), u64::MAX).is_empty());

        let oversized_record = format!(
            "{header}{}\n{}\n",
            json!({"type": "session_info", "name": "Before oversized"}),
            json!({"type": "note", "padding": "x".repeat(MAX_RECORD)}),
        );
        fs::write(&path, &oversized_record).unwrap();
        let cursor = cursor_for(&path, oversized_record.as_bytes());
        let bounded = labels(&path, &cursor, &owner(None), u64::MAX);
        assert_eq!(bounded["owner"].title, None);
        assert!(bounded["owner"].partial_title);
        assert_eq!(bounded["owner"].workspace.as_deref(), Some("/work/pi"));

        let small = format!(
            "{header}{}\n",
            json!({"type": "session_info", "name": "Budgeted title"}),
        );
        fs::write(&path, &small).unwrap();
        let cursor = cursor_for(&path, small.as_bytes());
        let rest = (small.len() - header.len()) as u64;
        let exact = labels(&path, &cursor, &owner(None), rest);
        assert_eq!(exact["owner"].title.as_deref(), Some("Budgeted title"));
        assert!(!exact["owner"].partial_title);
        let cut = labels(&path, &cursor, &owner(None), rest - 1);
        assert_eq!(cut["owner"].title, None);
        assert!(cut["owner"].partial_title);
        assert_eq!(cut["owner"].workspace.as_deref(), Some("/work/pi"));

        let mut beyond_prefix = header.clone();
        beyond_prefix
            .push_str(&json!({"type": "session_info", "name": "Beyond prefix"}).to_string());
        beyond_prefix.push('\n');
        let filler = format!(
            "{}\n",
            json!({"type": "note", "padding": "x".repeat(64 * 1024)})
        );
        while beyond_prefix.len() as u64 <= MAX_PREFIX {
            beyond_prefix.push_str(&filler);
        }
        fs::write(&path, &beyond_prefix).unwrap();
        let cursor = cursor_for(&path, beyond_prefix.as_bytes());
        let bounded = labels(&path, &cursor, &owner(None), u64::MAX);
        assert_eq!(bounded["owner"].title, None);
        assert!(bounded["owner"].partial_title);
        assert_eq!(bounded["owner"].workspace.as_deref(), Some("/work/pi"));
    }

    #[test]
    fn inference_stays_opt_in_and_never_promotes_assistant_or_tool_content() {
        let header = format!(
            "{}\n",
            json!({"type": "session", "id": "owner", "cwd": "/work/pi"}),
        );
        let conversation = format!(
            "{header}{}\n{}\n{}\n",
            json!({"type": "message", "message": {"role": "user", "content": "Fix sparse trace navigation\nwithout scanning"}}),
            json!({"type": "message", "message": {"role": "assistant", "content": "Assistant title must not appear"}}),
            json!({"type": "message", "message": {"role": "toolResult", "content": "Tool result must not appear"}}),
        );
        assert!(read(&conversation).unwrap().title.is_none());
        let _inference = Inference::enable();
        assert_eq!(
            read(&conversation).unwrap().title.as_deref(),
            Some("Fix sparse trace navigation")
        );
        let assistant_or_tool_only = format!(
            "{header}{}\n{}\n",
            json!({"type": "message", "message": {"role": "assistant", "content": "Assistant title must not appear"}}),
            json!({"type": "message", "message": {"role": "tool", "content": "Tool output must not appear"}}),
        );
        assert!(read(&assistant_or_tool_only).unwrap().title.is_none());
    }
}
