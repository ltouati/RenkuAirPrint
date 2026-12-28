// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use renku_ipp::http::{
    IppEndpoint, is_allowed_printer_ip, post_ipp_buffered, post_ipp_chunked, validate_host_header,
    validate_resource_path,
};
use renku_ipp::tls::{TofuPolicy, TrustStore, sha256_fingerprint_hex};
use renku_ipp::wire::{IPP_VERSION_2_0, IppMessage, STATUS_OK};
use std::io::{Cursor, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::time::Duration;

fn read_http_request(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut buf).unwrap();
        assert!(n > 0, "unexpected EOF reading headers");
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let headers = String::from_utf8_lossy(&raw[..header_end]).into_owned();
    let mut rest = raw[header_end..].to_vec();

    if headers.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        let mut decoded = Vec::new();
        let mut cursor = 0usize;
        loop {
            while !rest[cursor..].windows(2).any(|w| w == b"\r\n") {
                let n = stream.read(&mut buf).unwrap();
                assert!(n > 0);
                rest.extend_from_slice(&buf[..n]);
            }
            let rel = rest[cursor..].windows(2).position(|w| w == b"\r\n").unwrap();
            let size_str = std::str::from_utf8(&rest[cursor..cursor + rel]).unwrap().trim();
            let chunk_len = usize::from_str_radix(size_str, 16).unwrap();
            cursor += rel + 2;
            if chunk_len == 0 {
                break;
            }
            while rest.len() < cursor + chunk_len + 2 {
                let n = stream.read(&mut buf).unwrap();
                assert!(n > 0);
                rest.extend_from_slice(&buf[..n]);
            }
            decoded.extend_from_slice(&rest[cursor..cursor + chunk_len]);
            cursor += chunk_len + 2;
        }
        (headers, decoded)
    } else {
        let cl = headers
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while rest.len() < cl {
            let n = stream.read(&mut buf).unwrap();
            assert!(n > 0);
            rest.extend_from_slice(&buf[..n]);
        }
        rest.truncate(cl);
        (headers, rest)
    }
}

#[test]
fn streams_chunked_ipp_request_handles_100_continue_and_chunked_response() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (headers, body) = read_http_request(&mut stream);
        assert!(headers.starts_with("POST /ipp/print HTTP/1.1\r\n"));
        assert!(headers.to_ascii_lowercase().contains("content-type: application/ipp"));
        assert!(headers.to_ascii_lowercase().contains("transfer-encoding: chunked"));

        let (_req_ipp, consumed) = IppMessage::decode(&body).expect("decode streamed IPP header");
        let doc = &body[consumed..];
        assert_eq!(doc.len(), 200_000);
        assert!(doc.iter().all(|&b| b == 0x5A));

        let resp_ipp = IppMessage::new(IPP_VERSION_2_0, STATUS_OK, 1).encode().unwrap();
        // Send 100 Continue followed by chunked 200 OK
        let mut resp = Vec::new();
        resp.extend_from_slice(b"HTTP/1.1 100 Continue\r\n\r\n");
        resp.extend_from_slice(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/ipp\r\nTransfer-Encoding: chunked\r\n\r\n",
        );
        resp.extend_from_slice(format!("{:x}\r\n", resp_ipp.len()).as_bytes());
        resp.extend_from_slice(&resp_ipp);
        resp.extend_from_slice(b"\r\n0\r\n\r\n");
        stream.write_all(&resp).unwrap();
    });

    let endpoint = IppEndpoint {
        addr,
        host_header: "printer.local:631".into(),
        resource_path: "/ipp/print".into(),
        use_tls: false,
        tls_policy: TofuPolicy::RecordFirstUse,
        timeout: Duration::from_secs(3),
        allow_loopback: true,
    };
    let ipp_hdr = IppMessage::new(IPP_VERSION_2_0, 0x0002, 1).encode().unwrap();
    let doc = vec![0x5Au8; 200_000];
    let mut reader = Cursor::new(doc);

    let resp = post_ipp_chunked(&endpoint, &ipp_hdr, &mut reader).expect("chunked post");
    assert_eq!(resp.status_code, 200);
    let (decoded, _) = IppMessage::decode(&resp.body).expect("decode IPP response");
    assert!(decoded.is_ok());
    server.join().unwrap();
}

