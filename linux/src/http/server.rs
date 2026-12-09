// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! Hand-rolled Tokio HTTP/1.1 server mirroring `LocalHTTPServer.swift`: one
//! request per connection (`Connection: close`), 16 connection slots (`503`),
//! 15 s read/write deadline (`408`), 32 KB headers (`431`), 1 MB body (`413`),
//! no chunked uploads (`501`), and query parameters folded into the JSON body.

use super::routes::{error_body, route};
use crate::session::SessionCoordinator;
use crate::types::BridgeError;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;

pub const MAX_HEADER_BYTES: usize = 32_768;
pub const MAX_BODY_BYTES: usize = 1_000_000;
pub const MAX_CONNECTIONS: usize = 16;
pub const IO_TIMEOUT: Duration = Duration::from_secs(15);
const REJECT_TIMEOUT: Duration = Duration::from_millis(100);

/// Running server: send on `shutdown` (or drop it) to stop accepting.
pub struct ServerHandle {
    pub addr: SocketAddr,
    pub shutdown: oneshot::Sender<()>,
    pub task: tokio::task::JoinHandle<Result<(), BridgeError>>,
}

/// Parsed request; header names are lower-cased.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

#[derive(Debug)]
struct Head {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    headers: HashMap<String, String>,
    content_length: usize,
    body_offset: usize,
}

struct ServerContext {
    coordinator: Arc<SessionCoordinator>,
    token: String,
}

/// Binds `addr` (use `127.0.0.1:<port>`) and serves until `shutdown` fires.
pub async fn bind_and_serve(
    addr: SocketAddr,
    coordinator: Arc<SessionCoordinator>,
    token: String,
) -> Result<ServerHandle, BridgeError> {
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| BridgeError::internal(format!("Could not bind HTTP API to {addr}: {e}")))?;
    let local = listener
        .local_addr()
        .map_err(|e| BridgeError::internal(format!("HTTP local address: {e}")))?;
    let (shutdown, mut stop) = oneshot::channel::<()>();
    let ctx = Arc::new(ServerContext { coordinator, token });
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let reject_slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop => break,
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => match slots.clone().try_acquire_owned() {
                        Ok(permit) => {
                            tokio::spawn(handle_connection(stream, ctx.clone(), permit));
                        }
                        Err(_) => match reject_slots.clone().try_acquire_owned() {
                            Ok(permit) => {
                                tokio::spawn(reject_busy(stream, permit));
                            }
                            Err(_) => drop(stream),
                        },
                    },
                    Err(e) => {
                        tracing::warn!("HTTP accept failed: {e}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                },
            }
        }
        Ok(())
    });
    Ok(ServerHandle { addr: local, shutdown, task })
}

async fn handle_connection(
    mut stream: TcpStream,
    ctx: Arc<ServerContext>,
    _permit: OwnedSemaphorePermit,
) {
    let (status, body) = match timeout(IO_TIMEOUT, read_request(&mut stream)).await {
        Err(_) => (408, error_body("request timed out")),
        Ok(Err(err)) => (err.status, error_body(&err.message)),
        Ok(Ok(request)) => route(&ctx.coordinator, &ctx.token, &request).await,
    };
    respond(&mut stream, status, &body).await;
}

async fn reject_busy(mut stream: TcpStream, _permit: OwnedSemaphorePermit) {
    let payload = build_response_bytes(503, &error_body("server busy"));
    let _ = timeout(REJECT_TIMEOUT, async {
        if stream.write_all(&payload).await.is_ok() {
            let _ = stream.shutdown().await;
        }
    })
    .await;
}

fn build_response_bytes(status: u16, body: &Value) -> Vec<u8> {
    let json = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let mut payload = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        reason_phrase(status),
        json.len()
    )
    .into_bytes();
    payload.extend_from_slice(&json);
    payload
}

