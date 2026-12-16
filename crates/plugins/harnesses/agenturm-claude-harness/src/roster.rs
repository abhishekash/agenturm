//! Bounded native display metadata for the registered Claude Code harness.
//!
//! The standard `SESSION_ROSTER` reader projects only explicit, verified
//! native metadata into `SessionLabel`. Richer native metadata (the agent
//! name and the opt-in first-request fallback) is exposed separately through
//! `project_session`, never folded into the standard title field.

#![forbid(unsafe_code)]

use agenturm_jsonl_source::cursor_proof;
use agenturm_roster_api::{LabelRead, Labels, Reader, Registration, SessionLabel};
use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{File, Metadata};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};
use unicode_segmentation::UnicodeSegmentation;

/// Packaged roster format identifier for Claude Code main transcripts.
pub const ROSTER_FORMAT: &str = "claude-transcript/1";
const PLUGIN_ID: &str = "example.rust-claude-harness";

const MAX_RECORD_BYTES: usize = 1024 * 1024;
const MAX_CLAUDE_PRELUDE_BYTES: usize = 64 * 1024;
const MAX_CLAUDE_PREFIX: u64 = 16 * 1024 * 1024;

/// Explicit verified labels for the registered roster contract.
pub const SESSION_LABELS: Reader = Reader {
    format: ROSTER_FORMAT,
    default_plugin: PLUGIN_ID,
    read: projected_labels,
    companions_current: None,
};

/// Compatible provider registration (no admitted-owner attestation or
/// companion-file revalidation is required for a committed JSONL transcript).
pub const SESSION_ROSTER: Registration = Registration {
    reader: SESSION_LABELS,
    witnessed: None,
};

/// Harness-owned typed projection for Claude Code native metadata.
///
/// `label` carries only explicit, verified metadata (a user `custom-title`
/// override, an explicit `ai-title`, a validated `cwd`, partial coverage and
/// the file clock). `agent_name` is the native `agent-name` record and
/// `inferred_title` is populated only when `AGENTURM_INFER_TASK_NAMES=1`.
/// Neither extra field is ever copied into `label`.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct ClaudeSessionProjection {
    pub label: SessionLabel,
    pub agent_name: Option<String>,
    pub inferred_title: Option<String>,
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

/// Project one committed Claude Code transcript into the harness-owned typed
/// projection. The returned map contains at most the verified session owner.
pub fn project_session(request: LabelRead<'_>) -> BTreeMap<String, ClaudeSessionProjection> {
    read(request).map_or_else(BTreeMap::new, |(session, projection)| {
        BTreeMap::from([(session, projection)])
    })
}

