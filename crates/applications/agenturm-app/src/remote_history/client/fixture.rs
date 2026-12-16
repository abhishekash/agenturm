//! Disposable loopback protocol v1 fixture for client interoperability tests.
//!
//! The fixture accepts one bounded HTTP request per connection on an ephemeral
//! loopback port, authenticates the bearer header, and returns scripted
//! responses. It deliberately implements only the read-only client contract,
//! so D-030B can reuse these cases without depending on the Linux broker.

use crate::remote_history::http;
use std::io::BufReader;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub(crate) struct FixtureRequest {
    pub(crate) body: serde_json::Value,
}

pub(crate) enum Action {
    Json {
        status: &'static str,
        body: Vec<u8>,
    },
    Raw {
        status: &'static str,
        content_type: Option<&'static str>,
        body: Vec<u8>,
    },
    Partial {
        status: &'static str,
        body: Vec<u8>,
        send: usize,
    },
    OverLimit {
        status: &'static str,
        length: usize,
    },
    Drop,
    Stall,
}

impl Action {
    pub(crate) fn json(status: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Self::Json {
            status,
            body: body.into(),
        }
    }
}

pub(crate) struct FixtureServer {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FixtureServer {
    pub(crate) fn start(
        token: &str,
        handler: impl Fn(&FixtureRequest, usize) -> Action + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let authorization = format!("Bearer {token}");
        let thread = thread::spawn(move || {
            let mut index = 0;
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, peer)) if peer.ip().is_loopback() => {
                        handle_connection(&stream, &authorization, index, &handler);
                        index += 1;
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            address,
            stop,
            thread: Some(thread),
        }
    }

    pub(crate) fn address(&self) -> SocketAddr {
        self.address
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn handle_connection(
    stream: &TcpStream,
    authorization: &str,
    index: usize,
    handler: &impl Fn(&FixtureRequest, usize) -> Action,
) -> bool {
    let _ = stream.set_nonblocking(false);
    let deadline = Instant::now() + http::IO_BUDGET;
    let mut reader = BufReader::new(stream);
    let head = match http::read_head(&mut reader, deadline, http::MAX_REQUEST) {
        Ok(head) => head,
        Err(_) => return false,
    };
    let body = match http::read_body(&mut reader, deadline, head.length) {
        Ok(body) => body,
        Err(_) => return false,
    };
    if head.start != format!("POST {} HTTP/1.1", http::PATH)
        || head
            .host
            .as_deref()
            .and_then(|host| host.parse::<SocketAddr>().ok())
            .is_none_or(|host| !host.ip().is_loopback())
    {
        let _ = write_json(stream, "400 Bad Request", br#"{"error":"400 Bad Request"}"#);
        return false;
    }
    if head.bearer.as_deref() != Some(authorization) {
        let _ = write_json(
            stream,
            "401 Unauthorized",
            br#"{"error":"401 Unauthorized"}"#,
        );
        return false;
    }
    let Ok(body) = serde_json::from_slice(&body) else {
        let _ = write_json(stream, "400 Bad Request", br#"{"error":"400 Bad Request"}"#);
        return false;
    };
    let request = FixtureRequest { body };
    match handler(&request, index) {
        Action::Json { status, body } => {
            let _ = write_json(stream, status, &body);
        }
        Action::Raw {
            status,
            content_type,
            body,
        } => {
            let _ = write_response(stream, status, content_type, &body);
        }
        Action::Partial { status, body, send } => {
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = http::write(
                stream,
                Instant::now() + http::IO_BUDGET,
                &head,
                &body[..send.min(body.len())],
            );
        }
        Action::OverLimit { status, length } => {
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
            );
            let _ = http::write(stream, Instant::now() + http::IO_BUDGET, &head, &[]);
        }
        Action::Drop => {}
        Action::Stall => {
            thread::sleep(http::IO_BUDGET + Duration::from_millis(500));
        }
    }
    true
}

fn write_json(stream: &TcpStream, status: &str, body: &[u8]) -> std::io::Result<()> {
    write_response(stream, status, Some("application/json"), body)
}

fn write_response(
    stream: &TcpStream,
    status: &str,
    content_type: Option<&str>,
    body: &[u8],
) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {status}\r\n");
    if let Some(content_type) = content_type {
        head.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    head.push_str(&format!(
        "Cache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    ));
    http::write(stream, Instant::now() + http::IO_BUDGET, &head, body)
}