async fn respond(stream: &mut TcpStream, status: u16, body: &Value) {
    let payload = build_response_bytes(status, body);
    if !matches!(timeout(IO_TIMEOUT, stream.write_all(&payload)).await, Ok(Ok(()))) {
        return;
    }
    let _ = stream.shutdown().await;
    // Lingering close: drain unread input briefly so the peer gets the response, not an RST.
    let mut sink = [0u8; 8192];
    let mut drained = 0usize;
    let _ = timeout(Duration::from_millis(500), async {
        loop {
            match stream.read(&mut sink).await {
                Ok(n) if n > 0 && drained <= 2 * MAX_BODY_BYTES => drained += n,
                _ => break,
            }
        }
    })
    .await;
}

/// Reads exactly one request; returns `400`/`413`/`431`/`501` errors as `BridgeError`.
pub async fn read_request<S: AsyncRead + Unpin>(stream: &mut S) -> Result<Request, BridgeError> {
    let mut data = Vec::with_capacity(8192);
    let mut buf = vec![0u8; 8192];
    let mut head: Option<Head> = None;
    loop {
        if let Some(h) = &head {
            if data.len() >= h.body_offset + h.content_length {
                let h = head.take().expect("head present");
                return Ok(finish_request(h, &data));
            }
        }
        let n = stream
            .read(&mut buf)
            .await
            .map_err(|_| BridgeError::bad_request("socket read failed"))?;
        if n == 0 {
            let reason = if data.is_empty() { "empty request" } else { "incomplete HTTP request" };
            return Err(BridgeError::bad_request(reason));
        }
        data.extend_from_slice(&buf[..n]);
        if head.is_none() {
            head = parse_head(&data)?;
        }
    }
}

fn finish_request(head: Head, data: &[u8]) -> Request {
    let body = if head.content_length == 0 && !head.query.is_empty() {
        let mut object = Map::new();
        for (key, value) in head.query {
            let value = value.parse::<i64>().map(Value::from).unwrap_or(Value::String(value));
            object.insert(key, value);
        }
        serde_json::to_vec(&Value::Object(object)).unwrap_or_default()
    } else {
        data[head.body_offset..head.body_offset + head.content_length].to_vec()
    };
    Request { method: head.method, path: head.path, headers: head.headers, body }
}

fn parse_head(data: &[u8]) -> Result<Option<Head>, BridgeError> {
    let too_large = || BridgeError::headers_too_large("request headers too large");
    let window = &data[..data.len().min(MAX_HEADER_BYTES + 4)];
    let Some(end) = window.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if data.len() > MAX_HEADER_BYTES { Err(too_large()) } else { Ok(None) };
    };
    if end > MAX_HEADER_BYTES {
        return Err(too_large());
    }
    let text = String::from_utf8_lossy(&data[..end]);
    let mut lines = text.split("\r\n");
    let malformed = || BridgeError::bad_request("malformed request line");
    let mut parts = lines.next().unwrap_or("").split(' ').filter(|p| !p.is_empty());
    let (method, target) = (parts.next().ok_or_else(malformed)?, parts.next().ok_or_else(malformed)?);
    let (raw_path, raw_query) = target.split_once('?').unwrap_or((target, ""));
    let raw_path = raw_path.split('#').next().unwrap_or("");
    if !raw_path.starts_with('/') {
        return Err(malformed());
    }
    let mut headers = HashMap::new();
    for line in lines.filter(|l| !l.is_empty()) {
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| BridgeError::bad_request("malformed header line"))?;
        let key = name.trim().to_ascii_lowercase();
        if matches!(key.as_str(), "host" | "content-length" | "transfer-encoding")
            && headers.contains_key(&key)
        {
            return Err(BridgeError::bad_request("ambiguous duplicate header"));
        }
        headers.insert(key, value.trim().to_string());
    }
    if let Some(te) = headers.get("transfer-encoding") {
        if !te.eq_ignore_ascii_case("identity") {
            return Err(BridgeError::new(501, "Transfer-Encoding is not supported; send Content-Length"));
        }
    }
    let content_length = match headers.get("content-length") {
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| BridgeError::bad_request("invalid content-length"))?,
        None => 0,
    };
    if content_length > MAX_BODY_BYTES {
        return Err(BridgeError::payload_too_large("request body too large"));
    }
    let query = raw_query
        .split('#')
        .next()
        .unwrap_or("")
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (percent_decode(k, true), percent_decode(v, true)))
        .collect();
    Ok(Some(Head {
        method: method.to_string(),
        path: percent_decode(raw_path, false),
        query,
        headers,
        content_length,
        body_offset: end + 4,
    }))
}

