//! Display labels for configured local Pi transcripts.
use agenturm_jsonl_source::cursor_proof;
use agenturm_protocol::roster::{SessionLabel, SessionLabelReader};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::{BufRead, BufReader, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::{LazyLock, Mutex},
};

pub const LABEL_READER: SessionLabelReader = SessionLabelReader {
    plugin_id: "example.rust-pi-harness",
    read: |path, cursor, sessions| read_label(path, cursor, sessions).into_iter().collect(),
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    session_id: Option<String>,
    cwd: Option<String>,
}

#[derive(Deserialize)]
struct Info {
    #[serde(rename = "type")]
    kind: String,
    name: Option<String>,
}

fn read_label(path: &Path, cursor: &str, sessions: &BTreeSet<&str>) -> Option<SessionLabel> {
    let proof = cursor_proof(cursor).ok()??;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let stat = file.metadata().ok()?;
    if proof.version != 2
        || !stat.is_file()
        || (stat.dev(), stat.ino()) != (proof.device, proof.inode)
        || proof.offset > stat.len()
    {
        return None;
    }
    let mut reader = BufReader::new(file.take(proof.offset));
    let mut line = Vec::new();
    reader
        .by_ref()
        .take(65537)
        .read_until(b'\n', &mut line)
        .ok()?;
    if !line.ends_with(b"\n") || format!("{:x}", Sha256::digest(&line)) != proof.header_digest {
        return None;
    }
    let header: Header = serde_json::from_slice(&line).ok()?;
    let session = header.session_id.unwrap_or(header.id);
    if header.kind != "session" || !sessions.contains(session.as_str()) {
        return None;
    }
    let mut label = SessionLabel {
        session,
        title: None,
        workspace: header.cwd,
    };
    // A header remains independently verifiable even for a very large file.
    // The name can change anywhere in the admitted prefix, including a reset.
    if proof.offset > 64 * 1024 * 1024 {
        return Some(label);
    }
    // The digest binds the entire admitted prefix. Cache only the public name
    // and recheck the inode/change time before reusing the verification.
    type CacheKey = (String, u64, u64, i64, i64);
    static NAMES: LazyLock<Mutex<BTreeMap<CacheKey, Option<String>>>> =
        LazyLock::new(Mutex::default);
    let key = (
        proof.digest.clone(),
        stat.dev(),
        stat.ino(),
        stat.ctime(),
        stat.ctime_nsec(),
    );
    if let Some(title) = NAMES.lock().ok()?.get(&key).cloned() {
        label.title = title;
        return Some(label);
    }
    let mut hash = Sha256::new();
    hash.update(&line);
    let mut title = None;
    let mut whole_line = true;
    loop {
        line.clear();
        let count = reader
            .by_ref()
            .take(65536)
            .read_until(b'\n', &mut line)
            .ok()?;
        if count == 0 {
            break;
        }
        hash.update(&line);
        let complete = line.ends_with(b"\n");
        if whole_line
            && complete
            && memchr::memmem::find(&line, b"session_info").is_some()
            && let Ok(info) = serde_json::from_slice::<Info>(&line)
            && info.kind == "session_info"
        {
            title = info.name.filter(|s| s.len() <= 4096);
        }
        whole_line = complete;
    }
    if format!("{:x}", hash.finalize()) == proof.digest {
        label.title = title;
        let mut cache = NAMES.lock().ok()?;
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(key, label.title.clone());
    }
    Some(label)
}
pub mod tracing_setup;
