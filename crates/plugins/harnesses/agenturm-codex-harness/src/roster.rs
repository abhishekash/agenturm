//! Bounded Codex session roster metadata parsing and typed projection.
//!
//! This module is pure: it never opens files, SQLite databases, Agenturm
//! history or companion paths. The host (D-010 composition) verifies source
//! authority, committed rollout headers, bounded `session_index.jsonl` bytes,
//! companion freshness and the D-008 read-only SQLite metadata lookup, then
//! passes those authorized inputs here. Rich metadata stays typed instead of
//! being flattened into the narrower per-file `SessionLabel` seam.

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use unicode_segmentation::UnicodeSegmentation;

/// Maximum verified rollout header frame accepted by [`parse_rollout_header`].
pub const MAX_HEADER_BYTES: usize = 256 * 1024;
/// Maximum authorized `session_index.jsonl` byte length.
pub const MAX_INDEX_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum single `session_index.jsonl` record length including its newline.
pub const MAX_INDEX_RECORD_BYTES: usize = 4096;
/// Maximum native metadata field length accepted from state or headers.
pub const MAX_FIELD_BYTES: usize = 4096;
const MAX_TITLE_BYTES: usize = 256;
const MAX_WORKSPACE_BYTES: usize = 1024;
const MAX_PATH_BYTES: usize = 4096;
const MAX_ID_BYTES: usize = 200;

/// Identity fields parsed from a committed Codex `session_meta` header.
///
/// `session_id` is the thread ID from `payload.id`; `session_root_id` is the
/// root conversation ID from `payload.session_id` when present, and
/// `worker_id` matches the observation identity convention (a subagent thread
/// carries its own thread ID as its worker anchor).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RolloutHeader {
    pub session_id: String,
    pub session_root_id: String,
    pub worker_id: Option<String>,
    pub workspace: Option<String>,
    pub model_provider: Option<String>,
    pub agent_nickname: Option<String>,
    pub agent_role: Option<String>,
    pub agent_path: Option<String>,
}

/// Selected Codex state row, mirroring `agenturm_store::CodexThreadMetadata`.
///
/// The host maps the D-008 read-only SQLite result into this type; this crate
/// deliberately has no dependency on `agenturm-store` and never reads SQLite.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StateThreadMetadata {
    pub rollout_path: Option<String>,
    pub title: Option<String>,
    pub name: Option<String>,
    pub cwd: Option<String>,
    pub agent_nickname: Option<String>,
    pub agent_role: Option<String>,
    pub agent_path: Option<String>,
    pub model_provider: Option<String>,
    pub updated_at_ms: Option<i64>,
}

/// One unambiguous displayable title from the bounded native session index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    pub updated_at_ms: i64,
    pub title: String,
}

/// Bounded lookup of requested IDs from `session_index.jsonl`.
///
/// Ambiguous rows (same timestamp, conflicting names), invalid rows, foreign
/// IDs and titles rejected by display sanitization are absent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionIndex {
    entries: BTreeMap<String, IndexEntry>,
}

impl SessionIndex {
    pub fn get(&self, session_id: &str) -> Option<&IndexEntry> {
        self.entries.get(session_id)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Exact source/session/worker path preserved through parsing and projection.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SessionOwner {
    pub source_id: String,
    pub session_id: String,
    pub worker_id: Option<String>,
}

/// One observed Codex roster row with host-authorized bindings.
///
/// `rollout_path` is the normalized, authorized rollout member path when the
/// host has one. `header` is `Some` only for a committed, verified rollout
/// header parsed by [`parse_rollout_header`]. `native_updated_at_unix_ns` is
/// the host-verified file clock fallback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedCodexRow {
    pub owner: SessionOwner,
    pub rollout_path: Option<PathBuf>,
    pub header: Option<RolloutHeader>,
    pub native_updated_at_unix_ns: Option<u64>,
}

/// Provenance of the resolved display title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TitleSource {
    /// Explicit Codex state `name` column.
    StateName,
    /// Verified explicit Codex state `title` column.
    StateTitle,
    /// Bounded `session_index.jsonl` rename.
    Index,
}

