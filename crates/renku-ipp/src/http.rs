// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::tls::{ObservedFingerprint, TofuPolicy, build_tofu_client_config};
use rustls::pki_types::ServerName;
use rustls::{ClientConnection, StreamOwned};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

pub const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
pub const MAX_IPP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_INTERIM_RESPONSES: usize = 4;
const STREAM_CHUNK_SIZE: usize = 32 * 1024;

#[derive(Debug, Clone)]
pub struct IppEndpoint {
    pub addr: SocketAddr,
    pub host_header: String,
    pub resource_path: String,
    pub use_tls: bool,
    pub tls_policy: TofuPolicy,
    pub timeout: Duration,
    /// Explicitly allow `127.0.0.1` / `::1` targets (for local test printers only).
    pub allow_loopback: bool,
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

impl TransportStream {
    fn set_deadlines(&self, rem: Duration) {
        let dur = Some(rem.max(Duration::from_millis(1)));
        match self {
            TransportStream::Plain(s) => {
                let _ = s.set_read_timeout(dur);
                let _ = s.set_write_timeout(dur);
            }
            TransportStream::Tls(s) => {
                let _ = s.sock.set_read_timeout(dur);
                let _ = s.sock.set_write_timeout(dur);
            }
        }
    }
}

impl Read for TransportStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let res = match self {
                TransportStream::Plain(s) => s.read(buf),
                TransportStream::Tls(s) => s.read(buf),
            };
            match res {
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                other => return other,
            }
        }
    }
}

impl Write for TransportStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        loop {
            let res = match self {
                TransportStream::Plain(s) => s.write(buf),
                TransportStream::Tls(s) => s.write(buf),
            };
            match res {
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                other => return other,
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        loop {
            let res = match self {
                TransportStream::Plain(s) => s.flush(),
                TransportStream::Tls(s) => s.flush(),
            };
            match res {
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                other => return other,
            }
        }
    }
}

/// Returns `true` for RFC 1918 private LAN and non-metadata link-local addresses,
/// plus loopback strictly when `allow_loopback` is enabled (tests).
pub fn is_allowed_printer_ip(ip: IpAddr, allow_loopback: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_loopback() {
                return allow_loopback;
            }
            v4.is_private() || (v4.is_link_local() && v4 != Ipv4Addr::new(169, 254, 169, 254))
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return allow_loopback;
            }
            let seg0 = v6.segments()[0];
            (seg0 & 0xFFC0) == 0xFE80 || (seg0 & 0xFE00) == 0xFC00
        }
    }
}

pub fn validate_host_header(host: &str) -> Result<(), String> {
    if host.is_empty() || host.len() > 255 {
        return Err("invalid HTTP Host header length".into());
    }
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':' | b'[' | b']'))
    {
        return Err("invalid characters in HTTP Host header".into());
    }
    Ok(())
}

pub fn validate_resource_path(path: &str) -> Result<(), String> {
    if !path.starts_with('/') || path.len() > 512 {
        return Err("invalid IPP resource_path".into());
    }
    if path.split('/').any(|seg| seg == "..") {
        return Err("IPP resource_path must not contain '..' segments".into());
    }
    if !path.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'%'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
                    | b'/'
                    | b'?'
            )
    }) {
        return Err("invalid characters in IPP resource_path".into());
    }
    Ok(())
}

fn remaining_budget(deadline: Instant) -> Result<Duration, String> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| "HTTP/IPP request timed out".to_string())
}

fn connect_endpoint(
    endpoint: &IppEndpoint,
    deadline: Instant,
) -> Result<(TransportStream, Option<ObservedFingerprint>), String> {
    if endpoint.addr.port() == 0 {
        return Err("invalid IPP endpoint port 0".into());
    }
    if !is_allowed_printer_ip(endpoint.addr.ip(), endpoint.allow_loopback) {
        return Err(format!(
            "refusing to connect to non-LAN IPP address {}",
            endpoint.addr.ip()
        ));
    }
    validate_host_header(&endpoint.host_header)?;
    validate_resource_path(&endpoint.resource_path)?;

    let rem = remaining_budget(deadline)?;
    let tcp = TcpStream::connect_timeout(&endpoint.addr, rem)
        .map_err(|e| format!("failed to connect to {}: {e}", endpoint.addr))?;
    let rem = remaining_budget(deadline)?;
    let _ = tcp.set_read_timeout(Some(rem));
    let _ = tcp.set_write_timeout(Some(rem));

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
    while tls_stream.conn.is_handshaking() {
        let rem = remaining_budget(deadline)?;
        let _ = tls_stream.sock.set_read_timeout(Some(rem));
        let _ = tls_stream.sock.set_write_timeout(Some(rem));
        match tls_stream.conn.complete_io(&mut tls_stream.sock) {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("TLS handshake failed: {e}")),
        }
    }
    Ok((TransportStream::Tls(Box::new(tls_stream)), Some(observed)))
}

