// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use renku_airprintd::client::AirPrintClient;
use renku_airprintd::daemon::{spawn_airprintd, spawn_airprintd_with_options};
use renku_airprintd::discovery::{deduplicate_printers, resolved_to_printer};
use renku_airprintd::ipc::{PrinterTarget, RasterPageHeader, SavedPrinter, SubmitTicket};
use renku_airprintd::store::valid_printer_id;
use renku_ipp::model::{ColorMode, DuplexMode};
use renku_mdns::cache::ResolvedService;
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_local_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[test]
fn deduplicates_ipps_over_ipp_and_validates_printer_ids() {
    let mut txt = BTreeMap::new();
    txt.insert("rp".into(), Some("ipp/print".into()));
    txt.insert("ty".into(), Some("Brother HL-L2395DW".into()));
    txt.insert("pdl".into(), Some("application/pdf,image/urf,image/pwg-raster".into()));
    txt.insert("urf".into(), Some("W8,SRGB24,RS300-600".into()));
    txt.insert("uuid".into(), Some("abc-123".into()));
    txt.insert("color".into(), Some("T".into()));
    txt.insert("duplex".into(), Some("T".into()));

    let ipp = ResolvedService {
        instance_name: "Office Printer._ipp._tcp.local".into(),
        service_type: "_ipp._tcp.local".into(),
        subtypes: vec!["_universal".into()],
        hostname: "office.local".into(),
        ip: Some(Ipv4Addr::new(192, 168, 1, 80)),
        ipv6: None,
        port: 631,
        txt: txt.clone(),
    };
    let ipps = ResolvedService {
        instance_name: "Office Printer._ipps._tcp.local".into(),
        service_type: "_ipps._tcp.local".into(),
        subtypes: vec!["_universal".into()],
        hostname: "office.local".into(),
        ip: Some(Ipv4Addr::new(192, 168, 1, 80)),
        ipv6: None,
        port: 443,
        txt,
    };

    let p1 = resolved_to_printer(&ipp).expect("convert ipp");
    let p2 = resolved_to_printer(&ipps).expect("convert ipps");
    let dedup = deduplicate_printers(vec![p1, p2]);
    assert_eq!(dedup.len(), 1);
    assert!(dedup[0].use_tls, "IPPS must be preferred over plain IPP");
    assert_eq!(dedup[0].port, 443);

    assert!(valid_printer_id("office-printer_1"));
    assert!(!valid_printer_id("../etc/passwd"));
    assert!(!valid_printer_id("bad/name"));
    assert!(!valid_printer_id(""));
}

