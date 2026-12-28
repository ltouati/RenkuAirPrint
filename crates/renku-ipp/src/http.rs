// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::tls::{ObservedFingerprint, TofuPolicy, build_tofu_client_config};
use rustls::pki_types::ServerName;
use rustls::{ClientConnection, StreamOwned};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

pub const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
pub const MAX_IPP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const STREAM_CHUNK_SIZE: usize = 32 * 1024;

#[derive(Debug, Clone)]
pub struct IppEndpoint {
    pub addr: SocketAddr,
    pub host_header: String,
    pub resource_path: String,
    pub use_tls: bool,
    pub tls_policy: TofuPolicy,
    pub timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct HttpIppResponse {
    pub status_code: u16,
    pub body: Vec<u8>,
    pub peer_cert_sha256: Option<String>,
}

enum TransportStream {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Read for TransportStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            TransportStream::Plain(s) => s.read(buf),
            TransportStream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for TransportStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            TransportStream::Plain(s) => s.write(buf),
            TransportStream::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            TransportStream::Plain(s) => s.flush(),
            TransportStream::Tls(s) => s.flush(),
        }
    }
}

fn validate_header_token(s: &str, field: &str) -> Result<(), String> {
    if s.is_empty() || s.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return Err(format!("invalid HTTP {field}"));
    }
    Ok(())
}

fn connect_endpoint(
    endpoint: &IppEndpoint,
) -> Result<(TransportStream, Option<ObservedFingerprint>), String> {
    validate_header_token(&endpoint.host_header, "Host")?;
    validate_header_token(&endpoint.resource_path, "resource path")?;
    if !endpoint.resource_path.starts_with('/') {
        return Err("IPP resource_path must start with '/'".into());
    }

    let tcp = TcpStream::connect_timeout(&endpoint.addr, endpoint.timeout)
        .map_err(|e| format!("failed to connect to {}: {e}", endpoint.addr))?;
    let _ = tcp.set_read_timeout(Some(endpoint.timeout));
    let _ = tcp.set_write_timeout(Some(endpoint.timeout));

    if !endpoint.use_tls {
        return Ok((TransportStream::Plain(tcp), None));
    }

    let (cfg, observed) = build_tofu_client_config(endpoint.tls_policy.clone())?;
    let sni_host = endpoint
        .host_header
        .split(':')
        .next()
        .unwrap_or("localhost")
        .to_string();
    let server_name = ServerName::try_from(sni_host)
        .unwrap_or_else(|_| ServerName::from(endpoint.addr.ip()));
    let conn =
        ClientConnection::new(cfg, server_name).map_err(|e| format!("TLS init failed: {e}"))?;
    let mut tls_stream = StreamOwned::new(conn, tcp);
    // Complete TLS handshake immediately so cert errors surface cleanly
    while tls_stream.conn.is_handshaking() {
        tls_stream
            .conn
            .complete_io(&mut tls_stream.sock)
            .map_err(|e| format!("TLS handshake failed: {e}"))?;
    }
    Ok((TransportStream::Tls(Box::new(tls_stream)), Some(observed)))
}

fn write_chunk<W: Write>(w: &mut W, data: &[u8]) -> Result<(), String> {
    if data.is_empty() {
        return Ok(());
    }
    write!(w, "{:x}\r\n", data.len()).map_err(|e| format!("chunk header write error: {e}"))?;
    w.write_all(data)
        .map_err(|e| format!("chunk body write error: {e}"))?;
    w.write_all(b"\r\n")
        .map_err(|e| format!("chunk trailer write error: {e}"))
}

fn parse_status_and_headers(header_bytes: &[u8]) -> Result<(u16, Option<usize>, bool), String> {
    let text = std::str::from_utf8(header_bytes)
        .map_err(|_| "non-UTF8 HTTP response headers".to_string())?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().ok_or_else(|| "empty HTTP response".to_string())?;
    let mut parts = status_line.split_whitespace();
    let _ver = parts.next().ok_or_else(|| "missing HTTP version".to_string())?;
    let code_str = parts
        .next()
        .ok_or_else(|| "missing HTTP status code".to_string())?;
    let status_code: u16 = code_str
        .parse()
        .map_err(|_| format!("invalid HTTP status code: {code_str}"))?;

    let mut content_length = None;
    let mut chunked = false;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse::<usize>().ok();
            } else if k.eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
    }
    Ok((status_code, content_length, chunked))
}

fn read_http_response<R: Read>(stream: &mut R) -> Result<(u16, Vec<u8>), String> {
    let mut raw = Vec::with_capacity(4096);
    let mut buf = [0u8; 4096];

    loop {
        // Read until we have a complete header block
        let header_end = loop {
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            if raw.len() >= MAX_HTTP_HEADER_BYTES {
                return Err("HTTP response headers exceed MAX_HTTP_HEADER_BYTES".into());
            }
            let n = stream
                .read(&mut buf)
                .map_err(|e| format!("HTTP read error: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF reading HTTP response headers".into());
            }
            raw.extend_from_slice(&buf[..n]);
        };

        let (status_code, content_length, chunked) =
            parse_status_and_headers(&raw[..header_end - 4])?;
        raw.drain(..header_end);

        // Skip 1xx interim responses (e.g., 100 Continue)
        if (100..200).contains(&status_code) {
            continue;
        }

        if chunked {
            let body = read_chunked_body(stream, raw)?;
            return Ok((status_code, body));
        }

        if let Some(cl) = content_length {
            if cl > MAX_IPP_RESPONSE_BYTES {
                return Err("HTTP Content-Length exceeds MAX_IPP_RESPONSE_BYTES".into());
            }
            while raw.len() < cl {
                let n = stream
                    .read(&mut buf)
                    .map_err(|e| format!("HTTP body read error: {e}"))?;
                if n == 0 {
                    return Err("unexpected EOF reading HTTP body".into());
                }
                raw.extend_from_slice(&buf[..n]);
            }
            raw.truncate(cl);
            return Ok((status_code, raw));
        }

        // Read until EOF (Connection: close)
        while raw.len() < MAX_IPP_RESPONSE_BYTES {
            let n = stream
                .read(&mut buf)
                .map_err(|e| format!("HTTP EOF-body read error: {e}"))?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
        }
        return Ok((status_code, raw));
    }
}