#[test]
fn buffered_post_and_tofu_trust_store_persistence() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (_headers, body) = read_http_request(&mut stream);
        assert!(!body.is_empty());
        let resp_ipp = IppMessage::new(IPP_VERSION_2_0, STATUS_OK, 2).encode().unwrap();
        let resp_hdr = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\n\r\n",
            resp_ipp.len()
        );
        stream.write_all(resp_hdr.as_bytes()).unwrap();
        stream.write_all(&resp_ipp).unwrap();
    });

    let endpoint = IppEndpoint {
        addr,
        host_header: "printer.local:631".into(),
        resource_path: "/ipp/print".into(),
        use_tls: false,
        tls_policy: TofuPolicy::RecordFirstUse,
        timeout: Duration::from_secs(3),
        allow_loopback: true,
    };
    let ipp_hdr = IppMessage::new(IPP_VERSION_2_0, 0x000B, 2).encode().unwrap();
    let resp = post_ipp_buffered(&endpoint, &ipp_hdr, &[]).expect("buffered post");
    assert_eq!(resp.status_code, 200);
    server.join().unwrap();

    // Trust store atomic save/load & deterministic SHA-256 fingerprint
    let fp = sha256_fingerprint_hex(b"sample-der-certificate");
    assert_eq!(fp.len(), 64);
    assert!(fp.bytes().all(|b| b.is_ascii_hexdigit()));

    let dir = std::env::temp_dir().join(format!("renku-ipp-trust-{}", std::process::id()));
    let path = dir.join("trust.json");
    let mut store = TrustStore::default();
    store.pin("urn:uuid:1234", &fp);
    store.save_atomic(&path).expect("save trust store");
    let loaded = TrustStore::load(&path).expect("load trust store");
    assert_eq!(loaded.get("urn:uuid:1234"), Some(fp.as_str()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_ssrf_targets_bad_paths_and_excessive_1xx_responses() {
    assert!(!is_allowed_printer_ip(
        IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
        false
    ));
    assert!(!is_allowed_printer_ip(
        IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
        false
    ));
    assert!(!is_allowed_printer_ip(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        false
    ));
    assert!(is_allowed_printer_ip(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        true
    ));
    assert!(is_allowed_printer_ip(
        IpAddr::V4(Ipv4Addr::new(192, 168, 86, 50)),
        false
    ));

    assert!(validate_resource_path("/ipp/print HTTP/1.1").is_err());
    assert!(validate_resource_path("/ipp/../admin").is_err());
    assert!(validate_resource_path("/ipp/print\r\nX-Inject: 1").is_err());
    assert!(validate_resource_path("/ipp/print").is_ok());
    assert!(validate_host_header("printer.local:631").is_ok());
    assert!(validate_host_header("printer.local\r\nEvil: 1").is_err());
    assert!(validate_host_header("printer local").is_err());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut stream);
        for _ in 0..8 {
            let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        }
    });
    let endpoint = IppEndpoint {
        addr,
        host_header: "printer.local:631".into(),
        resource_path: "/ipp/print".into(),
        use_tls: false,
        tls_policy: TofuPolicy::RecordFirstUse,
        timeout: Duration::from_secs(2),
        allow_loopback: true,
    };
    let ipp_hdr = IppMessage::new(IPP_VERSION_2_0, 0x000B, 3).encode().unwrap();
    assert!(post_ipp_buffered(&endpoint, &ipp_hdr, &[]).is_err());
    server.join().unwrap();
}