fn percent_decode(raw: &str, plus_as_space: bool) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
                continue;
            }
            (b'+', _) if plus_as_space => out.push(b' '),
            (other, _) => out.push(other),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Internal Server Error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn parse(raw: &[u8]) -> Result<Request, BridgeError> {
        let mut reader = raw;
        read_request(&mut reader).await
    }

    #[tokio::test]
    async fn parser_reads_body_headers_and_folds_query_into_json() {
        let req = parse(b"POST /v1/x HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\n{}junk")
            .await
            .unwrap();
        assert_eq!((req.method.as_str(), req.path.as_str(), req.body.as_slice()), ("POST", "/v1/x", &b"{}"[..]));
        assert_eq!(req.header("host"), Some("localhost"));
        let req = parse(b"GET /v1/a%20b?duration=30&language=en%2DUS&q=a+b&flag HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        assert_eq!(req.path, "/v1/a b");
        let body: Value = serde_json::from_slice(&req.body).unwrap();
        assert_eq!(body, serde_json::json!({"duration": 30, "language": "en-US", "q": "a b"}));
        let req = parse(b"GET /x?d=1 HTTP/1.1\r\nContent-Length: 4\r\n\r\n{\"a\"").await.unwrap();
        assert_eq!(req.body, b"{\"a\"", "explicit body wins over query");
    }

    #[tokio::test]
    async fn parser_rejects_oversized_chunked_and_malformed_requests() {
        let mut big = b"GET / HTTP/1.1\r\nX: ".to_vec();
        big.extend(std::iter::repeat_n(b'a', MAX_HEADER_BYTES + 10));
        assert_eq!(parse(&big).await.unwrap_err().status, 431);
        big.extend_from_slice(b"\r\n\r\n");
        assert_eq!(parse(&big).await.unwrap_err().status, 431);
        let huge = b"POST / HTTP/1.1\r\nContent-Length: 1000001\r\n\r\n";
        assert_eq!(parse(huge).await.unwrap_err().status, 413);
        let chunked = b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n";
        assert_eq!(parse(chunked).await.unwrap_err().status, 501);
        for bad in [&b"GARBAGE\r\n\r\n"[..], b"GET nope HTTP/1.1\r\n\r\n", b"GET / HTTP/1.1\r\nNoColon\r\n\r\n"] {
            assert_eq!(parse(bad).await.unwrap_err().status, 400);
        }
        assert_eq!(parse(b"GET / HTTP/1.1\r\nContent-Length: x\r\n\r\n").await.unwrap_err().status, 400);
        assert_eq!(parse(b"").await.unwrap_err().message, "empty request");
        let short = b"POST / HTTP/1.1\r\nContent-Length: 10\r\n\r\n{}";
        assert_eq!(parse(short).await.unwrap_err().message, "incomplete HTTP request");
        let at_limit = format!("POST / HTTP/1.1\r\nContent-Length: {MAX_BODY_BYTES}\r\n\r\n{}", "a".repeat(MAX_BODY_BYTES));
        assert_eq!(parse(at_limit.as_bytes()).await.unwrap().body.len(), MAX_BODY_BYTES);
    }

    #[tokio::test]
    async fn parser_rejects_ambiguous_duplicate_headers() {
        let dup_host = b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nhost: evil.com\r\n\r\n";
        let err = parse(dup_host).await.unwrap_err();
        assert_eq!((err.status, err.message.as_str()), (400, "ambiguous duplicate header"));

        let dup_cl = b"POST /v1/x HTTP/1.1\r\nContent-Length: 2\r\ncontent-length: 2\r\n\r\n{}";
        let err = parse(dup_cl).await.unwrap_err();
        assert_eq!((err.status, err.message.as_str()), (400, "ambiguous duplicate header"));

        let dup_te =
            b"POST /v1/x HTTP/1.1\r\nTransfer-Encoding: identity\r\nTransfer-Encoding: chunked\r\n\r\n";
        let err = parse(dup_te).await.unwrap_err();
        assert_eq!((err.status, err.message.as_str()), (400, "ambiguous duplicate header"));
    }
}
