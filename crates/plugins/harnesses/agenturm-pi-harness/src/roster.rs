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
    use agenturm_roster_api::LabelRead;
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn read(transcript: &str) -> Option<SessionLabel> {
        let directory = std::env::temp_dir().join(format!(
            "agenturm-pi-roster-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                fs::remove_dir_all(&self.0).unwrap();
            }
        }
        let scratch = Scratch(directory);
        let path = scratch.0.join("session.jsonl");
        fs::write(&path, transcript).unwrap();
        let stamp = fs::metadata(&path).unwrap();
        let header = transcript.split_inclusive('\n').next().unwrap();
        let hex = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
        let cursor = format!(
            "v2:{}:{}:{}:{}:{}:{}:",
            stamp.dev(),
            stamp.ino(),
            transcript.len(),
            hex(transcript.as_bytes()),
            hex(header.as_bytes()),
            hex(b"fixture"),
        );
        let owners = BTreeMap::from([("owner".to_owned(), None)]);
        let mut file = fs::File::open(&path).unwrap();
        let mut budget = u64::MAX;
        (SESSION_LABELS.read)(LabelRead {
            path: &path,
            file: &mut file,
            cursor: &cursor,
            owners: &owners,
            byte_budget: &mut budget,
        })
        .remove("owner")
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
        TEST_INFER.set(true);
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
        TEST_INFER.set(false);
    }
}
