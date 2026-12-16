//! Shared native roster loading and fencing (Linux and macOS).
//!
//! The pinned-snapshot, source-authority, registered-reader collection and
//! delivery fencing here is platform-shared. Provider-native candidate
//! parsing (Codex/Claude headers and the Codex SQL readers below) is
//! Linux-gated pending the D-009 provider readers and D-008 Codex SQL port;
//! on macOS only registered readers enrich rows for now. Provider parsing
//! itself stays in the harness crates behind `agenturm-roster-api`.

#[cfg(target_os = "linux")]
use agenturm_jsonl_source::{CursorProof, cursor_proof};
#[cfg(any(target_os = "linux", test))]
use agenturm_kernel::ExtensionId;
use agenturm_store::{SessionPage, Store};
#[cfg(target_os = "linux")]
use rustix::fs::{Mode, OFlags, open, openat};
#[cfg(target_os = "linux")]
use serde::{Deserialize, Deserializer, de::IgnoredAny};
#[cfg(any(target_os = "linux", test))]
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
#[cfg(target_os = "linux")]
use std::fs::{File, Metadata};
#[cfg(target_os = "linux")]
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
#[cfg(any(target_os = "linux", test))]
use std::os::unix::fs::MetadataExt;
#[cfg(any(target_os = "linux", test))]
use std::path::PathBuf;
use std::path::{Component, Path};

use super::registered;
use super::{NativeContext, SessionKey};
#[cfg(any(target_os = "linux", test))]
use crate::discovery::AuthorizedSource;
use crate::discovery::SourceAuthority;
use unicode_segmentation::UnicodeSegmentation;

#[cfg(target_os = "linux")]
const CODEX: &str = "example.rust-codex-harness";
#[cfg(target_os = "linux")]
const CLAUDE: &str = "example.rust-claude-harness";
#[cfg(target_os = "linux")]
const MAX_HEADER_BYTES: usize = 256 * 1024;
#[cfg(target_os = "linux")]
const MAX_RECORD_BYTES: usize = 1024 * 1024;
#[cfg(target_os = "linux")]
const MAX_CLAUDE_PRELUDE_BYTES: usize = 64 * 1024;
#[cfg(target_os = "linux")]
const MAX_CLAUDE_PREFIX: u64 = 16 * 1024 * 1024;
#[cfg(target_os = "linux")]
const MAX_CLAUDE_ROSTER_BYTES: u64 = 32 * 1024 * 1024;
#[cfg(target_os = "linux")]
const MAX_INDEX_BYTES: u64 = 2 * 1024 * 1024;
#[cfg(target_os = "linux")]
const MAX_INDEX_RECORD_BYTES: usize = 4096;
#[cfg(target_os = "linux")]
const MAX_STATE_BYTES: u64 = 64 * 1024 * 1024;

#[cfg(target_os = "linux")]
fn inference_enabled() -> bool {
    #[cfg(all(test, target_os = "linux"))]
    if TEST_INFER.with(std::cell::Cell::get) {
        return true;
    }
    std::env::var_os("AGENTURM_INFER_TASK_NAMES").is_some_and(|value| value == "1")
}

