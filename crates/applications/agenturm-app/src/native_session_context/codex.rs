//! Host-only registered page projection for Codex native roster metadata.
//!
//! The Codex harness owns format parsing and typed projection. This host
//! module owns the authorized Codex home, bounded no-follow header/index reads,
//! the D-008/D-008B read-only state snapshot and delivery-time revalidation,
//! exact owner keys, page-wide duplicate handling and retained missing-rollout
//! binding. Generic host code selects this page projection through the
//! registration table by format/default plugin; it contains no Codex branch.

use super::registered::{PageRegistration, PageRequest, PageRevalidator};
use super::shared::{label, workspace};
use super::{NativeContext, SessionKey, page_worker_id};
use agenturm_codex_harness::{
    CodexProjectionInput, ObservedCodexRow, RolloutHeader, SessionIndex, SessionOwner,
    StateThreadMetadata, normalize_rollout_path, parse_rollout_header, parse_session_index,
    project_codex_sessions,
};
use agenturm_jsonl_source::cursor_proof;
use agenturm_kernel::ExtensionId;
use agenturm_store::{FileIdentity, RegularFile, Store};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const DEFAULT_PLUGIN: &str = "example.rust-codex-harness";
const FORMAT: &str = "codex-rollout/1";
const MAX_HEADER_BYTES: usize = agenturm_codex_harness::MAX_HEADER_BYTES;
const MAX_INDEX_BYTES: u64 = agenturm_codex_harness::MAX_INDEX_BYTES;
const MAX_REQUESTED_IDS: usize = 256;

pub(super) const CODEX_PAGE: PageRegistration = PageRegistration {
    format: FORMAT,
    default_plugin: DEFAULT_PLUGIN,
    collect,
};

#[derive(Clone)]
struct SourceProof {
    source_id: String,
    path: PathBuf,
    device: u64,
    inode: u64,
    offset: u64,
    generation: String,
    header_digest: String,
    header: Vec<u8>,
}

#[derive(Clone)]
struct CollectedSource {
    header: RolloutHeader,
    proof: SourceProof,
    clock: Option<u64>,
}

#[derive(Clone)]
struct IndexProof {
    path: PathBuf,
    identity: FileIdentity,
}

struct CodexPageGroup {
    authorized_home: Option<PathBuf>,
    page: Vec<SessionOwner>,
    rows: Vec<ObservedCodexRow>,
    state: BTreeMap<String, StateThreadMetadata>,
    state_proof: Option<agenturm_store::CodexStateProof>,
    index: Option<SessionIndex>,
    index_proof: Option<IndexProof>,
    source_proofs: Vec<SourceProof>,
}

impl PageRevalidator for CodexPageGroup {
    fn deliver(self: Box<Self>, current: &Store, out: &mut BTreeMap<SessionKey, NativeContext>) {
        let state_revalidated = self
            .state_proof
            .as_ref()
            .is_none_or(agenturm_store::CodexStateProof::revalidate);
        let index_revalidated = self.index_proof.as_ref().is_none_or(index_current);
        let source_status: BTreeMap<&str, bool> = self
            .source_proofs
            .iter()
            .map(|proof| (proof.source_id.as_str(), source_current(current, proof)))
            .collect();
        let empty_state = BTreeMap::new();
        let projected = project(
            self.authorized_home.as_deref(),
            &self.page,
            &self.rows,
            if state_revalidated {
                &self.state
            } else {
                &empty_state
            },
            if index_revalidated {
                self.index.as_ref()
            } else {
                None
            },
        );
        for (owner, metadata) in projected {
            if source_status.get(owner.source_id.as_str()) == Some(&false) {
                continue;
            }
            let Ok(source) = ExtensionId::parse(&owner.source_id) else {
                continue;
            };
            let context = NativeContext {
                title: label(metadata.title.as_deref()),
                inferred_title: None,
                workspace: workspace(metadata.workspace.as_deref()),
                agent_name: label(metadata.agent_name.as_deref()),
                agent_role: label(metadata.agent_role.as_deref()),
                agent_path: label(metadata.agent_path.as_deref()),
                model_provider: label(metadata.model_provider.as_deref()),
                partial_title: metadata.partial_title,
                native_updated_at_unix_ns: metadata.updated_at_unix_ns,
            };
            out.insert(
                SessionKey::new(source, owner.session_id, owner.worker_id),
                context,
            );
        }
    }
}