/// Typed rich metadata projected for one exact [`SessionOwner`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexSessionMetadata {
    pub title: Option<String>,
    pub workspace: Option<String>,
    pub agent_name: Option<String>,
    pub agent_role: Option<String>,
    pub agent_path: Option<String>,
    pub model_provider: Option<String>,
    pub updated_at_unix_ns: Option<u64>,
    pub partial_title: bool,
    pub title_source: Option<TitleSource>,
}

/// Authorized inputs assembled by the host for one pinned roster page.
pub struct CodexProjectionInput<'a> {
    /// Exact authorized Codex home directory, normalized by this module. State
    /// and index metadata are never consulted when this is absent or unsafe.
    pub authorized_home: Option<&'a Path>,
    /// Every session on the pinned page (all providers and sources) for exact
    /// page-wide ambiguity checks.
    pub page: &'a [SessionOwner],
    /// Codex rows on the pinned page with their host-verified bindings.
    pub rows: &'a [ObservedCodexRow],
    /// D-008 selected state rows keyed by requested session ID.
    pub state: &'a BTreeMap<String, StateThreadMetadata>,
    /// Freshly parsed bounded native session index, when authorized.
    pub index: Option<&'a SessionIndex>,
}

#[derive(Deserialize)]
struct RawHeader {
    #[serde(rename = "type")]
    kind: String,
    payload: RawHeaderPayload,
}

#[derive(Deserialize)]
struct RawHeaderPayload {
    id: String,
    session_id: Option<Value>,
    cwd: Option<Value>,
    model_provider: Option<Value>,
    agent_nickname: Option<Value>,
    agent_role: Option<Value>,
    agent_path: Option<Value>,
}

#[derive(Deserialize)]
struct RawIndexRow {
    id: String,
    thread_name: Option<String>,
    updated_at: String,
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ID_BYTES
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

fn header_string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|value| value.len() <= MAX_FIELD_BYTES)
        .map(str::to_owned)
}

fn safe_display(value: &str) -> bool {
    !value.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            )
    })
}

fn label(value: Option<&str>) -> Option<String> {
    let value = value?;
    if value.len() > MAX_FIELD_BYTES {
        return None;
    }
    let value = value.trim();
    if value.is_empty() || !safe_display(value) {
        return None;
    }
    if value.len() <= MAX_TITLE_BYTES {
        return Some(value.to_owned());
    }
    let end = value
        .grapheme_indices(true)
        .map(|(offset, grapheme)| offset + grapheme.len())
        .take_while(|end| *end <= MAX_TITLE_BYTES - '…'.len_utf8())
        .last()?;
    Some(format!("{}…", &value[..end]))
}

fn workspace(value: Option<&str>) -> Option<String> {
    let value = value?;
    if value.len() > MAX_FIELD_BYTES {
        return None;
    }
    let path = Path::new(value);
    if value.len() > MAX_WORKSPACE_BYTES
        || !path.is_absolute()
        || path.components().any(|part| part == Component::ParentDir)
        || !safe_display(value)
    {
        return None;
    }
    Some(value.to_owned())
}

fn millis_ns(value: Option<i64>) -> Option<u64> {
    value
        .and_then(|ms| u64::try_from(ms).ok())
        .and_then(|ms| ms.checked_mul(1_000_000))
}