#[cfg(all(test, target_os = "linux"))]
thread_local! {
    static TEST_INFER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A bounded, single-line local label from the first real user request.
#[cfg(target_os = "linux")]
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

pub(super) fn load(
    store: Option<&Store>,
    history: &Path,
    page: &SessionPage,
    authority: Option<&SourceAuthority>,
) -> BTreeMap<SessionKey, NativeContext> {
    let (Some(store), Some(authority)) = (store, authority) else {
        return BTreeMap::new();
    };
    if page.sessions.is_empty() {
        return BTreeMap::new();
    }
    let Some(mut result) = load_bound(store, history, page, authority) else {
        return BTreeMap::new();
    };
    // Native file clocks are live-collection evidence. An explicit archive
    // must keep its retained ordering even when copied files have fresh mtimes.
    if authority.follow.is_none() {
        for context in result.values_mut() {
            context.native_updated_at_unix_ns = None;
        }
    }
    result
}

fn load_bound(
    store: &Store,
    history: &Path,
    page: &SessionPage,
    authority: &SourceAuthority,
) -> Option<BTreeMap<SessionKey, NativeContext>> {
    let identity = store.history_identity().ok()?;
    store
        .verify_native_context_snapshot(page.snapshot_id)
        .ok()?;
    let current = Store::open_read_only(history).ok()?;
    if current.history_identity().ok()? != identity {
        return None;
    }
    current
        .verify_native_context_snapshot(page.snapshot_id)
        .ok()?;
    #[cfg(target_os = "linux")]
    let keys: BTreeSet<_> = page
        .sessions
        .iter()
        .map(|row| (row.harness_id.clone(), row.session_id.clone()))
        .collect();
    let sources = page
        .sessions
        .iter()
        .map(|row| row.harness_id.as_str())
        .collect::<BTreeSet<_>>();
    let recovered = authority.follow.as_ref().map_or_else(Vec::new, |follow| {
        let current = authority
            .sources
            .iter()
            .map(|source| source.source_id.as_str())
            .collect::<BTreeSet<_>>();
        let wanted = sources
            .difference(&current)
            .map(|source| (*source).to_owned())
            .collect();
        follow
            .authorize_retained_sources(&wanted)
            .unwrap_or_default()
    });
    let mut seen = BTreeSet::new();
    #[cfg(target_os = "linux")]
    let mut candidates = Vec::new();
    #[cfg(target_os = "linux")]
    let mut scopes = BTreeMap::<String, usize>::new();
    #[cfg(target_os = "linux")]
    let mut claude_budget = MAX_CLAUDE_ROSTER_BYTES;
    let mut label_sources = Vec::new();
    for source in authority.sources.iter().rev().chain(&recovered) {
        if !seen.insert(source.source_id.as_str()) {
            continue;
        }
        let format = authority
            .roster_formats
            .get(&source.plugin_id)
            .map(AsRef::as_ref);
        if let Some(reader) = registered::reader(&source.plugin_id, format) {
            if sources.contains(source.source_id.as_str()) {
                label_sources.push((source, reader));
            }
            continue;
        }
        #[cfg(target_os = "linux")]
        {
            if format.is_some()
                || !matches!(source.plugin_id.as_str(), CODEX | CLAUDE)
                || (source.plugin_id == CLAUDE && !sources.contains(source.source_id.as_str()))
            {
                continue;
            }
            let Some(candidate) = candidate(&current, source, &keys, &mut claude_budget) else {
                continue;
            };
            if candidate.plugin == CODEX {
                *scopes.entry(candidate.key.1.clone()).or_default() += 1;
            }
            if keys.contains(&candidate.key) {
                candidates.push(candidate);
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            // No registered reader for this source on this platform yet:
            // enrichment stays absent (D-009 readers compose via
            // `registered::READERS`; D-008 owns the Codex SQL port).
            let _ = format;
        }
    }

    let label_groups = registered::collect(&current, page, label_sources);
    #[cfg(target_os = "linux")]
    let allowed_home = authority.codex_home.as_deref();
    // Codex records thread names and subagent nicknames in its own state
    // database, independently of which transcripts discovery still follows.
    // Read those labels for every Codex row on the page, not only the recent
    // candidates, while binding each row to this exact source path.
    #[cfg(target_os = "linux")]
    let mut ids: BTreeSet<String> = candidates
        .iter()
        .filter(|candidate| {
            candidate.plugin == CODEX
                && allowed_home
                    .is_some_and(|home| candidate.path.starts_with(home.join("sessions")))
        })
        .map(|candidate| candidate.key.1.clone())
        .collect();
    #[cfg(target_os = "linux")]
    if allowed_home.is_some() {
        ids.extend(
            page.sessions
                .iter()
                .filter(|session| codex_source(session.harness_id.as_str()))
                .map(|session| session.session_id.clone()),
        );
    }
    #[cfg(target_os = "linux")]
    let state = allowed_home.map_or_else(BTreeMap::new, |home| read_codex_state(home, &ids));
    #[cfg(target_os = "linux")]
    let index = allowed_home.map_or_else(BTreeMap::new, |home| read_codex_index(home, &ids));
    #[cfg(target_os = "linux")]
    let mut page_scopes = BTreeMap::<&str, usize>::new();
    #[cfg(target_os = "linux")]
    for session in &page.sessions {
        *page_scopes.entry(session.session_id.as_str()).or_default() += 1;
    }

    let current = Store::open_read_only(history).ok()?;
    if current.history_identity().ok()? != identity {
        return None;
    }
    current
        .verify_native_context_snapshot(page.snapshot_id)
        .ok()?;
    let mut result = BTreeMap::new();
    for group in label_groups {
        group.deliver(&current, &mut result);
    }
    #[cfg(target_os = "linux")]
    for mut candidate in candidates {
        if !still_bound(&current, &candidate) {
            continue;
        }
        let session = &candidate.key.1;
        if candidate.plugin == CODEX
            && allowed_home.is_some_and(|home| candidate.path.starts_with(home.join("sessions")))
        {
            let metadata = state.get(session);
            let exact = metadata.and_then(|row| {
                row.rollout_path
                    .as_deref()
                    .is_some_and(|path| Path::new(path) == candidate.path)
                    .then_some(row)
            });
            if let Some(row) = exact {
                candidate.metadata.title =
                    label(row.name.as_deref()).or_else(|| label(row.title.as_deref()));
                candidate.metadata.agent_name =
                    label(row.agent_nickname.as_deref()).or(candidate.metadata.agent_name);
                candidate.metadata.agent_role =
                    label(row.agent_role.as_deref()).or(candidate.metadata.agent_role);
                candidate.metadata.agent_path =
                    label(row.agent_path.as_deref()).or(candidate.metadata.agent_path);
                candidate.metadata.model_provider =
                    label(row.model_provider.as_deref()).or(candidate.metadata.model_provider);
                candidate.metadata.workspace =
                    workspace(row.cwd.as_deref()).or(candidate.metadata.workspace);
                candidate.metadata.native_updated_at_unix_ns =
                    millis_ns(row.updated_at_ms).or(candidate.metadata.native_updated_at_unix_ns);
            }
            // The index supplies ID only. Reject a duplicate configured
            // thread or a conflicting live state row with a different path.
            if scopes.get(session) == Some(&1)
                && (metadata.is_none() || exact.is_some())
                && let Some((updated, title)) = index.get(session)
                && (candidate.metadata.title.is_none()
                    || exact
                        .and_then(|row| row.updated_at_ms)
                        .is_some_and(|state| *updated > state))
            {
                candidate.metadata.title = Some(title.clone());
            }
        }
        result.insert(candidate.key, candidate.metadata);
    }
    #[cfg(target_os = "linux")]
    if let Some(home) = allowed_home {
        let sessions_root = home.join("sessions");
        for session in &page.sessions {
            if !codex_source(session.harness_id.as_str()) {
                continue;
            }
            let key = (session.harness_id.clone(), session.session_id.clone());
            if result.contains_key(&key) {
                continue;
            }
            let bound = state.get(&session.session_id).filter(|row| {
                row.rollout_path.as_deref().is_some_and(|path| {
                    Path::new(path).starts_with(&sessions_root)
                        && codex_source_id(path) == session.harness_id.as_str()
                })
            });
            let mut metadata = NativeContext::default();
            if let Some(row) = bound {
                metadata.title = label(row.name.as_deref()).or_else(|| label(row.title.as_deref()));
                metadata.agent_name = label(row.agent_nickname.as_deref());
                metadata.agent_role = label(row.agent_role.as_deref());
                metadata.agent_path = label(row.agent_path.as_deref());
                metadata.model_provider = label(row.model_provider.as_deref());
                metadata.workspace = workspace(row.cwd.as_deref());
                metadata.native_updated_at_unix_ns = millis_ns(row.updated_at_ms);
            }
            // The index supplies a thread name without a path. Use it only when
            // the session ID is unambiguous on this page and the bound state
            // row did not already carry a task label.
            if metadata.title.is_none()
                && bound.is_some()
                && page_scopes.get(session.session_id.as_str()) == Some(&1)
                && let Some((_, title)) = index.get(&session.session_id)
            {
                metadata.title = Some(title.clone());
            }
            if metadata.title.is_some()
                || metadata.agent_name.is_some()
                || metadata.workspace.is_some()
            {
                result.insert(key, metadata);
            }
        }
    }
    Some(result)
}

#[cfg(target_os = "linux")]
fn codex_source(source: &str) -> bool {
    source.starts_with("harness.codex.")
}

#[cfg(target_os = "linux")]
fn codex_source_id(path: &str) -> String {
    format!("harness.codex.{}", &hash(path.as_bytes())[..32])
}

#[cfg(target_os = "linux")]
struct Candidate<'a> {
    key: SessionKey,
    plugin: &'a str,
    path: PathBuf,
    cursor: String,
    proof: CursorProof,
    stamp: Metadata,
    metadata: NativeContext,
}

#[cfg(target_os = "linux")]
fn candidate<'a>(
    store: &Store,
    source: &'a AuthorizedSource,
    keys: &BTreeSet<SessionKey>,
    claude_budget: &mut u64,
) -> Option<Candidate<'a>> {
    let path = &source.source_root;
    if path.extension()? != "jsonl" {
        return None;
    }
    let id = ExtensionId::parse(&source.source_id).ok()?;
    let cursor = store.source_cursor(&source.source_id).ok()??;
    let proof = cursor_proof(&cursor).ok()??;
    let mut file = open_member(path)?;
    let stamp = file.metadata().ok()?;
    if proof.version != 2
        || proof.device != stamp.dev()
        || proof.inode != stamp.ino()
        || proof.offset == 0
        || proof.offset > stamp.len()
    {
        return None;
    }
    let (session, mut metadata) = if source.plugin_id == CODEX {
        codex_header(&mut file, &proof)?
    } else {
        claude_metadata(&mut file, &proof, &id, keys, claude_budget)?
    };
    metadata.native_updated_at_unix_ns = modified_ns(&stamp);
    if source.plugin_id == CLAUDE && !same_stamp(&file, &stamp) {
        return None;
    }
    Some(Candidate {
        key: (id, session),
        plugin: &source.plugin_id,
        path: path.clone(),
        cursor,
        proof,
        stamp,
        metadata,
    })
}