fn matches_plugin(request: &PageRequest<'_>, plugin_id: &str) -> bool {
    match request
        .authority
        .roster_formats
        .get(plugin_id)
        .map(AsRef::as_ref)
    {
        Some(format) => format == FORMAT,
        None => plugin_id == DEFAULT_PLUGIN,
    }
}

fn collect(request: &PageRequest<'_>) -> Option<Box<dyn PageRevalidator>> {
    let page: Vec<SessionOwner> = request
        .page
        .sessions
        .iter()
        .map(|session| SessionOwner {
            source_id: session.harness_id.as_str().to_owned(),
            session_id: session.session_id.clone(),
            worker_id: page_worker_id(session),
        })
        .collect();
    let sources: BTreeMap<&str, &crate::discovery::AuthorizedSource> = request
        .sources
        .iter()
        .map(|source| (source.source_id.as_str(), source))
        .collect();
    let mut rows = Vec::with_capacity(page.len());
    let mut source_proofs = Vec::new();
    let mut source_cache = BTreeMap::<String, Option<CollectedSource>>::new();
    for session in &request.page.sessions {
        let source_id = session.harness_id.as_str();
        let bound = sources.get(source_id).copied();
        if let Some(source) = bound
            && !matches_plugin(request, &source.plugin_id)
        {
            // A source bound to another provider is never opened or projected
            // as Codex metadata, even when its session ID collides.
            continue;
        }
        let owner = SessionOwner {
            source_id: source_id.to_owned(),
            session_id: session.session_id.clone(),
            worker_id: page_worker_id(session),
        };
        if let Some(source) = bound {
            let collected = source_cache
                .entry(source_id.to_owned())
                .or_insert_with(|| read_source(request.store, source));
            if let Some(collected) = collected {
                if source_proofs
                    .iter()
                    .all(|proof: &SourceProof| proof.source_id != source_id)
                {
                    source_proofs.push(collected.proof.clone());
                }
                rows.push(ObservedCodexRow {
                    owner,
                    rollout_path: normalize_rollout_path(&source.source_root.to_string_lossy()),
                    header: Some(collected.header.clone()),
                    native_updated_at_unix_ns: collected.clock,
                });
            } else {
                // A bound source that cannot supply a committed header remains
                // eligible only for exact retained missing-rollout binding from
                // the authorized state database.
                rows.push(ObservedCodexRow {
                    owner,
                    rollout_path: normalize_rollout_path(&source.source_root.to_string_lossy()),
                    header: None,
                    native_updated_at_unix_ns: None,
                });
            }
            continue;
        }
        // Unbound page rows remain candidates only for retained missing-rollout
        // binding by exact derived Codex source identity in the harness.
        rows.push(ObservedCodexRow {
            owner,
            rollout_path: None,
            header: None,
            native_updated_at_unix_ns: None,
        });
    }
    if rows.is_empty() {
        return None;
    }
    let requested: BTreeSet<String> = rows
        .iter()
        .map(|row| row.owner.session_id.clone())
        .collect();
    let bounded_ids = requested.len() <= MAX_REQUESTED_IDS;
    let authorized_home = request.authority.codex_home.clone();
    let (state, state_proof) = if bounded_ids {
        match authorized_home.as_deref().and_then(|home| {
            agenturm_store::read_codex_state_snapshot(&home.join("state_5.sqlite"), &requested)
        }) {
            Some(snapshot) => {
                let (proof, metadata) = snapshot.into_parts();
                let state = metadata
                    .into_iter()
                    .map(|(id, row)| {
                        (
                            id,
                            StateThreadMetadata {
                                rollout_path: row.rollout_path,
                                title: row.title,
                                name: row.name,
                                cwd: row.cwd,
                                agent_nickname: row.agent_nickname,
                                agent_role: row.agent_role,
                                agent_path: row.agent_path,
                                model_provider: row.model_provider,
                                updated_at_ms: row.updated_at_ms,
                            },
                        )
                    })
                    .collect();
                (state, Some(proof))
            }
            None => (BTreeMap::new(), None),
        }
    } else {
        (BTreeMap::new(), None)
    };
    let (index, index_proof) = if bounded_ids {
        authorized_home
            .as_deref()
            .and_then(|home| read_index(home, &requested))
            .map_or((None, None), |(proof, index)| {
                if index.is_empty() {
                    (None, None)
                } else {
                    (Some(index), Some(proof))
                }
            })
    } else {
        (None, None)
    };
    Some(Box::new(CodexPageGroup {
        authorized_home,
        page,
        rows,
        state,
        state_proof,
        index,
        index_proof,
        source_proofs,
    }))
}

