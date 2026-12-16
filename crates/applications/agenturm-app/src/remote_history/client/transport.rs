//! Bounded client-only HTTP exchange for protocol v1 history reads.

use super::super::http;
use super::protocol::{
    ReadFailure, ReaderHistoryRequest, Reply, Request, VERSION, logical_read_identity,
};
use super::token::ProducerToken;
use std::io::BufReader;
use std::net::SocketAddr;
use std::time::Instant;

pub(super) fn exchange(
    endpoint: SocketAddr,
    token: &ProducerToken,
    history_identity: Option<&str>,
    request: ReaderHistoryRequest,
) -> Result<Reply, String> {
    exchange_inner(endpoint, token, history_identity, request)?
        .ok_or_else(|| "History receiver rejected the read".into())
}

// Only the optional operation can encounter an old v1 receiver that cannot
// decode it. Typed errors from receivers that recognize it are never fallback.
pub(super) fn exchange_inner(
    endpoint: SocketAddr,
    token: &ProducerToken,
    history_identity: Option<&str>,
    request: ReaderHistoryRequest,
) -> Result<Option<Reply>, String> {
    let optional = matches!(&request, ReaderHistoryRequest::PendingRequests { .. });
    let body = serde_json::to_vec(&Request {
        version: VERSION,
        history_identity: history_identity.map(str::to_owned),
        request,
    })
    .map_err(|_| "Cannot encode a history request")?;
    if body.len() > http::MAX_REQUEST {
        return Err("History request is too large".into());
    }
    let deadline = Instant::now() + http::IO_BUDGET;
    let stream = std::net::TcpStream::connect_timeout(&endpoint, http::IO_BUDGET)
        .map_err(|_| "Cannot connect to the loopback history receiver")?;
    let head = format!(
        "POST {} HTTP/1.1\r\nHost: {endpoint}\r\nAuthorization: {}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        http::PATH,
        token.bearer_header(),
        body.len(),
    );
    http::write(&stream, deadline, &head, &body).map_err(|_| "Cannot send the history request")?;
    let mut reader = BufReader::new(&stream);
    let head = http::read_head(&mut reader, deadline, http::MAX_REPLY)
        .map_err(|_| "History receiver sent an invalid or slow response")?;
    match head.start.as_str() {
        "HTTP/1.1 200 OK" => {}
        "HTTP/1.1 400 Bad Request" if optional => {
            const LEGACY_REJECTION: &[u8] = br#"{"error":"400 Bad Request"}"#;
            if head.length != LEGACY_REJECTION.len() {
                return Err("History receiver rejected the read".into());
            }
            let bytes = http::read_body(&mut reader, deadline, head.length)
                .map_err(|_| "History receiver response was incomplete")?;
            if bytes.as_slice() == LEGACY_REJECTION {
                return Ok(None);
            }
            return Err("History receiver rejected the read".into());
        }
        "HTTP/1.1 401 Unauthorized" => {
            return Err("History receiver denied the bearer token".into());
        }
        _ => return Err("History receiver rejected the read".into()),
    }
    let bytes = http::read_body(&mut reader, deadline, head.length)
        .map_err(|_| "History receiver response was incomplete")?;
    let reply: Reply =
        serde_json::from_slice(&bytes).map_err(|_| "Invalid history receiver response")?;
    if reply.version != VERSION || logical_read_identity(&reply.history_identity).is_none() {
        return Err("Incompatible history receiver identity or protocol".into());
    }
    if let Some(binding) = history_identity
        && binding != reply.history_identity
    {
        return Err(read_error(
            if logical_read_identity(binding) == logical_read_identity(&reply.history_identity) {
                ReadFailure::SnapshotReplaced
            } else {
                ReadFailure::HistoryReplaced
            },
        ));
    }
    Ok(Some(reply))
}

pub(super) fn read_error(error: ReadFailure) -> String {
    match error {
        ReadFailure::Unauthorized => "History scope is outside the receiver grant".into(),
        ReadFailure::InvalidRequest => "History receiver rejected the request parameters".into(),
        ReadFailure::HistoryReplaced => "History receiver identity changed".into(),
        ReadFailure::SnapshotReplaced => {
            "History was restored or replaced. Open a new read.".into()
        }
        ReadFailure::ExpiredSnapshot {
            minimum_snapshot_id,
        } => {
            format!("History snapshot expired. Refresh at snapshot {minimum_snapshot_id} or later.")
        }
        ReadFailure::TraceScopeTooLarge { max_rows } => {
            format!("Trace exceeds the {max_rows}-row retained scope limit")
        }
        ReadFailure::Unavailable => "History receiver is unavailable".into(),
        ReadFailure::EvalTraceNotRetained => "Evaluation trace is no longer retained".into(),
        ReadFailure::EvalInventoryTooLarge {
            max_trace_keys,
            max_row_bytes,
        } => format!(
            "Evaluation inventory exceeds the {max_trace_keys}-key or {max_row_bytes}-byte limit"
        ),
        ReadFailure::HostHistoryDisabled => {
            "Recorded Host history is disabled. The receiver can enable it with --include-host."
                .into()
        }
    }
}