#[cfg(target_os = "linux")]
fn still_bound(store: &Store, candidate: &Candidate<'_>) -> bool {
    let Ok(Some(cursor)) = store.source_cursor(candidate.key.0.as_str()) else {
        return false;
    };
    let Some(mut file) = open_member(&candidate.path) else {
        return false;
    };
    if candidate.plugin == CLAUDE {
        return cursor == candidate.cursor && same_stamp(&file, &candidate.stamp);
    }
    let Ok(Some(current)) = cursor_proof(&cursor) else {
        return false;
    };
    let prior = &candidate.proof;
    if current.version != 2
        || current.device != prior.device
        || current.inode != prior.inode
        || current.generation != prior.generation
        || current.header_digest != prior.header_digest
        || current.offset < prior.offset
    {
        return false;
    }
    // Codex only consumes the authenticated header. Allow an ordinary append
    // during the SQLite/index lookup while checking identity and header again.
    let Ok(metadata) = file.metadata() else {
        return false;
    };
    metadata.dev() == current.device
        && metadata.ino() == current.inode
        && current.offset <= metadata.len()
        && read_verified_header(&mut file, &current).is_some()
}

#[cfg(target_os = "linux")]
fn open_member(path: &Path) -> Option<File> {
    let mut parts = path.components();
    if parts.next()? != Component::RootDir {
        return None;
    }
    let directories = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut directory = open("/", directories, Mode::empty()).ok()?;
    let mut parts = parts.peekable();
    while let Some(Component::Normal(name)) = parts.next() {
        if parts.peek().is_none() {
            let fd = openat(
                &directory,
                name,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .ok()?;
            let file = File::from(fd);
            let metadata = file.metadata().ok()?;
            return (metadata.is_file() && metadata.nlink() == 1).then_some(file);
        }
        directory = openat(&directory, name, directories, Mode::empty()).ok()?;
    }
    None
}

#[cfg(target_os = "linux")]
fn millis_ns(value: Option<i64>) -> Option<u64> {
    value
        .and_then(|ms| u64::try_from(ms).ok())
        .and_then(|ms| ms.checked_mul(1_000_000))
}

#[cfg(target_os = "linux")]
fn modified_ns(metadata: &Metadata) -> Option<u64> {
    metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok())
}

#[cfg(target_os = "linux")]
fn same_stamp(file: &File, expected: &Metadata) -> bool {
    file.metadata().is_ok_and(|actual| {
        actual.dev() == expected.dev()
            && actual.ino() == expected.ino()
            && actual.len() == expected.len()
            && (actual.mtime(), actual.mtime_nsec()) == (expected.mtime(), expected.mtime_nsec())
            && (actual.ctime(), actual.ctime_nsec()) == (expected.ctime(), expected.ctime_nsec())
    })
}

#[cfg(target_os = "linux")]
fn next_line(reader: &mut impl BufRead, line: &mut Vec<u8>, limit: usize) -> Option<usize> {
    line.clear();
    let count = reader
        .take((limit + 1) as u64)
        .read_until(b'\n', line)
        .ok()?;
    (count <= limit && (count == 0 || line.last() == Some(&b'\n'))).then_some(count)
}

#[cfg(any(target_os = "linux", test))]
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(target_os = "linux")]
#[derive(Deserialize)]
struct CodexHeader {
    #[serde(rename = "type")]
    kind: String,
    payload: CodexHeaderFields,
}

#[derive(Deserialize)]
#[cfg(target_os = "linux")]
struct CodexHeaderFields {
    id: String,
    cwd: Option<String>,
    model_provider: Option<String>,
    agent_nickname: Option<String>,
    agent_role: Option<String>,
    agent_path: Option<String>,
}

#[cfg(target_os = "linux")]
fn read_verified_header(file: &mut File, proof: &CursorProof) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let mut bounded = BufReader::new(file.take(proof.offset));
    if next_line(&mut bounded, &mut line, MAX_HEADER_BYTES)? == 0
        || hash(&line) != proof.header_digest
    {
        return None;
    }
    Some(line)
}

#[cfg(target_os = "linux")]
fn codex_header(file: &mut File, proof: &CursorProof) -> Option<(String, NativeContext)> {
    let line = read_verified_header(file, proof)?;
    let header = serde_json::from_slice::<CodexHeader>(&line).ok()?;
    let row = header.payload;
    (header.kind == "session_meta").then(|| {
        (
            row.id,
            NativeContext {
                agent_name: label(row.agent_nickname.as_deref()),
                agent_role: label(row.agent_role.as_deref()),
                agent_path: label(row.agent_path.as_deref()),
                model_provider: label(row.model_provider.as_deref()),
                workspace: workspace(row.cwd.as_deref()),
                ..NativeContext::default()
            },
        )
    })
}

#[cfg(target_os = "linux")]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeRow {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "present_claude_identifier")]
    session_id: Option<String>,
    #[serde(default, deserialize_with = "present_claude_identifier")]
    agent_id: Option<String>,
    custom_title: Option<String>,
    ai_title: Option<String>,
    agent_name: Option<String>,
    cwd: Option<String>,
    message: Option<ClaudeMessage>,
}

#[derive(Deserialize)]
#[cfg(target_os = "linux")]
struct ClaudeMessage {
    role: Option<String>,
    content: Option<serde_json::Value>,
}

/// The two titles Claude Code records for one session. A rename
/// (`custom-title`) is explicit operator intent and outlives later
/// `ai-title` updates, so resolve it first regardless of file order.
#[derive(Default)]
#[cfg(target_os = "linux")]
struct ClaudeTitles {
    custom: Option<String>,
    ai: Option<String>,
}

#[cfg(target_os = "linux")]
impl ClaudeTitles {
    fn resolve(self) -> Option<String> {
        self.custom.or(self.ai)
    }
}

#[cfg(target_os = "linux")]
fn present_claude_identifier<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

#[cfg(target_os = "linux")]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeFileHistoryPrelude {
    message_id: String,
    snapshot: ClaudeFileHistorySnapshot,
    is_snapshot_update: bool,
}

#[cfg(target_os = "linux")]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeFileHistorySnapshot {
    message_id: String,
    #[serde(rename = "trackedFileBackups")]
    _backups: BTreeMap<String, IgnoredAny>,
}

#[cfg(target_os = "linux")]
fn claude_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