fn read_chunked_body<R: Read>(stream: &mut R, mut stash: Vec<u8>) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    let mut buf = [0u8; 4096];

    loop {
        while !stash[cursor..].windows(2).any(|w| w == b"\r\n") {
            let n = stream
                .read(&mut buf)
                .map_err(|e| format!("chunk size read error: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF reading chunk size".into());
            }
            stash.extend_from_slice(&buf[..n]);
            if stash.len() > MAX_IPP_RESPONSE_BYTES {
                return Err("chunked response exceeds limit".into());
            }
        }
        let rel = stash[cursor..]
            .windows(2)
            .position(|w| w == b"\r\n")
            .unwrap();
        let line = std::str::from_utf8(&stash[cursor..cursor + rel])
            .map_err(|_| "invalid chunk size line".to_string())?;
        let hex = line.split(';').next().unwrap_or("").trim();
        let chunk_len =
            usize::from_str_radix(hex, 16).map_err(|_| format!("invalid chunk size: {hex}"))?;
        cursor += rel + 2;
        if chunk_len == 0 {
            return Ok(out);
        }
        if out.len().saturating_add(chunk_len) > MAX_IPP_RESPONSE_BYTES {
            return Err("decoded chunked response exceeds MAX_IPP_RESPONSE_BYTES".into());
        }
        let needed = cursor
            .checked_add(chunk_len)
            .and_then(|v| v.checked_add(2))
            .ok_or_else(|| "chunk offset overflow".to_string())?;
        while stash.len() < needed {
            let n = stream
                .read(&mut buf)
                .map_err(|e| format!("chunk data read error: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF reading chunk data".into());
            }
            stash.extend_from_slice(&buf[..n]);
        }
        out.extend_from_slice(&stash[cursor..cursor + chunk_len]);
        cursor = needed;
    }
}

pub fn post_ipp_buffered(
    endpoint: &IppEndpoint,
    ipp_header: &[u8],
    document: &[u8],
) -> Result<HttpIppResponse, String> {
    let (mut stream, observed) = connect_endpoint(endpoint)?;
    let total_len = ipp_header
        .len()
        .checked_add(document.len())
        .ok_or_else(|| "IPP payload size overflow".to_string())?;
    let req_hdr = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        endpoint.resource_path, endpoint.host_header, total_len
    );
    stream
        .write_all(req_hdr.as_bytes())
        .map_err(|e| format!("HTTP header write error: {e}"))?;
    stream
        .write_all(ipp_header)
        .map_err(|e| format!("IPP header write error: {e}"))?;
    if !document.is_empty() {
        stream
            .write_all(document)
            .map_err(|e| format!("IPP document write error: {e}"))?;
    }
    stream
        .flush()
        .map_err(|e| format!("HTTP flush error: {e}"))?;

    let (status_code, body) = read_http_response(&mut stream)?;
    let peer_cert_sha256 = observed.and_then(|o| o.lock().ok().and_then(|g| g.clone()));
    Ok(HttpIppResponse {
        status_code,
        body,
        peer_cert_sha256,
    })
}

pub fn post_ipp_chunked<R: Read>(
    endpoint: &IppEndpoint,
    ipp_header: &[u8],
    document_reader: &mut R,
) -> Result<HttpIppResponse, String> {
    let (mut stream, observed) = connect_endpoint(endpoint)?;
    let req_hdr = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/ipp\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        endpoint.resource_path, endpoint.host_header
    );
    stream
        .write_all(req_hdr.as_bytes())
        .map_err(|e| format!("HTTP header write error: {e}"))?;

    write_chunk(&mut stream, ipp_header)?;
    let mut buf = vec![0u8; STREAM_CHUNK_SIZE];
    loop {
        let n = document_reader
            .read(&mut buf)
            .map_err(|e| format!("document stream read error: {e}"))?;
        if n == 0 {
            break;
        }
        write_chunk(&mut stream, &buf[..n])?;
    }
    stream
        .write_all(b"0\r\n\r\n")
        .map_err(|e| format!("final chunk write error: {e}"))?;
    stream
        .flush()
        .map_err(|e| format!("HTTP flush error: {e}"))?;

    let (status_code, body) = read_http_response(&mut stream)?;
    let peer_cert_sha256 = observed.and_then(|o| o.lock().ok().and_then(|g| g.clone()));
    Ok(HttpIppResponse {
        status_code,
        body,
        peer_cert_sha256,
    })
}