/// Parse a committed Codex rollout header frame (`session_meta`).
///
/// Returns `None` unless the frame is within `MAX_HEADER_BYTES`, has the
/// `session_meta` type, carries valid thread/root identifiers and tolerates
/// optional malformed metadata by omitting only the affected display field.
pub fn parse_rollout_header(raw: &[u8]) -> Option<RolloutHeader> {
    if raw.is_empty() || raw.len() > MAX_HEADER_BYTES {
        return None;
    }
    let header: RawHeader = serde_json::from_slice(raw).ok()?;
    if header.kind != "session_meta" {
        return None;
    }
    let payload = header.payload;
    if !valid_identifier(&payload.id) {
        return None;
    }
    let root = payload
        .session_id
        .as_ref()
        .and_then(Value::as_str)
        .unwrap_or(&payload.id)
        .to_owned();
    if !valid_identifier(&root) {
        return None;
    }
    let worker_id = (root != payload.id).then(|| payload.id.clone());
    Some(RolloutHeader {
        worker_id,
        session_root_id: root,
        workspace: workspace(header_string(payload.cwd.as_ref()).as_deref()),
        model_provider: label(header_string(payload.model_provider.as_ref()).as_deref()),
        agent_nickname: label(header_string(payload.agent_nickname.as_ref()).as_deref()),
        agent_role: label(header_string(payload.agent_role.as_ref()).as_deref()),
        agent_path: label(header_string(payload.agent_path.as_ref()).as_deref()),
        session_id: payload.id,
    })
}

fn next_line(input: &mut &[u8], line: &mut Vec<u8>, limit: usize) -> Option<usize> {
    line.clear();
    if input.is_empty() {
        return Some(0);
    }
    let window = &input[..input.len().min(limit)];
    let newline = window.iter().position(|byte| *byte == b'\n')?;
    let count = newline + 1;
    line.extend_from_slice(&input[..count]);
    *input = &input[count..];
    Some(count)
}

/// Parse bounded `session_index.jsonl` bytes for requested session IDs only.
///
/// The entire index is discarded when it exceeds `MAX_INDEX_BYTES`, contains a
/// line longer than `MAX_INDEX_RECORD_BYTES`, or ends in an incomplete record.
/// Malformed JSON/timestamps are ignored. For duplicate IDs, the strictly newer
/// `updated_at` wins; equal timestamps with different display titles are
/// ambiguous and produce no entry.
pub fn parse_session_index(raw: &[u8], requested: &BTreeSet<String>) -> Option<SessionIndex> {
    if raw.len() as u64 > MAX_INDEX_BYTES {
        return None;
    }
    let mut remaining = raw;
    let mut line = Vec::new();
    let mut merged = BTreeMap::<String, (i64, Option<String>)>::new();
    loop {
        let count = next_line(&mut remaining, &mut line, MAX_INDEX_RECORD_BYTES)?;
        if count == 0 {
            break;
        }
        let Ok(row) = serde_json::from_slice::<RawIndexRow>(&line) else {
            continue;
        };
        if !requested.contains(&row.id) {
            continue;
        }
        let Ok(updated) = OffsetDateTime::parse(&row.updated_at, &Rfc3339) else {
            continue;
        };
        let Ok(updated_ms) = i64::try_from(updated.unix_timestamp_nanos() / 1_000_000) else {
            continue;
        };
        let title = label(row.thread_name.as_deref());
        match merged.entry(row.id) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert((updated_ms, title));
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                let previous = entry.get_mut();
                if updated_ms > previous.0 {
                    *previous = (updated_ms, title);
                } else if updated_ms == previous.0 && title != previous.1 {
                    previous.1 = None;
                }
            }
        }
    }
    Some(SessionIndex {
        entries: merged
            .into_iter()
            .filter_map(|(id, (updated_at_ms, title))| {
                title.map(|title| {
                    (
                        id,
                        IndexEntry {
                            updated_at_ms,
                            title,
                        },
                    )
                })
            })
            .collect(),
    })
}

/// Lexically normalize an absolute rollout path without touching the filesystem.
///
/// Repeated separators and `.` components are removed; relative paths, `..`,
/// control/bidi text and oversized paths are rejected.
pub fn normalize_rollout_path(raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw.len() > MAX_PATH_BYTES || !raw.starts_with('/') || !safe_display(raw) {
        return None;
    }
    let mut parts = Vec::new();
    for part in raw.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return None;
        }
        parts.push(part);
    }
    if parts.is_empty() {
        return None;
    }
    let mut normalized = String::from("/");
    normalized.push_str(&parts.join("/"));
    Some(PathBuf::from(normalized))
}