#[cfg(target_os = "linux")]
fn claude_metadata(
    file: &mut File,
    proof: &CursorProof,
    source: &ExtensionId,
    keys: &BTreeSet<SessionKey>,
    budget: &mut u64,
) -> Option<(String, NativeContext)> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut reader = BufReader::new(file.take(proof.offset));
    let mut line = Vec::new();
    let length = next_line(&mut reader, &mut line, MAX_RECORD_BYTES)?;
    if length == 0 || hash(&line) != proof.header_digest {
        return None;
    }
    let mut first = serde_json::from_slice::<ClaudeRow>(&line).ok()?;
    let from_prelude = first.session_id.is_none();
    let within_budget = proof.offset <= MAX_CLAUDE_PREFIX && proof.offset <= *budget;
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
    if !keys.contains(&(source.clone(), session.clone())) {
        return None;
    }

    let header_workspace = workspace(first.cwd.as_deref());
    // Only an identity on the first physical line is proved by the header
    // digest alone. A prelude-bound identity always requires the full prefix.
    let header_only = || {
        (!from_prelude).then(|| {
            (
                session.clone(),
                NativeContext {
                    workspace: header_workspace.clone(),
                    partial_title: true,
                    ..NativeContext::default()
                },
            )
        })
    };
    if !within_budget {
        return header_only();
    }
    *budget -= proof.offset;
    let agent = first.agent_id.clone();
    let infer = inference_enabled();
    let mut metadata = NativeContext::default();
    let mut titles = ClaudeTitles::default();
    update_claude(
        &mut metadata,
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
                &mut metadata,
                &mut titles,
                row,
                &session,
                agent.as_deref(),
                infer,
            );
        }
    }
    if count == proof.offset && format!("{:x}", digest.finalize()) == proof.digest {
        metadata.title = titles.resolve().or(metadata.inferred_title.take());
        Some((session, metadata))
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn update_claude(
    metadata: &mut NativeContext,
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
        && metadata.inferred_title.is_none()
        && row.kind.as_deref() == Some("user")
        && let Some(message) = row.message.as_ref()
        && message.role.as_deref() == Some("user")
        && let Some(content) = message.content.as_ref()
    {
        metadata.inferred_title = inferred_prompt_title(content);
    }
    match row.kind.as_deref() {
        Some("custom-title") => titles.custom = label(row.custom_title.as_deref()),
        Some("ai-title") => titles.ai = label(row.ai_title.as_deref()),
        Some("agent-name") => metadata.agent_name = label(row.agent_name.as_deref()),
        _ => {}
    }
    if let Some(path) = workspace(row.cwd.as_deref()) {
        metadata.workspace = Some(path);
    }
}

#[cfg(target_os = "linux")]
fn read_codex_state(
    home: &Path,
    ids: &BTreeSet<String>,
) -> BTreeMap<String, agenturm_store::CodexThreadMetadata> {
    let db = home.join("state_5.sqlite");
    let Some(before) = open_member(&db).and_then(|file| file.metadata().ok()) else {
        return BTreeMap::new();
    };
    if before.len() > MAX_STATE_BYTES {
        return BTreeMap::new();
    }
    // Native SQLite chooses its own WAL companions. Refuse unexpected
    // objects at those exact paths, and limit the files it can map.
    for name in [
        "state_5.sqlite-wal",
        "state_5.sqlite-shm",
        "state_5.sqlite-journal",
    ] {
        let path = home.join(name);
        if let Ok(metadata) = std::fs::symlink_metadata(&path)
            && (!metadata.is_file() || metadata.nlink() != 1 || metadata.len() > MAX_STATE_BYTES)
        {
            return BTreeMap::new();
        }
    }
    let rows = agenturm_store::read_codex_thread_metadata(&db, ids).unwrap_or_default();
    let same_file = open_member(&db)
        .and_then(|file| file.metadata().ok())
        .is_some_and(|after| after.dev() == before.dev() && after.ino() == before.ino());
    if same_file { rows } else { BTreeMap::new() }
}

#[derive(Deserialize)]
#[cfg(target_os = "linux")]
struct IndexRow {
    id: String,
    thread_name: Option<String>,
    updated_at: String,
}

#[cfg(target_os = "linux")]
fn read_codex_index(home: &Path, ids: &BTreeSet<String>) -> BTreeMap<String, (i64, String)> {
    let Some(rows) = read_index(home, ids) else {
        return BTreeMap::new();
    };
    rows
}

#[cfg(target_os = "linux")]
fn read_index(home: &Path, ids: &BTreeSet<String>) -> Option<BTreeMap<String, (i64, String)>> {
    let path = home.join("session_index.jsonl");
    let mut file = open_member(&path)?;
    let stamp = file.metadata().ok()?;
    if stamp.len() > MAX_INDEX_BYTES {
        return None;
    }
    let mut reader = BufReader::new((&mut file).take(stamp.len()));
    let mut line = Vec::new();
    let mut names = BTreeMap::<_, (i64, Option<String>)>::new();
    loop {
        if next_line(&mut reader, &mut line, MAX_INDEX_RECORD_BYTES)? == 0 {
            break;
        }
        let Ok(row) = serde_json::from_slice::<IndexRow>(&line) else {
            continue;
        };
        if !ids.contains(&row.id) {
            continue;
        }
        let Ok(updated) = time::OffsetDateTime::parse(
            &row.updated_at,
            &time::format_description::well_known::Rfc3339,
        ) else {
            continue;
        };
        let Ok(updated) = i64::try_from(updated.unix_timestamp_nanos() / 1_000_000) else {
            continue;
        };
        let title = label(row.thread_name.as_deref());
        match names.entry(row.id) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert((updated, title));
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                let previous = entry.get_mut();
                if updated > previous.0 {
                    *previous = (updated, title);
                } else if updated == previous.0 && title != previous.1 {
                    previous.1 = None;
                }
            }
        }
    }
    same_stamp(&open_member(&path)?, &stamp).then(|| {
        names
            .into_iter()
            .filter_map(|(id, (updated, name))| name.map(|name| (id, (updated, name))))
            .collect()
    })
}

