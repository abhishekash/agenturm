//! Shared Kiro source-path identity for the translator and roster reader.
//! Kiro JSONL has no session header: identity comes from its bounded path shape.

use sha2::{Digest, Sha256};
use std::error::Error;
use std::path::Path;

pub(crate) fn invalid(message: &'static str) -> Box<dyn Error> {
    message.into()
}

pub(crate) fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 80
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PathIdentity {
    /// Native session key: the parent `sess_…` or the worker stem.
    pub(crate) session_id: String,
    /// Worker stem for `sub-executions/<worker>.jsonl`, empty for the parent.
    pub(crate) worker_id: String,
    pub(crate) path_hash: String,
}

pub(crate) fn path_identity(path: &Path) -> Result<PathIdentity, Box<dyn Error>> {
    if !path.is_absolute() {
        return Err(invalid("Kiro source path must be absolute"));
    }
    let name = path
        .file_name()
        .and_then(|part| part.to_str())
        .ok_or("invalid Kiro path")?;
    let parent = path.parent().ok_or("invalid Kiro path")?;
    let (session_dir, worker) = if name == "messages.jsonl" {
        (parent, String::new())
    } else if parent.file_name().and_then(|part| part.to_str()) == Some("sub-executions")
        && path.extension().and_then(|part| part.to_str()) == Some("jsonl")
    {
        let worker = path
            .file_stem()
            .and_then(|part| part.to_str())
            .ok_or("invalid Kiro worker")?;
        (
            parent.parent().ok_or("invalid Kiro session path")?,
            worker.to_owned(),
        )
    } else {
        return Err(invalid("unsupported Kiro source path"));
    };
    let session = session_dir
        .file_name()
        .and_then(|part| part.to_str())
        .ok_or("invalid Kiro session")?;
    if !session.starts_with("sess_")
        || !identifier(session)
        || (!worker.is_empty() && !identifier(&worker))
    {
        return Err(invalid("invalid Kiro path identity"));
    }
    let rendered = path.to_str().ok_or("Kiro source path must be UTF-8")?;
    let digest = format!("{:x}", Sha256::digest(rendered.as_bytes()));
    let session_id = if worker.is_empty() {
        session.to_owned()
    } else {
        worker.clone()
    };
    Ok(PathIdentity {
        session_id,
        worker_id: worker,
        path_hash: digest[..16].to_owned(),
    })
}