fn write_chunk(w: &mut TransportStream, data: &[u8], deadline: Instant) -> std::io::Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    let rem = deadline
        .checked_duration_since(Instant::now())
        .ok_or_else(|| std::io::Error::new(ErrorKind::TimedOut, "chunk write timed out"))?;
    w.set_deadlines(rem);
    write!(w, "{:x}\r\n", data.len())?;
    w.write_all(data)?;
    w.write_all(b"\r\n")
}

fn parse_status_and_headers(header_bytes: &[u8]) -> Result<(u16, Option<usize>, bool), String> {
    let text = String::from_utf8_lossy(header_bytes);
    let mut lines = text.split("\r\n");
    let status_line = lines.next().ok_or_else(|| "empty HTTP response".to_string())?;
    let mut parts = status_line.split_whitespace();
    let ver = parts.next().ok_or_else(|| "missing HTTP version".to_string())?;
    if !ver.starts_with("HTTP/1.") {
        return Err(format!("unsupported HTTP version: {ver}"));
    }
    let code_str = parts
        .next()
        .ok_or_else(|| "missing HTTP status code".to_string())?;
    let status_code: u16 = code_str
        .parse()
        .map_err(|_| format!("invalid HTTP status code: {code_str}"))?;

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                let parsed = v
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| "invalid HTTP Content-Length header".to_string())?;
                if let Some(prev) = content_length
                    && prev != parsed
                {
                    return Err("conflicting HTTP Content-Length headers".into());
                }
                content_length = Some(parsed);
            } else if k.eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
    }
    Ok((status_code, content_length, chunked))
}