fn projected_labels(request: LabelRead<'_>) -> Labels {
    read(request).map_or_else(Labels::new, |(session, projection)| {
        BTreeMap::from([(session, projection.label)])
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeRow {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "present_identifier")]
    session_id: Option<String>,
    #[serde(default, deserialize_with = "present_identifier")]
    agent_id: Option<String>,
    custom_title: Option<String>,
    ai_title: Option<String>,
    agent_name: Option<String>,
    cwd: Option<String>,
    message: Option<ClaudeMessage>,
}

#[derive(Deserialize)]
struct ClaudeMessage {
    role: Option<String>,
    content: Option<serde_json::Value>,
}

/// The two explicit titles Claude Code records for one session. A rename
/// (`custom-title`) is explicit operator intent and outlives later
/// `ai-title` updates, so resolve it first regardless of file order.
#[derive(Default)]
struct ClaudeTitles {
    custom: Option<String>,
    ai: Option<String>,
}

impl ClaudeTitles {
    fn resolve(self) -> Option<String> {
        self.custom.or(self.ai)
    }
}

fn present_identifier<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeFileHistoryPrelude {
    message_id: String,
    snapshot: ClaudeFileHistorySnapshot,
    is_snapshot_update: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeFileHistorySnapshot {
    message_id: String,
    #[serde(rename = "trackedFileBackups")]
    _backups: BTreeMap<String, IgnoredAny>,
}

fn claude_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

fn next_line(reader: &mut impl BufRead, line: &mut Vec<u8>, limit: usize) -> Option<usize> {
    line.clear();
    let count = reader
        .take((limit + 1) as u64)
        .read_until(b'\n', line)
        .ok()?;
    (count <= limit && (count == 0 || line.last() == Some(&b'\n'))).then_some(count)
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn modified_ns(metadata: &Metadata) -> Option<u64> {
    metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok())
}

fn same_stamp(file: &File, expected: &Metadata) -> bool {
    file.metadata().is_ok_and(|actual| {
        actual.dev() == expected.dev()
            && actual.ino() == expected.ino()
            && actual.len() == expected.len()
            && (actual.mtime(), actual.mtime_nsec()) == (expected.mtime(), expected.mtime_nsec())
            && (actual.ctime(), actual.ctime_nsec()) == (expected.ctime(), expected.ctime_nsec())
    })
}

fn label(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    if value.is_empty() || !safe_display(value) {
        return None;
    }
    const LIMIT: usize = 256;
    if value.len() <= LIMIT {
        return Some(value.to_owned());
    }
    let end = value
        .grapheme_indices(true)
        .map(|(offset, grapheme)| offset + grapheme.len())
        .take_while(|end| *end <= LIMIT - '…'.len_utf8())
        .last()?;
    Some(format!("{}…", &value[..end]))
}

fn safe_display(value: &str) -> bool {
    !value.chars().any(|c| c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

fn workspace(value: Option<&str>) -> Option<String> {
    let value = value?;
    let path = Path::new(value);
    if value.len() > 1024
        || !path.is_absolute()
        || path.components().any(|part| part == Component::ParentDir)
        || !safe_display(value)
    {
        return None;
    }
    Some(value.to_owned())
}

/// A bounded, single-line local label from the first real user request.
/// Only used by the separately marked opt-in projection path.
fn inferred_prompt_title(content: &serde_json::Value) -> Option<String> {
    let text = match content {
        serde_json::Value::String(text) => text.as_str(),
        serde_json::Value::Array(blocks) => blocks.iter().find_map(|block| {
            let block_type = block.get("type").and_then(serde_json::Value::as_str);
            (block_type.is_none_or(|kind| kind == "text" || kind == "input_text"))
                .then(|| block.get("text").and_then(serde_json::Value::as_str))
                .flatten()
                .filter(|text| !text.trim_start().starts_with('<'))
                .filter(|text| !text.trim_start().starts_with("# AGENTS"))
        })?,
        _ => return None,
    };
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && line.chars().any(char::is_alphanumeric))?;
    if line.starts_with('<') || line.starts_with("# AGENTS") {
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

fn read(request: LabelRead<'_>) -> Option<(String, ClaudeSessionProjection)> {
    let LabelRead {
        path: _,
        file,
        cursor,
        owners,
        byte_budget,
    } = request;
    let proof = cursor_proof(cursor).ok()??;
    let stamp = file.metadata().ok()?;
    if proof.version != 2
        || proof.device != stamp.dev()
        || proof.inode != stamp.ino()
        || proof.offset == 0
        || proof.offset > stamp.len()
    {
        return None;
    }
    let updated_at_unix_ns = modified_ns(&stamp);
    let result = read_committed(file, &proof, owners, byte_budget, updated_at_unix_ns)?;
    same_stamp(file, &stamp).then_some(result)
}

fn read_committed(
    file: &mut File,
    proof: &agenturm_jsonl_source::CursorProof,
    owners: &BTreeMap<String, Option<String>>,
    byte_budget: &mut u64,
    updated_at_unix_ns: Option<u64>,
) -> Option<(String, ClaudeSessionProjection)> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut reader = BufReader::new((&mut *file).take(proof.offset));
    let mut line = Vec::new();
    let length = next_line(&mut reader, &mut line, MAX_RECORD_BYTES)?;
    if length == 0 || hash(&line) != proof.header_digest {
        return None;
    }
    let mut first = serde_json::from_slice::<ClaudeRow>(&line).ok()?;
    let from_prelude = first.session_id.is_none();
    let within_budget = proof.offset <= MAX_CLAUDE_PREFIX && proof.offset <= *byte_budget;
    let mut digest = Sha256::new();
    digest.update(&line);
    let mut count = length as u64;
    if from_prelude {
        if !within_budget
            || length > MAX_CLAUDE_PRELUDE_BYTES
            || first.kind.as_deref() != Some("file-history-snapshot")
            || first.agent_id.is_some()
        {
            return None;
        }
        let prelude: ClaudeFileHistoryPrelude = serde_json::from_slice(&line).ok()?;
        if prelude.is_snapshot_update
            || !claude_identifier(&prelude.message_id)
            || prelude.message_id != prelude.snapshot.message_id
        {
            return None;
        }
        let next = next_line(&mut reader, &mut line, MAX_RECORD_BYTES)?;
        if next == 0 {
            return None;
        }
        first = serde_json::from_slice(&line).ok()?;
        if first.kind.as_deref() != Some("user")
            || !first.session_id.as_deref().is_some_and(claude_identifier)
            || first
                .agent_id
                .as_deref()
                .is_some_and(|id| !claude_identifier(id))
        {
            return None;
        }
        digest.update(&line);
        count += next as u64;
    }
    let session = first.session_id.as_ref()?.clone();
    if !claude_identifier(&session) {
        return None;
    }
    let agent = first.agent_id.clone();
    if agent.as_deref().is_some_and(|id| !claude_identifier(id)) {
        return None;
    }
    if owners.get(&session) != Some(&agent) {
        return None;
    }

    let header_workspace = workspace(first.cwd.as_deref());
    // Only an identity on the first physical line is proved by the header
    // digest alone. A prelude-bound identity always requires the full prefix.
    let header_only = || {
        (!from_prelude).then(|| {
            (
                session.clone(),
                ClaudeSessionProjection {
                    label: SessionLabel {
                        workspace: header_workspace.clone(),
                        partial_title: true,
                        updated_at_unix_ns,
                        ..SessionLabel::default()
                    },
                    ..ClaudeSessionProjection::default()
                },
            )
        })
    };
    if !within_budget {
        return header_only();
    }
    *byte_budget -= proof.offset;
    let infer = inference_enabled();
    let mut projection = ClaudeSessionProjection::default();
    let mut titles = ClaudeTitles::default();
    update_claude(
        &mut projection,
        &mut titles,
        first,
        &session,
        agent.as_deref(),
        infer,
    );
    loop {
        let bytes = match next_line(&mut reader, &mut line, MAX_RECORD_BYTES) {
            Some(bytes) => bytes,
            None if line.len() > MAX_RECORD_BYTES => return header_only(),
            None => return None,
        };
        if bytes == 0 {
            break;
        }
        count += bytes as u64;
        digest.update(&line);
        if let Ok(row) = serde_json::from_slice(&line) {
            update_claude(
                &mut projection,
                &mut titles,
                row,
                &session,
                agent.as_deref(),
                infer,
            );
        }
    }
    if count != proof.offset || format!("{:x}", digest.finalize()) != proof.digest {
        return None;
    }
    projection.label.title = titles.resolve();
    projection.label.updated_at_unix_ns = updated_at_unix_ns;
    Some((session, projection))
}

fn update_claude(
    projection: &mut ClaudeSessionProjection,
    titles: &mut ClaudeTitles,
    row: ClaudeRow,
    session: &str,
    agent: Option<&str>,
    infer: bool,
) {
    if row.session_id.as_deref() != Some(session) || row.agent_id.as_deref() != agent {
        return;
    }
    if infer
        && projection.inferred_title.is_none()
        && row.kind.as_deref() == Some("user")
        && let Some(message) = row.message.as_ref()
        && message.role.as_deref() == Some("user")
        && let Some(content) = message.content.as_ref()
    {
        projection.inferred_title = inferred_prompt_title(content);
    }
    match row.kind.as_deref() {
        Some("custom-title") => titles.custom = label(row.custom_title.as_deref()),
        Some("ai-title") => titles.ai = label(row.ai_title.as_deref()),
        Some("agent-name") => projection.agent_name = label(row.agent_name.as_deref()),
        _ => {}
    }
    if let Some(path) = workspace(row.cwd.as_deref()) {
        projection.label.workspace = Some(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_roster_api::LabelRead;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "agenturm-claude-roster-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&root).unwrap();
            // Resolve the trusted test root once on Darwin (/var -> /private/var)
            // so fixtures are addressed through canonical paths.
            Self(root.canonicalize().unwrap())
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    struct Fixture {
        _scratch: Scratch,
        path: PathBuf,
        cursor: String,
        stamp: Metadata,
    }

    impl Fixture {
        fn new(transcript: &str) -> Self {
            let scratch = Scratch::new();
            let path = scratch.0.join("transcript.jsonl");
            fs::write(&path, transcript).unwrap();
            let stamp = fs::metadata(&path).unwrap();
            let header = transcript.split_inclusive('\n').next().unwrap();
            let cursor = format!(
                "v2:{}:{}:{}:{}:{}:{}:",
                stamp.dev(),
                stamp.ino(),
                transcript.len(),
                hash(transcript.as_bytes()),
                hash(header.as_bytes()),
                hash(b"fixture"),
            );
            Self {
                _scratch: scratch,
                path,
                cursor,
                stamp,
            }
        }

        fn read_with_budget(
            &self,
            owners: &BTreeMap<String, Option<String>>,
            budget: u64,
        ) -> (Labels, BTreeMap<String, ClaudeSessionProjection>, u64) {
            let mut label_budget = budget;
            let mut file = fs::File::open(&self.path).unwrap();
            let labels = (SESSION_ROSTER.reader.read)(LabelRead {
                path: &self.path,
                file: &mut file,
                cursor: &self.cursor,
                owners,
                byte_budget: &mut label_budget,
            });
            let mut projection_budget = budget;
            let mut file = fs::File::open(&self.path).unwrap();
            let projection = project_session(LabelRead {
                path: &self.path,
                file: &mut file,
                cursor: &self.cursor,
                owners,
                byte_budget: &mut projection_budget,
            });
            (labels, projection, label_budget)
        }

        fn read(
            &self,
            owners: &BTreeMap<String, Option<String>>,
        ) -> (Labels, BTreeMap<String, ClaudeSessionProjection>) {
            let (labels, projection, _) = self.read_with_budget(owners, u64::MAX);
            (labels, projection)
        }
    }

    fn owners(worker: Option<&str>) -> BTreeMap<String, Option<String>> {
        BTreeMap::from([("exact".to_owned(), worker.map(str::to_owned))])
    }

    #[test]
    fn prelude_and_valid_session_preserve_committed_identity_metadata_and_tamper_denial() {
        let prelude = concat!(
            r#"{"type":"file-history-snapshot","messageId":"snapshot-anchor","isSnapshotUpdate":false,"snapshot":{"messageId":"snapshot-anchor","trackedFileBackups":{"private-file":null}}}"#,
            "\n",
        );
        let user = concat!(
            r#"{"type":"user","sessionId":"exact","uuid":"different-id","cwd":"/work/verified","message":{"content":"Private prompt"}}"#,
            "\n",
        );
        let title = concat!(
            r#"{"type":"custom-title","sessionId":"exact","customTitle":"Explicit task title"}"#,
            "\n",
        );
        let fixture = Fixture::new(&format!("{prelude}{user}{title}"));
        let (labels, projections) = fixture.read(&owners(None));
        assert_eq!(
            labels["exact"].title.as_deref(),
            Some("Explicit task title")
        );
        assert_eq!(labels["exact"].workspace.as_deref(), Some("/work/verified"));
        assert!(!labels["exact"].partial_title);
        let expected_clock = modified_ns(&fixture.stamp);
        assert_eq!(labels["exact"].updated_at_unix_ns, expected_clock);
        assert_eq!(
            projections["exact"],
            ClaudeSessionProjection {
                label: SessionLabel {
                    title: Some("Explicit task title".into()),
                    workspace: Some("/work/verified".into()),
                    partial_title: false,
                    updated_at_unix_ns: expected_clock,
                },
                agent_name: None,
                inferred_title: None,
            }
        );

        let invalid = [
            format!(
                "{}{user}{title}",
                prelude.replacen(
                    r#""messageId":"snapshot-anchor""#,
                    r#""messageId":"different""#,
                    1
                )
            ),
            format!(
                "{}{user}{title}",
                prelude.replacen(
                    r#""isSnapshotUpdate":false"#,
                    r#""isSnapshotUpdate":true"#,
                    1
                )
            ),
            format!(
                "{}{user}{title}",
                prelude.replacen(
                    r#""trackedFileBackups":{"private-file":null}"#,
                    r#""trackedFileBackups":[]"#,
                    1
                )
            ),
            format!(
                "{}{user}{title}",
                prelude.replacen("snapshot-anchor", "../../outside", 1)
            ),
            format!(
                "{}{user}{title}",
                prelude.replacen(
                    r#""isSnapshotUpdate":false,"#,
                    r#""isSnapshotUpdate":false,"sessionId":"one","sessionId":"two","#,
                    1
                )
            ),
        ];
        for transcript in invalid {
            let fixture = Fixture::new(&transcript);
            assert!(fixture.read(&owners(None)).0.is_empty());
        }

        // Same first physical line, length and inode, but a tampered second
        // row no longer matches the committed digest.
        let fixture = Fixture::new(&format!("{prelude}{user}{title}"));
        let tampered = format!(
            "{prelude}{}{title}",
            user.replace("/work/verified", "/work/tampered")
        );
        fs::write(&fixture.path, tampered).unwrap();
        assert!(fixture.read(&owners(None)).0.is_empty());
    }

    #[test]
    fn rename_after_auto_title_wins_and_records_scoped_agent_metadata() {
        let transcript = concat!(
            r#"{"type":"user","sessionId":"exact","cwd":"/work/native","message":{"role":"user","content":[{"type":"text","text":"Private sentinel PROMPT_ONLY"}]}}"#,
            "\n",
            r#"{"type":"ai-title","sessionId":"exact","aiTitle":"Trace navigation latency"}"#,
            "\n",
            r#"{"type":"custom-title","sessionId":"exact","customTitle":"First Claude name"}"#,
            "\n",
            r#"{"type":"custom-title","sessionId":"exact","customTitle":"Renamed Claude work"}"#,
            "\n",
            r#"{"type":"ai-title","sessionId":"exact","aiTitle":"Later generated title ignored"}"#,
            "\n",
            r#"{"type":"agent-name","sessionId":"exact","agentName":"Claude primary"}"#,
            "\n",
            r#"{"type":"agent-name","sessionId":"other","agentName":"Wrong session"}"#,
            "\n",
            r#"{"type":"agent-name","sessionId":"exact","agentId":"worker","agentName":"Wrong worker","cwd":"/other/worker"}"#,
            "\n",
        );
        let fixture = Fixture::new(transcript);
        let (labels, projections) = fixture.read(&owners(None));
        let label = &labels["exact"];
        assert_eq!(label.title.as_deref(), Some("Renamed Claude work"));
        assert_eq!(label.workspace.as_deref(), Some("/work/native"));
        assert!(label.updated_at_unix_ns.is_some());
        assert_eq!(
            projections["exact"].agent_name.as_deref(),
            Some("Claude primary")
        );
        let debug = format!("{:?}", projections["exact"]);
        assert!(!debug.contains("PROMPT_ONLY"));
    }

    #[test]
    fn explicit_ai_title_cwd_validation_control_characters_and_no_title_are_safe() {
        let transcript = concat!(
            r#"{"type":"user","sessionId":"exact","cwd":"/work/titled – ünïcode","message":{"role":"user","content":"private prompt"}}"#,
            "\n",
            r#"{"type":"ai-title","sessionId":"exact","aiTitle":"Trace navigation latency"}"#,
            "\n",
            r#"{"type":"custom-title","sessionId":"exact","customTitle":"unsafe\u001b[31m title"}"#,
            "\n",
            r#"{"type":"ai-title","sessionId":"exact","aiTitle":"Trace navigation latency"}"#,
            "\n",
            r#"{"type":"agent-name","sessionId":"exact","agentName":"Unsafe\u202econtrol"}"#,
            "\n",
            r#"{"type":"user","sessionId":"exact","cwd":"/../escape","message":{"role":"user","content":"ignored"}}"#,
            "\n",
        );
        let fixture = Fixture::new(transcript);
        let (labels, projections) = fixture.read(&owners(None));
        // The invalid custom-title clears only the explicit custom title; the
        // later valid AI title remains an explicit generated native title.
        assert_eq!(
            labels["exact"].title.as_deref(),
            Some("Trace navigation latency")
        );
        assert_eq!(
            labels["exact"].workspace.as_deref(),
            Some("/work/titled – ünïcode")
        );
        assert!(projections["exact"].agent_name.is_none());

        let no_title = Fixture::new(concat!(
            r#"{"type":"user","sessionId":"exact","cwd":"/work/no-title","message":{"role":"user","content":"private prompt SENTINEL_ABSENT"}}"#,
            "\n",
        ));
        let (labels, projections) = no_title.read(&owners(None));
        assert!(labels["exact"].title.is_none());
        assert_eq!(labels["exact"].workspace.as_deref(), Some("/work/no-title"));
        assert!(projections["exact"].inferred_title.is_none());
        assert!(!format!("{:?}", projections["exact"]).contains("SENTINEL_ABSENT"));
        assert!(!format!("{:?}", labels).contains("SENTINEL_ABSENT"));

        let long = "界e\u{301}".repeat(70);
        let title = label(Some(&long)).unwrap();
        assert!(title.len() <= 256 && title.ends_with('…'));
        assert!(long.starts_with(title.trim_end_matches('…')));
        assert!(label(Some("bad\x1b[31m")).is_none());
        assert!(workspace(Some("/../path")).is_none());
        assert!(workspace(Some("/work/unsafe\u{202e}")).is_none());
        assert!(workspace(Some("relative/path")).is_none());
    }

    #[test]
    fn first_request_fallback_is_opt_in_and_separate_from_standard_labels() {
        let prompt = "are there uncommitted changes in main ?";
        let transcript = format!(
            "{}\n",
            serde_json::json!({
                "type": "user", "sessionId": "exact", "cwd": "/work/task",
                "message": {"role": "user", "content": prompt},
            })
        );
        let fixture = Fixture::new(&transcript);
        // Default: prompt text is never projected, including in the richer
        // typed projection.
        let (labels, projections) = fixture.read(&owners(None));
        assert!(labels["exact"].title.is_none());
        assert!(projections["exact"].inferred_title.is_none());
        assert!(!format!("{:?}", projections["exact"]).contains("uncommitted"));

        TEST_INFER.set(true);
        let (labels, projections) = fixture.read(&owners(None));
        TEST_INFER.set(false);
        assert!(labels["exact"].title.is_none());
        assert_eq!(
            projections["exact"].inferred_title.as_deref(),
            Some("Uncommitted changes in main")
        );
        assert_eq!(projections["exact"].label.title, None);

        // Explicit titles always win and stay in the standard label field.
        let named = Fixture::new(&format!(
            "{}{}",
            transcript,
            "{\"type\":\"custom-title\",\"sessionId\":\"exact\",\"customTitle\":\"Explicit title\"}\n"
        ));
        TEST_INFER.set(true);
        let (labels, projections) = named.read(&owners(None));
        TEST_INFER.set(false);
        assert_eq!(labels["exact"].title.as_deref(), Some("Explicit title"));
        assert_eq!(
            projections["exact"].label.title.as_deref(),
            Some("Explicit title")
        );
    }

    #[test]
    fn malformed_tail_forged_session_subagent_and_malformed_header_are_bounded() {
        // A complete malformed JSON line is ignored after digest verification.
        let complete = format!(
            "{}{}{}",
            "{\"type\":\"user\",\"sessionId\":\"exact\",\"cwd\":\"/work/tail\",\"message\":{\"content\":\"private\"}}\n",
            "{\"type\":\"custom-title\",\"sessionId\":\"exact\",\"customTitle\":\"Tail-safe title\"}\n",
            "{malformed tail\n"
        );
        let fixture = Fixture::new(&complete);
        assert_eq!(
            fixture.read(&owners(None)).0["exact"].title.as_deref(),
            Some("Tail-safe title")
        );

        // An unterminated committed tail is rejected as malformed scope.
        let unterminated = concat!(
            r#"{"type":"user","sessionId":"exact","cwd":"/work/tail","message":{"content":"private"}}"#,
            "\n",
            r#"{"type":"custom-title","sessionId":"exact","customTitle":"Truncated tail"}"#,
        );
        let fixture = Fixture::new(unterminated);
        assert!(fixture.read(&owners(None)).0.is_empty());

        // A forged session header or owner cannot borrow labels or workspace.
        let forged = concat!(
            r#"{"type":"user","sessionId":"forged","cwd":"/work/forged","message":{"content":"private"}}"#,
            "\n",
        );
        let fixture = Fixture::new(forged);
        assert!(fixture.read(&owners(None)).0.is_empty());
        let fixture = Fixture::new(&complete.replace("Tail-safe title", "Parent title"));
        let wrong_worker = fixture.read(&owners(Some("child"))).0;
        assert!(wrong_worker.is_empty());

        // A subagent cannot borrow a parent title, and cross-worker rows are
        // ignored inside a matching transcript.
        let subagent = concat!(
            r#"{"type":"user","sessionId":"exact","agentId":"child","cwd":"/work/child","message":{"content":"private"}}"#,
            "\n",
            r#"{"type":"custom-title","sessionId":"exact","customTitle":"Parent title"}"#,
            "\n",
            r#"{"type":"custom-title","sessionId":"exact","agentId":"child","customTitle":"Child title"}"#,
            "\n",
        );
        let fixture = Fixture::new(subagent);
        let (labels, _) = fixture.read(&owners(None));
        assert!(labels.is_empty());
        let (labels, projections) = fixture.read(&owners(Some("child")));
        assert_eq!(labels["exact"].title.as_deref(), Some("Child title"));
        assert_eq!(labels["exact"].workspace.as_deref(), Some("/work/child"));
        assert!(projections["exact"].label.title.as_deref() == Some("Child title"));

        // Invalid identifier on the first row or repeated binding field does
        // not produce a label.
        for raw in [
            r#"{"type":"user","sessionId":"../../invalid","cwd":"/work","message":{"content":"private"}}"#,
            r#"{"type":"user","sessionId":"exact","agentId":"../worker","cwd":"/work","message":{"content":"private"}}"#,
            r#"{"type":"user","sessionId":"exact","sessionId":"exact","cwd":"/work","message":{"content":"private"}}"#,
        ] {
            let fixture = Fixture::new(&format!("{raw}\n"));
            assert!(fixture.read(&owners(None)).0.is_empty());
        }
    }

    #[test]
    fn oversized_history_reports_partial_coverage_and_respects_budget() {
        let body_line = format!(
            r#"{{"type":"assistant","sessionId":"exact","ignored":"{}"}}"#,
            "x".repeat(128 * 1024),
        );
        let mut transcript =
            String::from(r#"{"type":"user","sessionId":"exact","cwd":"/work/header-only"}"#);
        transcript.push('\n');
        while (transcript.len() as u64) <= MAX_CLAUDE_PREFIX {
            transcript.push_str(&body_line);
            transcript.push('\n');
        }
        transcript.push_str(
            r#"{"type":"custom-title","sessionId":"exact","customTitle":"Outside scan"}"#,
        );
        transcript.push('\n');
        let fixture = Fixture::new(&transcript);
        let (labels, projections) = fixture.read(&owners(None));
        assert_eq!(
            labels["exact"].workspace.as_deref(),
            Some("/work/header-only")
        );
        assert!(labels["exact"].title.is_none());
        assert!(labels["exact"].partial_title);
        assert!(labels["exact"].updated_at_unix_ns.is_some());
        assert!(projections["exact"].agent_name.is_none());
        assert!(projections["exact"].inferred_title.is_none());

        // A smaller per-format budget reports partial coverage from the
        // authenticated header without consuming the budget.
        let small = Fixture::new(concat!(
            r#"{"type":"user","sessionId":"exact","cwd":"/work/header-only","message":{"content":"private"}}"#,
            "\n",
            r#"{"type":"custom-title","sessionId":"exact","customTitle":"Within budget"}"#,
            "\n",
        ));
        let (labels, _, remaining) = small.read_with_budget(&owners(None), 8);
        assert_eq!(
            labels["exact"].workspace.as_deref(),
            Some("/work/header-only")
        );
        assert!(labels["exact"].title.is_none());
        assert!(labels["exact"].partial_title);
        assert_eq!(remaining, 8);

        // A prelude cannot be authenticated from its first line alone, so a
        // tight budget yields no label rather than a header-only claim.
        let prelude = Fixture::new(concat!(
            r#"{"type":"file-history-snapshot","messageId":"snapshot-anchor","isSnapshotUpdate":false,"snapshot":{"messageId":"snapshot-anchor","trackedFileBackups":{}}}"#,
            "\n",
            r#"{"type":"user","sessionId":"exact","cwd":"/work/prelude","message":{"content":"private"}}"#,
            "\n",
        ));
        assert!(prelude.read_with_budget(&owners(None), 8).0.is_empty());
    }
}