fn normalize_path(path: &Path) -> Option<PathBuf> {
    normalize_rollout_path(path.to_str()?)
}

/// Deterministic host source identity for one normalized Codex rollout path.
///
/// This matches the existing `harness.codex.<128-bit sha256 path prefix>`
/// convention used to recover retained state metadata when the raw rollout is
/// missing. Hosts that already hold an explicit source binding may pass a
/// verified `ObservedCodexRow::rollout_path` instead.
pub fn rollout_source_id(path: &Path) -> Option<String> {
    let normalized = normalize_path(path)?;
    let digest = Sha256::digest(normalized.to_str()?.as_bytes());
    let prefix: [u8; 16] = digest[..16].try_into().ok()?;
    Some(format!(
        "harness.codex.{:032x}",
        u128::from_be_bytes(prefix)
    ))
}

fn header_matches_owner(header: &RolloutHeader, owner: &SessionOwner) -> bool {
    header.session_id == owner.session_id
        && owner
            .worker_id
            .as_ref()
            .is_none_or(|worker| header.worker_id.as_ref() == Some(worker))
}

fn state_title(state: &StateThreadMetadata) -> Option<(String, TitleSource)> {
    if let Some(name) = label(state.name.as_deref()) {
        return Some((name, TitleSource::StateName));
    }
    label(state.title.as_deref()).map(|title| (title, TitleSource::StateTitle))
}