fn read_http_response(
    stream: &mut TransportStream,
    deadline: Instant,
) -> Result<(u16, Vec<u8>), String> {
    let mut raw = Vec::with_capacity(4096);
    let mut buf = [0u8; 4096];
    let mut interim_count = 0usize;

    loop {
        let mut scan_from = 0usize;
        let header_end = loop {
            if let Some(rel) = raw[scan_from..].windows(4).position(|w| w == b"\r\n\r\n") {
                break scan_from + rel + 4;
            }
            if raw.len() >= MAX_HTTP_HEADER_BYTES {
                return Err("HTTP response headers exceed MAX_HTTP_HEADER_BYTES".into());
            }
            scan_from = raw.len().saturating_sub(3);
            stream.set_deadlines(remaining_budget(deadline)?);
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

        // Skip 1xx interim responses (e.g., 100 Continue), bounded to prevent stalls.
        if (100..200).contains(&status_code) {
            interim_count += 1;
            if interim_count > MAX_INTERIM_RESPONSES {
                return Err("too many HTTP 1xx interim responses".into());
            }
            continue;
        }

        if chunked {
            let body = read_chunked_body(stream, raw, deadline)?;
            return Ok((status_code, body));
        }

        if let Some(cl) = content_length {
            if cl > MAX_IPP_RESPONSE_BYTES {
                return Err("HTTP Content-Length exceeds MAX_IPP_RESPONSE_BYTES".into());
            }
            while raw.len() < cl {
                stream.set_deadlines(remaining_budget(deadline)?);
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

        // Read until EOF (Connection: close), returning an error if the response overflows the limit.
        loop {
            stream.set_deadlines(remaining_budget(deadline)?);
            let n = stream
                .read(&mut buf)
                .map_err(|e| format!("HTTP EOF-body read error: {e}"))?;
            if n == 0 {
                break;
            }
            if raw.len().saturating_add(n) > MAX_IPP_RESPONSE_BYTES {
                return Err("HTTP EOF response exceeds MAX_IPP_RESPONSE_BYTES".into());
            }
            raw.extend_from_slice(&buf[..n]);
        }
        return Ok((status_code, raw));
    }
}

fn read_chunked_body(
    stream: &mut TransportStream,
    mut stash: Vec<u8>,
    deadline: Instant,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];

    loop {
        let mut scan_from = 0usize;
        let line_end = loop {
            if let Some(rel) = stash[scan_from..].windows(2).position(|w| w == b"\r\n") {
                break scan_from + rel;
            }
            if stash.len() > 8192 {
                return Err("HTTP chunk header line exceeds limit".into());
            }
            scan_from = stash.len().saturating_sub(1);
            stream.set_deadlines(remaining_budget(deadline)?);
            let n = stream
                .read(&mut buf)
                .map_err(|e| format!("chunk size read error: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF reading chunk size".into());
            }
            stash.extend_from_slice(&buf[..n]);
        };

        let line = std::str::from_utf8(&stash[..line_end])
            .map_err(|_| "invalid chunk size line".to_string())?;
        let hex = line.split(';').next().unwrap_or("").trim();
        let chunk_len =
            usize::from_str_radix(hex, 16).map_err(|_| format!("invalid chunk size: {hex}"))?;
        stash.drain(..line_end + 2);

        if chunk_len == 0 {
            return Ok(out);
        }
        if out.len().saturating_add(chunk_len) > MAX_IPP_RESPONSE_BYTES {
            return Err("decoded chunked response exceeds MAX_IPP_RESPONSE_BYTES".into());
        }
        let needed = chunk_len
            .checked_add(2)
            .ok_or_else(|| "chunk offset overflow".to_string())?;
        while stash.len() < needed {
            stream.set_deadlines(remaining_budget(deadline)?);
            let n = stream
                .read(&mut buf)
                .map_err(|e| format!("chunk data read error: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF reading chunk data".into());
            }
            stash.extend_from_slice(&buf[..n]);
        }
        if &stash[chunk_len..chunk_len + 2] != b"\r\n" {
            return Err("missing CRLF terminator after HTTP chunk".into());
        }
        out.extend_from_slice(&stash[..chunk_len]);
        stash.drain(..needed);
    }
}

pub fn post_ipp_buffered(
    endpoint: &IppEndpoint,
    ipp_header: &[u8],
    document: &[u8],
) -> Result<HttpIppResponse, String> {
    let deadline = Instant::now() + endpoint.timeout;
    let (mut stream, observed) = connect_endpoint(endpoint, deadline)?;
    let total_len = ipp_header
        .len()
        .checked_add(document.len())
        .ok_or_else(|| "IPP payload size overflow".to_string())?;
    let req_hdr = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        endpoint.resource_path, endpoint.host_header, total_len
    );
    stream.set_deadlines(remaining_budget(deadline)?);
    stream
        .write_all(req_hdr.as_bytes())
        .map_err(|e| format!("HTTP header write error: {e}"))?;
    stream
        .write_all(ipp_header)
        .map_err(|e| format!("IPP header write error: {e}"))?;
    if !document.is_empty() {
        stream.set_deadlines(remaining_budget(deadline)?);
        stream
            .write_all(document)
            .map_err(|e| format!("IPP document write error: {e}"))?;
    }
    stream
        .flush()
        .map_err(|e| format!("HTTP flush error: {e}"))?;

    let (status_code, body) = read_http_response(&mut stream, deadline)?;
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
    let deadline = Instant::now() + endpoint.timeout;
    let (mut stream, observed) = connect_endpoint(endpoint, deadline)?;
    let req_hdr = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/ipp\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        endpoint.resource_path, endpoint.host_header
    );

    let write_res: Result<(), std::io::Error> = (|| {
        stream.set_deadlines(
            deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| std::io::Error::new(ErrorKind::TimedOut, "HTTP write timed out"))?,
        );
        stream.write_all(req_hdr.as_bytes())?;
        write_chunk(&mut stream, ipp_header, deadline)?;
        let mut buf = vec![0u8; STREAM_CHUNK_SIZE];
        loop {
            let n = document_reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            write_chunk(&mut stream, &buf[..n], deadline)?;
        }
        stream.write_all(b"0\r\n\r\n")?;
        stream.flush()
    })();

    if let Err(e) = write_res {
        // Printers returning early HTTP 4xx/5xx often close the receive half while we stream.
        if matches!(e.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset)
            && let Ok((status_code, body)) = read_http_response(&mut stream, deadline)
        {
            let peer_cert_sha256 = observed.and_then(|o| o.lock().ok().and_then(|g| g.clone()));
            return Ok(HttpIppResponse {
                status_code,
                body,
                peer_cert_sha256,
            });
        }
        return Err(format!("chunked IPP upload failed: {e}"));
    }

    let (status_code, body) = read_http_response(&mut stream, deadline)?;
    let peer_cert_sha256 = observed.and_then(|o| o.lock().ok().and_then(|g| g.clone()));
    Ok(HttpIppResponse {
        status_code,
        body,
        peer_cert_sha256,
    })
}
