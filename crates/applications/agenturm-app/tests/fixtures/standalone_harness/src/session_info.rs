//! Synthetic independent producer of the pi-session-info/1 source format.
//! The title never leaves the source; the frame carries an owner and a receipt.
use agenturm_protocol::observation::{ObservationFact, ObservationRecord, SessionIdentity, Usage};
use sha2::{Digest, Sha256};
use std::{error::Error, os::unix::fs::MetadataExt, path::Path};

pub fn poll(
    path: &Path,
    raw: &str,
    prior: Option<&str>,
) -> Result<(String, Vec<ObservationRecord>), Box<dyn Error>> {
    let header = raw.split_inclusive('\n').next().ok_or("missing header")?;
    let hash = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
    let stamp = std::fs::metadata(path)?;
    let (dev, ino) = (stamp.dev(), stamp.ino());
    let first = hash(header.as_bytes());
    let generation = hash(format!("{dev}:{ino}:{first}").as_bytes());
    let next = format!(
        "v2:{dev}:{ino}:{}:{}:{first}:{generation}:",
        raw.len(),
        hash(raw.as_bytes())
    );
    let mut records = Vec::new();
    if prior != Some(&next) {
        let row: serde_json::Value = serde_json::from_str(header)?;
        records.push(ObservationRecord {
            event_id: "fixture-header".into(),
            revision: 0,
            time_ns: "1794650401000000000".into(),
            identity: Some(SessionIdentity::session(
                row["id"].as_str().ok_or("missing owner")?,
            )),
            fact: ObservationFact::Usage(Usage {
                input_tokens: Some(1),
                ..Usage::default()
            }),
        });
    }
    Ok((next, records))
}