/// Project rich typed Codex metadata for the given authorized page inputs.
///
/// Precedence follows the tested Linux behavior:
/// - A verified rollout header supplies its own workspace, agent and provider
///   fields only when its session ID matches the row owner (and its worker
///   anchor matches when the owner pins one).
/// - State `name` wins over state `title`; state fields override header fields.
/// - A newer unambiguous index rename overrides a header-bound state title; an
///   absent header-bound state row may take an unambiguous index title.
/// - Retained missing-rollout rows require a state row whose normalized
///   `rollout_path` is under the authorized home's `sessions` directory and
///   whose derived source ID matches the row source ID. Their explicit state
///   title is never overridden by the index; only an absent state title may use
///   a page-unique index name.
/// - Foreign owners, mismatched rollout paths and page-wide duplicate IDs never
///   borrow another source/session's label.
pub fn project_codex_sessions(
    input: &CodexProjectionInput<'_>,
) -> BTreeMap<SessionOwner, CodexSessionMetadata> {
    let mut result = BTreeMap::new();
    let authorized_home = input.authorized_home.and_then(normalize_path);
    let mut candidate_scopes = BTreeMap::<&str, usize>::new();
    for row in input.rows {
        if let Some(header) = &row.header {
            *candidate_scopes
                .entry(header.session_id.as_str())
                .or_default() += 1;
        }
    }
    let mut page_counts = BTreeMap::<&str, usize>::new();
    for owner in input.page {
        *page_counts.entry(owner.session_id.as_str()).or_default() += 1;
    }

    for row in input.rows {
        if let Some(header) = &row.header {
            if !header_matches_owner(header, &row.owner) {
                // A mismatched rollout header never relabels this owner, and a
                // rejected owner never falls through to state/index projection.
                continue;
            }
            let mut metadata = CodexSessionMetadata {
                workspace: header.workspace.clone(),
                agent_name: header.agent_nickname.clone(),
                agent_role: header.agent_role.clone(),
                agent_path: header.agent_path.clone(),
                model_provider: header.model_provider.clone(),
                updated_at_unix_ns: row.native_updated_at_unix_ns,
                ..Default::default()
            };
            let row_path = row.rollout_path.as_deref().and_then(normalize_path);
            let in_home = authorized_home.as_ref().is_some_and(|home| {
                let sessions_root = home.join("sessions");
                row_path
                    .as_ref()
                    .is_some_and(|path| path.starts_with(&sessions_root))
            });
            let state_row = in_home
                .then(|| input.state.get(&row.owner.session_id))
                .flatten();
            let exact = state_row.filter(|state| {
                state
                    .rollout_path
                    .as_deref()
                    .and_then(normalize_rollout_path)
                    .as_ref()
                    == row_path.as_ref()
            });
            if let Some(state) = exact {
                if let Some((title, source)) = state_title(state) {
                    metadata.title = Some(title);
                    metadata.title_source = Some(source);
                }
                metadata.agent_name =
                    label(state.agent_nickname.as_deref()).or(metadata.agent_name);
                metadata.agent_role = label(state.agent_role.as_deref()).or(metadata.agent_role);
                metadata.agent_path = label(state.agent_path.as_deref()).or(metadata.agent_path);
                metadata.model_provider =
                    label(state.model_provider.as_deref()).or(metadata.model_provider);
                metadata.workspace = workspace(state.cwd.as_deref()).or(metadata.workspace);
                metadata.updated_at_unix_ns =
                    millis_ns(state.updated_at_ms).or(metadata.updated_at_unix_ns);
            }
            if in_home
                && let Some(index) = input.index
                && candidate_scopes.get(row.owner.session_id.as_str()) == Some(&1)
                && (state_row.is_none() || exact.is_some())
                && let Some(entry) = index.get(&row.owner.session_id)
                && (metadata.title.is_none()
                    || exact
                        .and_then(|state| state.updated_at_ms)
                        .is_some_and(|state_ms| entry.updated_at_ms > state_ms))
            {
                metadata.title = Some(entry.title.clone());
                metadata.title_source = Some(TitleSource::Index);
            }
            result.insert(row.owner.clone(), metadata);
            continue;
        }

        // Retained missing-rollout rows: the state row must bind to an
        // authorized home and exact historical source identity.
        let state_row = authorized_home.as_ref().and_then(|home| {
            let sessions_root = home.join("sessions");
            let row_path = row.rollout_path.as_deref().and_then(normalize_path);
            input.state.get(&row.owner.session_id).filter(|state| {
                let Some(state_path) = state
                    .rollout_path
                    .as_deref()
                    .and_then(normalize_rollout_path)
                else {
                    return false;
                };
                if !state_path.starts_with(&sessions_root) {
                    return false;
                }
                if let Some(row_path) = row_path.as_ref()
                    && *row_path != state_path
                {
                    return false;
                }
                rollout_source_id(&state_path).as_deref() == Some(row.owner.source_id.as_str())
            })
        });
        let Some(state) = state_row else {
            continue;
        };
        let mut metadata = CodexSessionMetadata {
            agent_name: label(state.agent_nickname.as_deref()),
            agent_role: label(state.agent_role.as_deref()),
            agent_path: label(state.agent_path.as_deref()),
            model_provider: label(state.model_provider.as_deref()),
            workspace: workspace(state.cwd.as_deref()),
            updated_at_unix_ns: millis_ns(state.updated_at_ms),
            ..Default::default()
        };
        if let Some((title, source)) = state_title(state) {
            metadata.title = Some(title);
            metadata.title_source = Some(source);
        }
        if metadata.title.is_none()
            && page_counts.get(row.owner.session_id.as_str()).copied() == Some(1)
            && let Some(index) = input.index
            && let Some(entry) = index.get(&row.owner.session_id)
        {
            metadata.title = Some(entry.title.clone());
            metadata.title_source = Some(TitleSource::Index);
        }
        if metadata.title.is_some()
            || metadata.workspace.is_some()
            || metadata.agent_name.is_some()
            || metadata.agent_role.is_some()
            || metadata.agent_path.is_some()
            || metadata.model_provider.is_some()
            || metadata.updated_at_unix_ns.is_some()
        {
            result.insert(row.owner.clone(), metadata);
        }
    }
    result
}