#[test]
fn end_to_end_probe_and_print_to_real_cups_ippeveprinter() {
    let bin = Path::new("/usr/sbin/ippeveprinter");
    if !bin.exists() {
        panic!("expected /usr/sbin/ippeveprinter for Linux E2E verification");
    }

    let tmp_root = std::env::temp_dir().join(format!(
        "renku-airprint-e2e-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_root);
    let spool_dir = tmp_root.join("spool");
    let state_dir = tmp_root.join("state");
    let cert_dir = tmp_root.join("certs");
    let err_log = tmp_root.join("ippeveprinter.log");
    let sock_path = tmp_root.join("airprintd.sock");
    std::fs::create_dir_all(&spool_dir).unwrap();
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::create_dir_all(&cert_dir).unwrap();

    let port = free_local_port();
    let log_file = std::fs::File::create(&err_log).unwrap();
    let child = Command::new(bin)
        .args([
            "-v",
            "-n",
            "localhost",
            "-K",
            cert_dir.to_str().unwrap(),
            "-p",
            &port.to_string(),
            "-d",
            spool_dir.to_str().unwrap(),
            "-f",
            "image/urf,image/pwg-raster,application/pdf",
            "-k",
            "-2",
            "-c",
            "/bin/true",
            "-M",
            "RenkuTest",
            "-m",
            "AirPrint Sim 3000",
            "RenkuTestPrinter",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_file))
        .spawn()
        .expect("spawn ippeveprinter");
    let _guard = ChildGuard(child);

    let daemon = spawn_airprintd_with_options(sock_path.clone(), state_dir.clone(), true)
        .expect("spawn airprintd");
    let client = AirPrintClient::new(sock_path.clone());
    client.ping().expect("ping airprintd");

    let target = PrinterTarget {
        ip: Ipv4Addr::LOCALHOST,
        port,
        host_header: "localhost".into(),
        resource_path: "/ipp/print".into(),
        use_tls: false,
        instance_name: None,
        uuid: None,
    };

    // 1. Wait for ippeveprinter to accept IPP and probe real capabilities
    let mut last_err = String::new();
    let mut probed = None;
    for _ in 0..30 {
        match client.probe(target.clone(), true) {
            Ok(v) => {
                probed = Some(v);
                break;
            }
            Err(e) => {
                last_err = e;
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    let (caps, _fp, _pinned) = probed.unwrap_or_else(|| {
        let log = std::fs::read_to_string(&err_log).unwrap_or_default();
        panic!("probe ippeveprinter failed: {last_err}\nippeveprinter log:\n{log}");
    });
    assert!(
        caps.document_formats.iter().any(|f| f == "image/urf" || f == "image/pwg-raster"),
        "expected raster formats from ippeveprinter, got {:?}",
        caps.document_formats
    );
    assert!(!caps.media_sizes.is_empty());

    // 2. Save printer to persistent store and list it back
    client
        .save_printer(SavedPrinter {
            id: "renku-sim".into(),
            name: "Renku Test Printer".into(),
            model: caps.make_and_model.clone(),
            target: target.clone(),
            capabilities: Some(caps.clone()),
        })
        .expect("save printer");
    assert_eq!(client.list_saved_printers().unwrap().len(), 1);

    // 3. Submit a 2-page RGB24 print job via Unix socket -> IPP 2.0 -> ippeveprinter
    let page_hdr = RasterPageHeader {
        width_px: 120,
        height_px: 80,
        dpi: 300,
        color_mode: ColorMode::Color,
        duplex: DuplexMode::OneSided,
    };
    let page1 = vec![0xD0u8; (120 * 80 * 3) as usize];
    let page2 = vec![0x40u8; (120 * 80 * 3) as usize];
    let ticket = SubmitTicket {
        job_name: "Renku TDD Test Page".into(),
        user_name: "ltouati".into(),
        copies: 1,
        color_mode: ColorMode::Color,
        duplex: DuplexMode::OneSided,
        media_name: caps.default_media.clone(),
        dpi: 300,
        preferred_format: None,
    };

    let job = client
        .submit_raster_job(target.clone(), ticket.clone(), &[(page_hdr, &page1), (page_hdr, &page2)])
        .expect("submit 2-page raster job");
    assert!(job.remote_job_id.is_some(), "expected remote IPP job-id");
    assert_eq!(job.pages, 2);

    // Verify ippeveprinter actually spooled the printed document file!
    let spooled_files: Vec<_> = std::fs::read_dir(&spool_dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.metadata().is_ok_and(|m| m.is_file() && m.len() > 32))
        .collect();
    assert!(
        !spooled_files.is_empty(),
        "expected ippeveprinter to spool received raster job file in {:?}",
        spool_dir
    );

    // 4. Submit a PWG Raster job to verify fixed PWG 5102.4 Table 5 offsets against real CUPS.
    // CUPS ippeveprinter simulates single-job printing speed and returns 0x0507 (server-error-busy)
    // briefly while job #1 completes, so retry until the simulated printer is idle again.
    let mut pwg_ticket = ticket.clone();
    pwg_ticket.preferred_format = Some("image/pwg-raster".into());
    let mut pwg_job = None;
    let mut pwg_err = String::new();
    for _ in 0..30 {
        match client.submit_raster_job(target.clone(), pwg_ticket.clone(), &[(page_hdr, &page1)]) {
            Ok(j) => {
                pwg_job = Some(j);
                break;
            }
            Err(e) if e.contains("0x0507") => {
                pwg_err = e;
                std::thread::sleep(Duration::from_millis(150));
            }
            Err(e) => panic!("submit PWG Raster job failed unexpectedly: {e}"),
        }
    }
    let pwg_job = pwg_job.unwrap_or_else(|| panic!("submit PWG Raster job timed out: {pwg_err}"));
    assert_eq!(pwg_job.document_format, "image/pwg-raster");
    assert!(pwg_job.remote_job_id.is_some());

    // Refresh job states and verify ClearCompletedJobs removes finished entries
    let _ = client.list_jobs().expect("list jobs");
    client.clear_completed_jobs().expect("clear completed jobs");

    // 5. Reject oversized page dimensions safely
    let bad_hdr = RasterPageHeader {
        width_px: 99_999,
        height_px: 99_999,
        dpi: 300,
        color_mode: ColorMode::Color,
        duplex: DuplexMode::OneSided,
    };
    assert!(client.submit_raster_job(target, ticket, &[(bad_hdr, &[])]).is_err());

    daemon.stop();
    let _ = std::fs::remove_dir_all(&tmp_root);
}

#[test]
fn enforces_lan_only_ssrf_tofu_overwrite_and_plaintext_downgrade_protection() {
    let tmp_root = std::env::temp_dir().join(format!(
        "renku-airprint-sec-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_root);
    let state_dir = tmp_root.join("state");
    let sock_path = tmp_root.join("airprintd.sock");
    std::fs::create_dir_all(&state_dir).unwrap();

    // Production mode: allow_loopback = false
    let daemon = spawn_airprintd(sock_path.clone(), state_dir.clone()).expect("spawn airprintd");
    // Second daemon on same active socket must fail
    assert!(spawn_airprintd(sock_path.clone(), state_dir.clone()).is_err());

    let client = AirPrintClient::new(sock_path.clone());

    // Loopback & cloud metadata targets must be rejected in production mode
    for bad_ip in [
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::new(169, 254, 169, 254),
        Ipv4Addr::new(8, 8, 8, 8),
    ] {
        let bad_target = PrinterTarget {
            ip: bad_ip,
            port: 631,
            host_header: "evil.local".into(),
            resource_path: "/ipp/print".into(),
            use_tls: false,
            instance_name: None,
            uuid: None,
        };
        assert!(
            client.probe(bad_target.clone(), true).is_err(),
            "must reject non-LAN probe to {bad_ip}"
        );
        assert!(
            client
                .save_printer(SavedPrinter {
                    id: "evil".into(),
                    name: "Evil".into(),
                    model: "Evil".into(),
                    target: bad_target,
                    capabilities: None,
                })
                .is_err(),
            "must reject saving non-LAN target {bad_ip}"
        );
    }

    // Trust key normalization: "ABC-123" and "urn:uuid:abc-123" map to identical key
    let t1 = PrinterTarget {
        ip: Ipv4Addr::new(192, 168, 86, 50),
        port: 631,
        host_header: "hp.local".into(),
        resource_path: "/ipp/print".into(),
        use_tls: true,
        instance_name: None,
        uuid: Some("ABC-123".into()),
    };
    let t2 = PrinterTarget {
        uuid: Some("urn:uuid:abc-123".into()),
        use_tls: false,
        ..t1.clone()
    };
    assert_eq!(t1.trust_key(), t2.trust_key());

    // Pin a cert, then verify overwrite without replace_existing fails, and plaintext downgrade fails
    let fp1 = "a".repeat(64);
    let fp2 = "b".repeat(64);
    client
        .trust_certificate(&t1.trust_key(), &fp1)
        .expect("initial pin");
    assert!(
        client.trust_certificate(&t1.trust_key(), &fp2).is_err(),
        "must reject silent overwrite of existing TOFU pin"
    );
    client
        .trust_certificate_with_replace(&t1.trust_key(), &fp2, true)
        .expect("explicit replace_existing succeeds");

    // Plaintext downgrade to a pinned printer must be refused before any network connect
    let err = client.probe(t2, true).expect_err("must refuse plaintext downgrade");
    assert!(err.contains("pinned TLS"), "unexpected error: {err}");

    daemon.stop();
    let _ = std::fs::remove_dir_all(&tmp_root);
}

#[test]
fn daemon_handle_drop_cleans_socket_and_recovers_from_stale_socket() {
    let tmp_root = std::env::temp_dir().join(format!(
        "renku-airprint-lifecycle-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_root);
    let state_dir = tmp_root.join("state");
    let sock_path = tmp_root.join("airprintd.sock");
    std::fs::create_dir_all(&state_dir).unwrap();

    // Dropping AirPrintDaemonHandle without explicit stop() must still clean up socket
    {
        let _daemon = spawn_airprintd(sock_path.clone(), state_dir.clone()).expect("spawn");
        assert!(sock_path.exists());
        let client = AirPrintClient::new(sock_path.clone());
        client.ping().expect("ping alive daemon");
    }
    assert!(
        !sock_path.exists(),
        "dropping AirPrintDaemonHandle must remove its Unix socket"
    );

    // Simulate a leftover stale socket file (e.g. after abrupt SIGTERM)
    {
        let _listener = std::os::unix::net::UnixListener::bind(&sock_path).expect("bind stale");
    }
    assert!(sock_path.exists());

    // Restarting daemon must safely unlink the stale socket and accept pings
    let daemon = spawn_airprintd(sock_path.clone(), state_dir).expect("recover from stale socket");
    AirPrintClient::new(sock_path.clone())
        .ping()
        .expect("ping recovered daemon");
    daemon.stop();
    assert!(!sock_path.exists());
    let _ = std::fs::remove_dir_all(&tmp_root);
}