pub(super) fn label(value: Option<&str>) -> Option<String> {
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

pub(super) fn safe_display(value: &str) -> bool {
    !value.chars().any(|c| c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

pub(super) fn workspace(value: Option<&str>) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::{Observation, ObservationIdentity, ObservationKind};
    use agenturm_store::{
        ObservationBatch, SessionQuery, WorkspaceAnchor, WorkspaceGitSnapshot, WorkspaceLedger,
    };
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "agenturm-native-roster-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(root.join("codex/sessions")).unwrap();
            // On Darwin the system temp directory arrives through /var, which
            // is a symlink to /private/var; descriptor-relative no-follow
            // opens (RegularFile) correctly refuse symlinked components.
            // Resolve the trusted test root once, as configured source roots
            // are resolved. Production identity/no-follow checks are unchanged.
            let root = root.canonicalize().unwrap();
            Self(root)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn seed(
        store: &mut Store,
        path: PathBuf,
        plugin: &str,
        source: &str,
        session: &str,
        transcript: &str,
    ) -> AuthorizedSource {
        fs::write(&path, transcript).unwrap();
        let stamp = fs::metadata(&path).unwrap();
        let header = transcript.split_inclusive('\n').next().unwrap();
        let header_digest = hash(header.as_bytes());
        let dev = stamp.dev();
        let ino = stamp.ino();
        let generation = hash(format!("{dev}:{ino}:{header_digest}").as_bytes());
        let cursor = format!(
            "v2:{dev}:{ino}:{}:{}:{header_digest}:{generation}:",
            transcript.len(),
            hash(transcript.as_bytes()),
        );
        let name = ExtensionId::parse(source).unwrap();
        let batch = ObservationBatch::from_observations(
            source,
            None,
            &cursor,
            &[Observation {
                harness_id: name,
                event_id: "explicit-session".into(),
                revision: 0,
                identity: ObservationIdentity::session(session),
                observed_at_unix_ns: 1000,
                kind: ObservationKind::SessionStarted,
            }],
        )
        .unwrap();
        store.commit_batch(&batch).unwrap();
        AuthorizedSource {
            source_id: source.into(),
            plugin_id: plugin.into(),
            source_root: path,
        }
    }

    #[test]
    fn independent_registered_reader_can_witness_a_pinned_owner_without_a_payload() {
        use agenturm_roster_api::{Labels, Reader, Registration, SessionLabel};

        const FIXTURE: Registration = Registration {
            reader: Reader {
                format: "fixture-labels/1",
                default_plugin: "fixture.compatible",
                read: |_| Labels::new(),
                companions_current: None,
            },
            witnessed: Some(|request, admitted| {
                assert!(!admitted("another-owner", "explicit-session"));
                let mut labels = Labels::new();
                for owner in request.owners.keys() {
                    if admitted(owner, "explicit-session") {
                        labels.insert(
                            owner.clone(),
                            SessionLabel {
                                title: Some("Reconcile invoices".into()),
                                ..Default::default()
                            },
                        );
                    }
                }
                labels
            }),
        };
        let scratch = Scratch::new();
        let mut store = Store::open_collector(scratch.0.join("history.sqlite")).unwrap();
        let source = seed(
            &mut store,
            scratch.0.join("member"),
            "fixture.compatible",
            "fixture.billing",
            "owner",
            "synthetic receipt\n",
        );
        let page = store.query_sessions(&SessionQuery::latest(2)).unwrap();
        let collect = |store: &Store| {
            let mut labels = BTreeMap::new();
            for group in registered::collect(store, &page, vec![(&source, &FIXTURE)]) {
                group.deliver(store, &mut labels);
            }
            labels
        };
        let key = (
            ExtensionId::parse("fixture.billing").unwrap(),
            "owner".into(),
        );
        assert_eq!(
            collect(&store)[&key].title.as_deref(),
            Some("Reconcile invoices")
        );
        store.prune_observations_before(1001).unwrap();
        assert!(collect(&store).is_empty());
    }

    #[test]
    fn registered_jsonl_label_needs_the_exact_worker_and_committed_bytes() {
        use agenturm_roster_api::LabelRead;

        let scratch = Scratch::new();
        let mut store = Store::open_collector(scratch.0.join("history.sqlite")).unwrap();
        let path = scratch.0.join("member.jsonl");
        let raw = concat!(
            r#"{"type":"session","id":"header","sessionId":"owner","agentId":"child","cwd":"/work/cart"}"#,
            "\n",
            r#"{"type":"custom","name":{"text":"ignore this unrelated field"}}"#,
            "\n",
            r#"{"type":"session_info","name":"Old label"}"#,
            "\n",
            r#"{"type":"session_info","agentId":"child","name":"New label"}"#,
            "\n",
        );
        let source = seed(
            &mut store,
            path,
            "fixture.compatible",
            "local.member",
            "owner",
            raw,
        );
        let cursor = store.source_cursor(&source.source_id).unwrap().unwrap();
        let registration =
            registered::reader(&source.plugin_id, Some("pi-session-info/1")).unwrap();
        let read = |owner: &str, worker: Option<&str>, mut budget: u64| {
            let mut regular =
                agenturm_store::RegularFile::open_no_follow(&source.source_root).unwrap();
            (registration.reader.read)(LabelRead {
                path: &source.source_root,
                file: regular.file_mut(),
                cursor: &cursor,
                owners: &BTreeMap::from([(owner.to_owned(), worker.map(str::to_owned))]),
                byte_budget: &mut budget,
            })
        };
        assert!(read("header", Some("child"), 4096).is_empty());
        assert!(read("owner", Some("sibling"), 4096).is_empty());
        assert!(read("owner", None, 4096).is_empty());
        let full = read("owner", Some("child"), 4096);
        assert_eq!(full["owner"].title.as_deref(), Some("New label"));
        let bounded = read("owner", Some("child"), 0);
        assert!(bounded["owner"].title.is_none() && bounded["owner"].partial_title);
        assert_eq!(bounded["owner"].workspace.as_deref(), Some("/work/cart"));
        // Same inode and header, and an equally long rewritten prefix.
        fs::write(&source.source_root, raw.replace("New label", "Bad label")).unwrap();
        assert!(read("owner", Some("child"), 4096).is_empty());
    }

    #[test]
    fn synthetic_unknown_plugin_enriches_exact_owner_and_denies_stale_reads() {
        // P-003-shaped Pi source (session + session_info + user message),
        // admitted through a committed batch and enriched only via the
        // shared registered path keyed by packaged roster format. The
        // plugin id is unfamiliar to the host: no provider-name branch.
        let build = |header_agent: Option<&str>, info_agent: Option<&str>| {
            let scratch = Scratch::new();
            let db = scratch.0.join("history.sqlite");
            let mut writer = Store::open_collector(&db).unwrap();
            let workspace = scratch.0.join("workspaces/draft review \u{2013} ünïcode");
            let mut header = serde_json::json!({
                "type": "session", "id": "pi-session-003", "sessionId": "pi-session-003",
                "cwd": workspace.to_string_lossy(),
            });
            if let Some(agent) = header_agent {
                header["agentId"] = serde_json::json!(agent);
            }
            let mut info = serde_json::json!({
                "type": "session_info", "sessionId": "pi-session-003",
                "name": "Pi explicit title",
            });
            if let Some(agent) = info_agent {
                info["agentId"] = serde_json::json!(agent);
            }
            let transcript = format!(
                "{header}\n{info}\n{}\n",
                serde_json::json!({
                    "type": "message", "id": "pi-turn-001",
                    "timestamp": "2026-11-20T12:00:00Z",
                    "message": {"role": "user", "content": "synthetic prompt fixture"},
                })
            );
            let source = seed(
                &mut writer,
                scratch.0.join("pi-session.jsonl"),
                "fixture.compatible",
                "fixture.synthetic",
                "pi-session-003",
                &transcript,
            );
            drop(writer);
            let store = Store::open_read_only(&db).unwrap();
            let page = store.query_sessions(&SessionQuery::latest(4)).unwrap();
            let authority = SourceAuthority {
                sources: vec![source],
                codex_home: None,
                follow: None,
                provider_display_names: Default::default(),
                roster_formats: BTreeMap::from([(
                    "fixture.compatible".to_owned(),
                    "pi-session-info/1".into(),
                )]),
            };
            (scratch, db, store, page, authority, workspace)
        };
        let key = (
            ExtensionId::parse("fixture.synthetic").unwrap(),
            "pi-session-003".to_owned(),
        );

        // Correct (session-level) owner enriches title and workspace.
        let (scratch, db, store, page, authority, workspace) = build(None, None);
        let loaded = load(Some(&store), &db, &page, Some(&authority));
        assert_eq!(loaded[&key].title.as_deref(), Some("Pi explicit title"));
        assert_eq!(
            loaded[&key].workspace.as_deref(),
            Some(workspace.to_string_lossy().as_ref())
        );
        drop(store);
        // Advanced snapshot: pruning past the committed observation
        // invalidates the pinned page, so the stale read delivers nothing.
        let mut writer = Store::open_collector(&db).unwrap();
        writer.prune_observations_before(1001).unwrap();
        drop(writer);
        let store = Store::open_read_only(&db).unwrap();
        assert!(
            load(Some(&store), &db, &page, Some(&authority)).is_empty(),
            "advanced snapshot must deliver no label"
        );
        // New DB incarnation: a different history identity denies everything.
        // (The writer-lease identity initializer is Linux-only in the store.)
        #[cfg(target_os = "linux")]
        let replacement = scratch.0.join("replacement.sqlite");
        #[cfg(target_os = "linux")]
        {
            let mut other = Store::open_collector(&replacement).unwrap();
            other.ensure_history_identity().unwrap();
            drop(other);
            assert!(
                load(Some(&store), &replacement, &page, Some(&authority)).is_empty(),
                "replaced history incarnation must deliver no label"
            );
        }

        // Wrong worker in the header: the reader refuses the owner outright.
        let (_scratch, db, store, page, authority, _workspace) =
            build(Some("child-worker"), Some("child-worker"));
        let loaded = load(Some(&store), &db, &page, Some(&authority));
        assert!(
            !loaded.contains_key(&key),
            "wrong-worker header must deliver no label"
        );

        // Wrong worker only on session_info: workspace may label, but the
        // explicit title is withheld.
        let (_scratch, db, store, page, authority, _workspace) = build(None, Some("child-worker"));
        let loaded = load(Some(&store), &db, &page, Some(&authority));
        assert!(
            loaded
                .get(&key)
                .and_then(|ctx| ctx.title.as_deref())
                .is_none(),
            "wrong-worker session_info must withhold the title"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn codex_state_names_retained_sessions_outside_the_followed_sources() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let mut writer = Store::open_collector(&db).unwrap();
        let home = scratch.0.join("codex");
        let sources = home.join("sessions");
        fs::create_dir_all(&sources).unwrap();
        let transcript = |session: &str| {
            format!(
                r#"{{"type":"session_meta","payload":{{"id":"{session}","cwd":"/work/{session}","source":"cli"}}}}"#,
            ) + "\n"
        };
        let seed_codex = |writer: &mut Store, name: &str, session: &str| {
            let path = sources.join(format!("{name}.jsonl"));
            let source = format!(
                "harness.codex.{}",
                &hash(path.to_str().unwrap().as_bytes())[..32]
            );
            let authorized = seed(writer, path, CODEX, &source, session, &transcript(session));
            (source, authorized)
        };
        let (newer_source, newer) = seed_codex(&mut writer, "newer", "newer");
        let (older_source, older) = seed_codex(&mut writer, "older", "older");
        let (index_source, index) = seed_codex(&mut writer, "index", "index");
        // Only the newest source is authorized. The older rows remain in saved
        // history and must still receive the labels Codex already recorded.
        assert_eq!(&newer.source_id, &newer_source);
        assert_eq!(older.source_root, sources.join("older.jsonl"));
        assert_eq!(index.source_root, sources.join("index.jsonl"));
        let state = home.join("state_5.sqlite");
        {
            let native = rusqlite::Connection::open(&state).unwrap();
            native
                .execute_batch(
                    "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT,
                       title TEXT, name TEXT, cwd TEXT, agent_nickname TEXT, agent_role TEXT,
                       agent_path TEXT, model_provider TEXT, updated_at_ms INTEGER,
                       first_user_message TEXT);",
                )
                .unwrap();
            native
                .execute(
                    "INSERT INTO threads VALUES
                       ('older', ?1, 'Retained background fix', NULL, '/work/older',
                        'Faraday', NULL, NULL, 'local', 1000, 'private body'),
                       ('newer', ?2, 'Current task', NULL, '/work/newer',
                        'Sartre', NULL, NULL, 'local', 2000, 'private body'),
                       ('index', ?3, 'private body', NULL, NULL,
                        NULL, NULL, NULL, NULL, 3000, 'private body')",
                    rusqlite::params![
                        older.source_root.to_str().unwrap(),
                        newer.source_root.to_str().unwrap(),
                        index.source_root.to_str().unwrap(),
                    ],
                )
                .unwrap();
        }
        fs::write(
            home.join("session_index.jsonl"),
            concat!(
                r#"{"id":"older","thread_name":"Stale duplicate","updated_at":"2026-11-23T10:00:00Z"}"#,
                "\n",
                r#"{"id":"index","thread_name":"Renamed from the native index","updated_at":"2026-11-23T10:00:00Z"}"#,
                "\n",
            ),
        )
        .unwrap();
        drop(writer);
        // Codex keeps thread metadata after it moves or removes the rollout.
        fs::remove_file(&older.source_root).unwrap();

        let store = Store::open_read_only(&db).unwrap();
        let page = store.query_sessions(&SessionQuery::latest(20)).unwrap();
        let authority = SourceAuthority {
            sources: vec![newer],
            codex_home: Some(home),
            follow: None,
            provider_display_names: Default::default(),
            roster_formats: Default::default(),
        };
        let loaded = load(Some(&store), &db, &page, Some(&authority));

        let older = &loaded[&(ExtensionId::parse(older_source).unwrap(), "older".into())];
        assert_eq!(older.title.as_deref(), Some("Retained background fix"));
        assert_eq!(older.agent_name.as_deref(), Some("Faraday"));
        assert_eq!(older.workspace.as_deref(), Some("/work/older"));
        // The index name wins only where no displayable state title exists.
        let index = &loaded[&(ExtensionId::parse(index_source).unwrap(), "index".into())];
        assert_eq!(
            index.title.as_deref(),
            Some("Renamed from the native index")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn codex_state_metadata_survives_missing_rollout_and_rejects_mismatched_source() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let mut writer = Store::open_collector(&db).unwrap();
        let home = scratch.0.join("codex");
        let sources = home.join("sessions");
        let member = sources.join("retained.jsonl");
        let id = format!(
            "harness.codex.{}",
            &hash(member.to_str().unwrap().as_bytes())[..32]
        );
        let transcript = concat!(
            r#"{"type":"session_meta","payload":{"id":"exact","cwd":"/work/retained","source":"cli"}}"#,
            "\n",
        );
        seed(&mut writer, member.clone(), CODEX, &id, "exact", transcript);
        fs::write(
            home.join("session_index.jsonl"),
            concat!(
                r#"{"id":"exact","thread_name":"Retained native task","updated_at":"2026-11-23T10:00:00Z"}"#,
                "\n",
            ),
        )
        .unwrap();
        let state = home.join("state_5.sqlite");
        {
            let native = rusqlite::Connection::open(&state).unwrap();
            native
                .execute_batch(
                    "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT,
                       title TEXT, name TEXT, cwd TEXT, agent_nickname TEXT, agent_role TEXT,
                       agent_path TEXT, model_provider TEXT, updated_at_ms INTEGER,
                       first_user_message TEXT);",
                )
                .unwrap();
            native
                .execute(
                    "INSERT INTO threads VALUES
                       ('exact', ?1, NULL, 'Retained native task', '/work/retained',
                        'Faraday', NULL, NULL, 'local', 1000, NULL)",
                    [member.to_str().unwrap()],
                )
                .unwrap();
        }
        drop(writer);

        let store = Store::open_read_only(&db).unwrap();
        let page = store.query_sessions(&SessionQuery::latest(20)).unwrap();
        let follow = serde_json::from_value(serde_json::json!({
            "codex_root": sources.clone(),
            "pi_root": scratch.0.join("pi"),
            "sessions_per_harness": 1,
        }))
        .unwrap();
        let authority = SourceAuthority {
            sources: Vec::new(),
            roster_formats: Default::default(),
            provider_display_names: Default::default(),
            codex_home: Some(home),
            follow: Some(follow),
        };
        let loaded = load(Some(&store), &db, &page, Some(&authority));
        let key = (ExtensionId::parse(id).unwrap(), "exact".into());
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[&key].title.as_deref(), Some("Retained native task"));
        assert_eq!(loaded[&key].agent_name.as_deref(), Some("Faraday"));
        assert_eq!(loaded[&key].workspace.as_deref(), Some("/work/retained"));

        fs::rename(&member, scratch.0.join("original.jsonl")).unwrap();
        fs::write(member, transcript).unwrap();
        let retained = load(Some(&store), &db, &page, Some(&authority));
        assert_eq!(
            retained[&key].title.as_deref(),
            Some("Retained native task")
        );
        assert_eq!(retained[&key].workspace.as_deref(), Some("/work/retained"));

        let native = rusqlite::Connection::open(&state).unwrap();
        native
            .execute(
                "UPDATE threads SET rollout_path=?1 WHERE id='exact'",
                [sources.join("different.jsonl").to_str().unwrap()],
            )
            .unwrap();
        drop(native);
        assert!(!load(Some(&store), &db, &page, Some(&authority)).contains_key(&key));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn codex_index_renames_only_the_bound_session_and_rejects_duplicate_and_replaced_sources() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let home = scratch.0.join("codex");
        let member = |name: &str| home.join("sessions").join(format!("{name}.jsonl"));
        let bound = seed(
            &mut store,
            member("bound"),
            CODEX,
            "harness.codex.bound",
            "exact",
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"exact\",\"cwd\":\"/work/alpha\",\"agent_nickname\":\"Scout\",\"model_provider\":\"native\"}}\n",
        );
        let one = seed(
            &mut store,
            member("one"),
            CODEX,
            "harness.codex.one",
            "same",
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"same\",\"cwd\":\"/work/one\"}}\n",
        );
        let two = seed(
            &mut store,
            member("two"),
            CODEX,
            "harness.codex.two",
            "same",
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"same\",\"cwd\":\"/work/two\"}}\n",
        );
        let index = home.join("session_index.jsonl");
        fs::write(&index, concat!(
            "{\"id\":\"exact\",\"thread_name\":\"First title\",\"updated_at\":\"2026-11-01T00:00:00Z\"}\n",
            "{\"id\":\"same\",\"thread_name\":\"Ambiguous title\",\"updated_at\":\"2026-11-01T00:00:00Z\"}\n",
            "{\"id\":\"foreign\",\"thread_name\":\"No retained link\",\"updated_at\":\"2026-11-01T00:00:00Z\"}\n",
        )).unwrap();
        let authority = SourceAuthority {
            sources: vec![bound, one, two],
            roster_formats: Default::default(),
            provider_display_names: Default::default(),
            codex_home: Some(home.clone()),
            follow: None,
        };
        let page = store.query_sessions(&SessionQuery::latest(20)).unwrap();
        let key =
            |source: &str, session: &str| (ExtensionId::parse(source).unwrap(), session.to_owned());
        let exact = key("harness.codex.bound", "exact");
        let first = load(Some(&store), &db, &page, Some(&authority));
        assert_eq!(first[&exact].title.as_deref(), Some("First title"));
        assert_eq!(first[&exact].agent_name.as_deref(), Some("Scout"));
        assert_eq!(first[&exact].model_provider.as_deref(), Some("native"));
        assert_eq!(first[&exact].workspace.as_deref(), Some("/work/alpha"));
        for (id, cwd) in [("one", "/work/one"), ("two", "/work/two")] {
            let row = &first[&key(&format!("harness.codex.{id}"), "same")];
            assert!(row.title.is_none());
            assert_eq!(row.workspace.as_deref(), Some(cwd));
        }
        assert!(first.keys().all(|key| key.1 != "foreign"));

        use std::fs::OpenOptions;
        use std::io::Write;
        OpenOptions::new().append(true).open(&index).unwrap().write_all(
            b"{\"id\":\"exact\",\"thread_name\":\"Renamed title\",\"updated_at\":\"2026-11-02T00:00:00Z\"}\n",
        ).unwrap();
        let renamed = load(Some(&store), &db, &page, Some(&authority));
        assert_eq!(renamed[&exact].title.as_deref(), Some("Renamed title"));
        assert_eq!(
            renamed.keys().collect::<Vec<_>>(),
            first.keys().collect::<Vec<_>>()
        );

        let duplicate_time = b"{\"id\":\"exact\",\"thread_name\":\"Conflict on same revision\",\"updated_at\":\"2026-11-02T00:00:00Z\"}\n";
        OpenOptions::new()
            .append(true)
            .open(&index)
            .unwrap()
            .write_all(duplicate_time)
            .unwrap();
        assert!(
            load(Some(&store), &db, &page, Some(&authority))[&exact]
                .title
                .is_none()
        );

        let replacement = scratch.0.join("other-history.sqlite");
        let mut other = Store::open_collector(&replacement).unwrap();
        other.ensure_history_identity().unwrap();
        assert!(load(Some(&store), &replacement, &page, Some(&authority)).is_empty());
        assert!(load(Some(&store), &db, &page, None).is_empty());
        assert!(load(None, &db, &page, Some(&authority)).is_empty());
        fs::rename(member("bound"), member("old")).unwrap();
        fs::copy(member("old"), member("bound")).unwrap();
        assert!(!load(Some(&store), &db, &page, Some(&authority)).contains_key(&exact));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn claude_first_request_is_only_an_opt_in_label_and_explicit_titles_win() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let source = seed(
            &mut store,
            scratch.0.join("claude-inferred.jsonl"),
            CLAUDE,
            "harness.claude.inferred",
            "exact",
            "{\"type\":\"user\",\"sessionId\":\"exact\",\"cwd\":\"/work/task\",\"message\":{\"role\":\"user\",\"content\":\"are there uncommitted changes in main ?\"}}\n",
        );
        let authority = SourceAuthority {
            sources: vec![source],
            codex_home: None,
            follow: None,
            roster_formats: Default::default(),
            provider_display_names: Default::default(),
        };
        let page = store.query_sessions(&SessionQuery::latest(20)).unwrap();
        let key = (
            ExtensionId::parse("harness.claude.inferred").unwrap(),
            "exact".into(),
        );
        let hidden = load(Some(&store), &db, &page, Some(&authority));
        assert!(hidden[&key].title.is_none());
        TEST_INFER.set(true);
        assert_eq!(
            inferred_prompt_title(&serde_json::json!(
                "are there uncommitted changes in main ?"
            ))
            .as_deref(),
            Some("Uncommitted changes in main")
        );
        let shown = load(Some(&store), &db, &page, Some(&authority));
        assert_eq!(
            shown[&key].title.as_deref(),
            Some("Uncommitted changes in main")
        );
        TEST_INFER.set(false);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn claude_explicit_records_stay_scoped_and_saved_task_and_project_take_precedence() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let source = seed(
            &mut store,
            scratch.0.join("claude.jsonl"),
            CLAUDE,
            "harness.claude.main",
            "exact",
            concat!(
                "{\"type\":\"user\",\"sessionId\":\"exact\",\"cwd\":\"/work/native\",\"message\":{\"content\":\"Prompt must never label roster\"}}\n",
                "{\"type\":\"custom-title\",\"sessionId\":\"exact\",\"customTitle\":\"First Claude name\"}\n",
                "{\"type\":\"custom-title\",\"sessionId\":\"exact\",\"customTitle\":\"Renamed Claude work\"}\n",
                "{\"type\":\"agent-name\",\"sessionId\":\"exact\",\"agentName\":\"Claude primary\"}\n",
                "{\"type\":\"agent-name\",\"sessionId\":\"other\",\"agentName\":\"Wrong session\"}\n",
                "{\"type\":\"agent-name\",\"sessionId\":\"exact\",\"agentId\":\"worker\",\"agentName\":\"Wrong worker\",\"cwd\":\"/other/worker\"}\n",
            ),
        );
        let source_path = source.source_root.clone();
        let authority = SourceAuthority {
            sources: vec![source],
            codex_home: None,
            follow: None,
            roster_formats: Default::default(),
            provider_display_names: Default::default(),
        };
        let projected = super::super::super::load_session_catalog_with_sources(
            &store,
            &db,
            None,
            Some(&authority),
        )
        .unwrap();
        let row = &projected.sessions[0];
        assert_eq!(row.task_title.as_deref(), Some("Renamed Claude work"));
        assert_eq!(
            row.native_context.as_ref().unwrap().agent_name.as_deref(),
            Some("Claude primary")
        );
        assert_eq!(row.project_path.as_deref(), Some("/work/native"));
        assert_eq!(
            row.project_origin,
            Some(agenturm_ui::ProjectOrigin::NativeRecordedWorkspace)
        );

        let ledger = WorkspaceLedger::open(&db).unwrap();
        let saved = ledger
            .create_task(
                Some(&WorkspaceAnchor {
                    harness_id: ExtensionId::parse("harness.claude.main").unwrap(),
                    session_id: "exact".into(),
                    worker_id: None,
                    turn_id: None,
                }),
                "Operator title",
                "private note",
            )
            .unwrap();
        assert!(
            ledger
                .save_task_workspace_snapshot(
                    saved.id,
                    &WorkspaceGitSnapshot {
                        repository_root: "/operator/project".into(),
                        branch: None,
                        head_commit: None,
                        staged_changes: 0,
                        unstaged_changes: 0,
                        untracked_files: 0,
                        captured_at_unix_ns: 1,
                    }
                )
                .unwrap()
        );
        let current = super::super::super::load_session_catalog_with_sources(
            &store,
            &db,
            None,
            Some(&authority),
        )
        .unwrap();
        let row = &current.sessions[0];
        assert_eq!(row.task_title.as_deref(), Some("Operator title"));
        assert_eq!(row.project_path.as_deref(), Some("/operator/project"));
        assert_eq!(
            row.project_origin,
            Some(agenturm_ui::ProjectOrigin::OperatorTaskWorkspace)
        );
        let rewritten = fs::read_to_string(&source_path)
            .unwrap()
            .replace("Renamed Claude work", "Modified Claude work");
        fs::write(&source_path, rewritten).unwrap();
        let page = store.query_sessions(&SessionQuery::latest(20)).unwrap();
        assert!(load(Some(&store), &db, &page, Some(&authority)).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn claude_file_history_prelude_requires_committed_identity_and_metadata() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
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
        let source = seed(
            &mut store,
            scratch.0.join("prefixed.jsonl"),
            CLAUDE,
            "harness.claude.prefixed",
            "exact",
            &format!("{prelude}{user}{title}"),
        );
        let invalid_prelude = seed(
            &mut store,
            scratch.0.join("invalid.jsonl"),
            CLAUDE,
            "harness.claude.invalid",
            "exact",
            &format!(
                "{}{user}{title}",
                prelude.replacen(
                    r#""messageId":"snapshot-anchor""#,
                    r#""messageId":"different""#,
                    1
                ),
            ),
        );
        let path = source.source_root.clone();
        let authority = SourceAuthority {
            sources: vec![source, invalid_prelude],
            roster_formats: Default::default(),
            provider_display_names: Default::default(),
            codex_home: None,
            follow: None,
        };
        let page = store.query_sessions(&SessionQuery::latest(20)).unwrap();
        let projected = load(Some(&store), &db, &page, Some(&authority));
        assert_eq!(projected.len(), 1);
        let metadata = &projected[&(
            ExtensionId::parse("harness.claude.prefixed").unwrap(),
            "exact".into(),
        )];
        assert_eq!(metadata.title.as_deref(), Some("Explicit task title"));
        assert_eq!(metadata.workspace.as_deref(), Some("/work/verified"));

        // Same physical first line, inode, and size. Changing row two's
        // workspace must still invalidate the entire context projection.
        fs::write(
            path,
            format!(
                "{prelude}{}{title}",
                user.replace("/work/verified", "/work/tampered")
            ),
        )
        .unwrap();
        assert!(load(Some(&store), &db, &page, Some(&authority)).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn claude_ai_title_names_the_session_and_an_explicit_rename_wins() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let user = concat!(
            r#"{"type":"user","sessionId":"exact","cwd":"/work/titled","message":{"content":"Private prompt"}}"#,
            "\n",
        );
        let ai = concat!(
            r#"{"type":"ai-title","sessionId":"exact","aiTitle":"Trace navigation latency"}"#,
            "\n",
        );
        let renamed = concat!(
            r#"{"type":"custom-title","sessionId":"exact","customTitle":"Agents column padding"}"#,
            "\n",
        );
        let ai_only = seed(
            &mut store,
            scratch.0.join("ai-title.jsonl"),
            CLAUDE,
            "harness.claude.ai",
            "exact",
            &format!("{user}{ai}"),
        );
        // The AI title may be rewritten after an explicit rename; the rename
        // still owns the displayed name.
        let renamed_after = seed(
            &mut store,
            scratch.0.join("renamed.jsonl"),
            CLAUDE,
            "harness.claude.renamed",
            "exact",
            &format!("{user}{renamed}{ai}"),
        );
        let authority = SourceAuthority {
            sources: vec![ai_only, renamed_after],
            codex_home: None,
            follow: None,
            roster_formats: Default::default(),
            provider_display_names: Default::default(),
        };
        let page = store.query_sessions(&SessionQuery::latest(20)).unwrap();
        let projected = load(Some(&store), &db, &page, Some(&authority));
        let title = |source: &str| {
            projected[&(ExtensionId::parse(source).unwrap(), "exact".into())]
                .title
                .as_deref()
        };
        assert_eq!(title("harness.claude.ai"), Some("Trace navigation latency"));
        assert_eq!(
            title("harness.claude.renamed"),
            Some("Agents column padding")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn oversized_claude_history_keeps_authenticated_header_and_reports_partial_title_coverage() {
        let scratch = Scratch::new();
        let db = scratch.0.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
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
        let source = seed(
            &mut store,
            scratch.0.join("large.jsonl"),
            CLAUDE,
            "harness.claude.large",
            "exact",
            &transcript,
        );
        let authority = SourceAuthority {
            sources: vec![source],
            codex_home: None,
            follow: None,
            roster_formats: Default::default(),
            provider_display_names: Default::default(),
        };
        let catalog = super::super::super::load_session_catalog_with_sources(
            &store,
            &db,
            None,
            Some(&authority),
        )
        .unwrap();
        assert_eq!(
            catalog.sessions[0].project_path.as_deref(),
            Some("/work/header-only")
        );
        assert!(catalog.sessions[0].task_title.is_none());
        assert!(
            catalog
                .notice
                .as_deref()
                .unwrap()
                .contains("Native title coverage is partial")
        );
    }

    #[test]
    fn native_labels_truncate_without_cutting_a_grapheme_and_paths_reject_control_text() {
        let long = "界e\u{301}".repeat(70);
        let title = label(Some(&long)).unwrap();
        assert!(title.len() <= 256 && title.ends_with('…'));
        assert!(long.starts_with(title.trim_end_matches('…')));
        assert!(label(Some("bad\x1b[31m")).is_none());
        assert!(workspace(Some("/../path")).is_none());
        assert!(workspace(Some("/work/unsafe\u{202e}")).is_none());
    }
}