fn project(
    authorized_home: Option<&Path>,
    page: &[SessionOwner],
    rows: &[ObservedCodexRow],
    state: &BTreeMap<String, StateThreadMetadata>,
    index: Option<&SessionIndex>,
) -> BTreeMap<SessionOwner, agenturm_codex_harness::CodexSessionMetadata> {
    project_codex_sessions(&CodexProjectionInput {
        authorized_home,
        page,
        rows,
        state,
        index,
    })
}

fn read_source(
    store: &Store,
    source: &crate::discovery::AuthorizedSource,
) -> Option<CollectedSource> {
    let cursor = store.source_cursor(&source.source_id).ok().flatten()?;
    let proof = cursor_proof(&cursor).ok()??;
    if proof.version != 2 || proof.offset == 0 {
        return None;
    }
    let mut regular = RegularFile::open_no_follow(&source.source_root).ok()?;
    let identity = regular.identity();
    if proof.device != identity.device()
        || proof.inode != identity.inode()
        || proof.offset > identity.length()
    {
        return None;
    }
    let line = read_header(regular.file_mut(), proof.offset)?;
    if format!("{:x}", Sha256::digest(&line)) != proof.header_digest {
        return None;
    }
    let header = parse_rollout_header(&line)?;
    if !regular.is_unchanged() {
        return None;
    }
    let clock = modified_ns(identity.modified());
    Some(CollectedSource {
        header,
        proof: SourceProof {
            source_id: source.source_id.clone(),
            path: source.source_root.clone(),
            device: proof.device,
            inode: proof.inode,
            offset: proof.offset,
            generation: proof.generation,
            header_digest: proof.header_digest,
            header: line.clone(),
        },
        clock,
    })
}

fn read_header(file: &mut File, max_offset: u64) -> Option<Vec<u8>> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let limit = max_offset.min(MAX_HEADER_BYTES as u64 + 1);
    let mut reader = BufReader::new((&mut *file).take(limit));
    let mut line = Vec::new();
    let count = reader.read_until(b'\n', &mut line).ok()?;
    (count > 0
        && count <= MAX_HEADER_BYTES
        && count as u64 <= max_offset
        && line.last() == Some(&b'\n'))
    .then_some(line)
}

fn read_index(home: &Path, requested: &BTreeSet<String>) -> Option<(IndexProof, SessionIndex)> {
    let path = home.join("session_index.jsonl");
    let mut regular = RegularFile::open_no_follow(&path).ok()?;
    let identity = regular.identity();
    if identity.length() > MAX_INDEX_BYTES {
        return None;
    }
    let mut raw = Vec::new();
    regular
        .file_mut()
        .take(MAX_INDEX_BYTES + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_INDEX_BYTES || !regular.is_unchanged() {
        return None;
    }
    let index = parse_session_index(&raw, requested)?;
    Some((IndexProof { path, identity }, index))
}

fn index_current(proof: &IndexProof) -> bool {
    RegularFile::open_no_follow(&proof.path)
        .is_ok_and(|current| current.identity() == proof.identity)
}

fn source_current(store: &Store, proof: &SourceProof) -> bool {
    let Ok(Some(cursor)) = store.source_cursor(&proof.source_id) else {
        return false;
    };
    let Ok(Some(current)) = cursor_proof(&cursor) else {
        return false;
    };
    if current.version != 2
        || current.device != proof.device
        || current.inode != proof.inode
        || current.offset < proof.offset
        || current.generation != proof.generation
        || current.header_digest != proof.header_digest
    {
        return false;
    }
    let Ok(mut regular) = RegularFile::open_no_follow(&proof.path) else {
        return false;
    };
    let identity = regular.identity();
    if identity.device() != current.device
        || identity.inode() != current.inode
        || current.offset > identity.length()
    {
        return false;
    }
    let Some(line) = read_header(regular.file_mut(), current.offset) else {
        return false;
    };
    format!("{:x}", Sha256::digest(&line)) == proof.header_digest
        && line == proof.header
        && regular.is_unchanged()
}

fn modified_ns(modified: (i64, i64)) -> Option<u64> {
    if modified.0 < 0 || modified.1 < 0 {
        return None;
    }
    u64::try_from(modified.0)
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(u64::try_from(modified.1).ok()?)
}
