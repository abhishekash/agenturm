use agenturm_protocol::observation::{
    ObservationBatch, ObservationFact, ObservationRecord, SessionIdentity, Usage,
};
use agenturm_protocol::{MAX_FRAME_BYTES, read_frame, write_frame};
use serde_json::{Value, json};
use std::error::Error;
use std::io::{self, BufReader};

mod observability;
mod session_info;

const PLUGIN_ID: &str = "fixture.standalone-harness";
const NEXT_CURSOR: &str = "standalone-record-1";

fn run() -> Result<(), Box<dyn Error>> {
    let source_root =
        std::env::var_os("AGENTURM_PLUGIN_SOURCE_ROOT").ok_or("source root missing")?;
    let mut input = BufReader::new(io::stdin().lock());
    let mut output = io::stdout().lock();
    let mut pending_cursor = None;
    while let Some(frame) = read_frame(&mut input, MAX_FRAME_BYTES)? {
        let request: Value = serde_json::from_str(&frame)?;
        let source_id = request["source_id"].as_str().unwrap_or_default();
        let response = match request["type"].as_str() {
            Some("hello") if request["plugin_id"] == PLUGIN_ID => json!({
                "type": "hello_ack",
                "protocol": 1,
                "plugin_id": PLUGIN_ID,
                "features": ["source-adapter/1", "configured-root/1"],
            }),
            Some("poll") if pending_cursor.is_none() => {
                let raw = std::fs::read_to_string(&source_root)?;
                let source = raw.trim();
                if source == "crash" {
                    std::process::exit(17);
                }
                let cursor = request["cursor"].as_str();
                let (next_cursor, records) = if source.starts_with('{') {
                    session_info::poll(source_root.as_ref(), &raw, cursor)?
                } else if source.starts_with("observability=") {
                    let (next, records) = observability::poll(source, cursor)?;
                    (next.to_owned(), records)
                } else {
                    (NEXT_CURSOR.to_owned(), usage_records(source, cursor)?)
                };
                let batch = ObservationBatch::new(source_id, &next_cursor, records);
                let mut batch = serde_json::to_value(batch)?;
                if source == "malformed" {
                    let records = batch["records"].as_array_mut().ok_or("records missing")?;
                    let mut invalid = records.first().ok_or("first record missing")?.clone();
                    invalid["event_id"] = json!("standalone-event-2");
                    invalid["payload"]["input_tokens"] = json!(-1);
                    records.push(invalid);
                }
                pending_cursor = Some(next_cursor);
                batch
            }
            Some("ack")
                if pending_cursor.is_some()
                    && request["cursor"].as_str() == pending_cursor.as_deref() =>
            {
                pending_cursor = None;
                continue;
            }
            Some("stop") => return Ok(()),
            _ => return Err("unexpected control message".into()),
        };
        write_frame(
            &mut output,
            &serde_json::to_string(&response)?,
            MAX_FRAME_BYTES,
        )?;
    }
    Ok(())
}

fn usage_records(
    source: &str,
    cursor: Option<&str>,
) -> Result<Vec<ObservationRecord>, Box<dyn Error>> {
    match cursor {
        Some("") => {
            if source == "provider-failure" {
                let failure =
                    agenturm_protocol::provider_failure::ProviderHttpFailure::new(429, Some(90000))
                        .unwrap();
                return Ok(vec![ObservationRecord {
                    event_id: "fixture-failure".into(),
                    revision: 0,
                    time_ns: "9007199254740993".into(),
                    identity: Some(SessionIdentity::session("standalone-session")),
                    fact: ObservationFact::Lifecycle(agenturm_protocol::observation::Lifecycle {
                        state: "failed".into(),
                        reason_code: Some(failure.reason_code()),
                    }),
                }]);
            }
            let tokens = match source {
                "malformed" => 1,
                input => input
                    .strip_prefix("tokens=")
                    .ok_or("missing native token count")?
                    .parse()?,
            };
            Ok(vec![ObservationRecord {
                event_id: "standalone-event-1".into(),
                revision: 0,
                time_ns: "9007199254740993".into(),
                identity: Some(SessionIdentity::session("standalone-session")),
                fact: ObservationFact::Usage(Usage {
                    input_tokens: Some(tokens),
                    ..Usage::default()
                }),
            }])
        }
        Some(NEXT_CURSOR) => Ok(Vec::new()),
        _ => Err("unexpected poll cursor".into()),
    }
}

fn main() {
    if run().is_err() {
        std::process::exit(2);
    }
}
