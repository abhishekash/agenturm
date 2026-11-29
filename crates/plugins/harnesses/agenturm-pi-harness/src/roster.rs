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
            _ => {} // ignore all unrelated fields, including message/extension bodies
        }
    }
    if bytes != proof.offset || format!("{:x}", hash.finalize()) != proof.digest {
        return None;
    }
    Some((session, label))
}
