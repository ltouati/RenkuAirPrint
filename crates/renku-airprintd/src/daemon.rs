// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::discovery::discover_airprint_printers;
use crate::ipc::{
    AirPrintRequest, AirPrintResponse, JobRecord, MAX_JOB_PAGES, MAX_PAGE_BYTES,
    MAX_PAGE_HEIGHT_PX, MAX_PAGE_WIDTH_PX, PrinterTarget, RasterPageHeader, SubmitTicket,
    read_frame, write_frame,
};
use crate::store::{MAX_SAVED_PRINTERS, PrinterStore, valid_printer_id};
use renku_ipp::client::IppClient;
use renku_ipp::http::IppEndpoint;
use renku_ipp::model::{JobTicket, PrinterCapabilities};
use renku_ipp::tls::{TofuPolicy, TrustStore};
use renku_mdns::client::MdnsClient;
use renku_pdl::PageSpec;
use renku_pdl::negotiate::{SelectedFormat, negotiate_profile};
use renku_pdl::pdf::{encode_jpeg_page, encode_pdf_document};
use renku_pdl::pwg::PwgRasterEncoder;
use renku_pdl::urf::UrfEncoder;
use std::io::{Cursor, Read};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAX_CONCURRENT_CLIENTS: usize = 16;
const MAX_JOB_HISTORY: usize = 64;

pub struct AirPrintDaemonHandle {
    pub socket_path: PathBuf,
    pub stop_flag: Arc<AtomicBool>,
    pub join: Option<std::thread::JoinHandle<()>>,
}

impl AirPrintDaemonHandle {
    pub fn stop(mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.socket_path);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

struct SharedState {
    printers_path: PathBuf,
    trust_path: PathBuf,
    printers: Mutex<PrinterStore>,
    trust: Mutex<TrustStore>,
    jobs: Mutex<Vec<JobRecord>>,
    next_job_id: AtomicU64,
}

impl SharedState {
    fn open(state_dir: PathBuf) -> Result<Self, String> {
        std::fs::create_dir_all(&state_dir)
            .map_err(|e| format!("failed creating state dir: {e}"))?;
        let printers_path = state_dir.join("printers.json");
        let trust_path = state_dir.join("trust.json");
        let printers = PrinterStore::load(&printers_path).unwrap_or_default();
        let trust = TrustStore::load(&trust_path).unwrap_or_default();
        Ok(Self {
            printers_path,
            trust_path,
            printers: Mutex::new(printers),
            trust: Mutex::new(trust),
            jobs: Mutex::new(Vec::new()),
            next_job_id: AtomicU64::new(1),
        })
    }

    fn resolve_endpoint(
        &self,
        target: &PrinterTarget,
        allow_first_use_tls: bool,
    ) -> Result<(IppClient, bool), String> {
        let mut ip = target.ip;
        if let Some(inst) = &target.instance_name
            && !inst.is_empty()
        {
            let mdns = MdnsClient::default();
            if let Ok(Some(fresh_ip)) =
                mdns.resolve_host(&target.host_header, Duration::from_millis(200))
            {
                ip = fresh_ip;
            }
        }
        let trust_key = target.trust_key();
        let pinned_fp = self
            .trust
            .lock()
            .ok()
            .and_then(|t| t.get(&trust_key).map(ToString::to_string));

        let (tls_policy, is_pinned) = match pinned_fp {
            Some(fp) => (TofuPolicy::StrictPinned { expected_sha256: fp }, true),
            None if !target.use_tls || allow_first_use_tls => (TofuPolicy::RecordFirstUse, false),
            None => {
                return Err(
                    "printer TLS certificate is not trusted yet; probe and approve first".into(),
                );
            }
        };

        let resource_path = if target.resource_path.starts_with('/') {
            target.resource_path.clone()
        } else {
            format!("/{}", target.resource_path)
        };
        let endpoint = IppEndpoint {
            addr: SocketAddr::from((ip, target.port)),
            host_header: format!("{}:{}", target.host_header, target.port),
            resource_path,
            use_tls: target.use_tls,
            tls_policy,
            timeout: Duration::from_secs(15),
        };
        Ok((IppClient::new(endpoint, target.ipp_uri()), is_pinned))
    }

    fn record_job(&self, job: JobRecord) {
        if let Ok(mut list) = self.jobs.lock() {
            list.push(job);
            if list.len() > MAX_JOB_HISTORY {
                let excess = list.len() - MAX_JOB_HISTORY;
                list.drain(..excess);
            }
        }
    }
}

pub fn spawn_airprintd(
    socket_path: PathBuf,
    state_dir: PathBuf,
) -> Result<AirPrintDaemonHandle, String> {
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating socket dir: {e}"))?;
    }
    if socket_path.exists() {
        let _ = std::fs::remove_file(&socket_path);
    }
    let state = Arc::new(SharedState::open(state_dir)?);
    let listener = UnixListener::bind(&socket_path)
        .map_err(|e| format!("failed binding airprintd socket {:?}: {e}", socket_path))?;
    let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));
    let _ = listener.set_nonblocking(true);

    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_loop = Arc::clone(&stop_flag);
    let active_clients = Arc::new(AtomicUsize::new(0));

    let join = std::thread::Builder::new()
        .name("airprintd-ipc".into())
        .spawn(move || {
            while !stop_loop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if active_clients.load(Ordering::SeqCst) >= MAX_CONCURRENT_CLIENTS {
                            drop(stream);
                            continue;
                        }
                        let st = Arc::clone(&state);
                        let ctr = Arc::clone(&active_clients);
                        ctr.fetch_add(1, Ordering::SeqCst);
                        let _ = std::thread::Builder::new()
                            .name("airprintd-client".into())
                            .spawn(move || {
                                handle_client(stream, st);
                                ctr.fetch_sub(1, Ordering::SeqCst);
                            });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        })
        .map_err(|e| format!("failed spawning airprintd thread: {e}"))?;

    Ok(AirPrintDaemonHandle {
        socket_path,
        stop_flag,
        join: Some(join),
    })
}

fn handle_client(mut stream: UnixStream, state: Arc<SharedState>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let req: AirPrintRequest = match read_frame(&mut stream) {
        Ok(r) => r,
        Err(message) => {
            let _ = write_frame(&mut stream, &AirPrintResponse::Error { message });
            return;
        }
    };

    match req {
        AirPrintRequest::Ping => {
            let _ = write_frame(&mut stream, &AirPrintResponse::Pong);
        }
        AirPrintRequest::DiscoverPrinters { timeout_ms } => {
            let printers = discover_airprint_printers(Duration::from_millis(u64::from(timeout_ms)));
            let _ = write_frame(&mut stream, &AirPrintResponse::Discovered { printers });
        }
        AirPrintRequest::ProbePrinter {
            target,
            allow_first_use_tls,
        } => {
            let resp = match state.resolve_endpoint(&target, allow_first_use_tls) {
                Ok((ipp, tls_pinned)) => match ipp.get_printer_attributes() {
                    Ok((capabilities, peer_cert_sha256)) => AirPrintResponse::Probed {
                        capabilities,
                        peer_cert_sha256,
                        tls_pinned,
                    },
                    Err(message) => AirPrintResponse::Error { message },
                },
                Err(message) => AirPrintResponse::Error { message },
            };
            let _ = write_frame(&mut stream, &resp);
        }
        AirPrintRequest::TrustCertificate {
            printer_key,
            sha256_hex,
        } => {
            let resp = if sha256_hex.len() != 64 || !sha256_hex.bytes().all(|b| b.is_ascii_hexdigit())
            {
                AirPrintResponse::Error {
                    message: "invalid SHA-256 fingerprint".into(),
                }
            } else {
                let mut guard = state.trust.lock().unwrap();
                guard.pin(&printer_key, &sha256_hex);
                match guard.save_atomic(&state.trust_path) {
                    Ok(()) => AirPrintResponse::Ok,
                    Err(message) => AirPrintResponse::Error { message },
                }
            };
            let _ = write_frame(&mut stream, &resp);
        }
        AirPrintRequest::SavePrinter { printer } => {
            let resp = if !valid_printer_id(&printer.id) {
                AirPrintResponse::Error {
                    message: "invalid printer id".into(),
                }
            } else {
                let mut guard = state.printers.lock().unwrap();
                if !guard.printers.contains_key(&printer.id)
                    && guard.printers.len() >= MAX_SAVED_PRINTERS
                {
                    AirPrintResponse::Error {
                        message: "maximum saved printers reached".into(),
                    }
                } else {
                    guard.printers.insert(printer.id.clone(), *printer);
                    match guard.save_atomic(&state.printers_path) {
                        Ok(()) => AirPrintResponse::Ok,
                        Err(message) => AirPrintResponse::Error { message },
                    }
                }
            };
            let _ = write_frame(&mut stream, &resp);
        }
        AirPrintRequest::ListSavedPrinters => {
            let printers = state
                .printers
                .lock()
                .map(|g| g.printers.values().cloned().collect())
                .unwrap_or_default();
            let _ = write_frame(&mut stream, &AirPrintResponse::SavedPrinters { printers });
        }
        AirPrintRequest::GetSavedPrinter { id } => {
            let printer = if valid_printer_id(&id) {
                state
                    .printers
                    .lock()
                    .ok()
                    .and_then(|g| g.printers.get(&id).cloned())
            } else {
                None
            };
            let _ = write_frame(&mut stream, &AirPrintResponse::SavedPrinter { printer });
        }
        AirPrintRequest::RemovePrinter { id } => {
            let resp = if !valid_printer_id(&id) {
                AirPrintResponse::Error {
                    message: "invalid printer id".into(),
                }
            } else {
                let mut guard = state.printers.lock().unwrap();
                guard.printers.remove(&id);
                match guard.save_atomic(&state.printers_path) {
                    Ok(()) => AirPrintResponse::Ok,
                    Err(message) => AirPrintResponse::Error { message },
                }
            };
            let _ = write_frame(&mut stream, &resp);
        }
        AirPrintRequest::ListJobs => {
            let jobs = state
                .jobs
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            let _ = write_frame(&mut stream, &AirPrintResponse::Jobs { jobs });
        }
        AirPrintRequest::CancelJob {
            local_id,
            target,
            user_name,
        } => {
            let remote_id = state
                .jobs
                .lock()
                .ok()
                .and_then(|g| g.iter().find(|j| j.local_id == local_id).and_then(|j| j.remote_job_id));
            let resp = match remote_id {
                Some(jid) => match state.resolve_endpoint(&target, false) {
                    Ok((ipp, _)) => match ipp.cancel_job(jid, &user_name) {
                        Ok(()) => AirPrintResponse::Ok,
                        Err(message) => AirPrintResponse::Error { message },
                    },
                    Err(message) => AirPrintResponse::Error { message },
                },
                None => AirPrintResponse::Error {
                    message: "job not found or has no remote job-id".into(),
                },
            };
            let _ = write_frame(&mut stream, &resp);
        }
        AirPrintRequest::SubmitRasterJob {
            target,
            ticket,
            page_count,
        } => {
            handle_submit_raster_job(&mut stream, &state, target, ticket, page_count);
        }
    }
}

fn validate_page_header(hdr: RasterPageHeader) -> Result<(PageSpec, usize), String> {
    if hdr.width_px == 0
        || hdr.height_px == 0
        || hdr.width_px > MAX_PAGE_WIDTH_PX
        || hdr.height_px > MAX_PAGE_HEIGHT_PX
    {
        return Err(format!(
            "invalid page dimensions {}x{}",
            hdr.width_px, hdr.height_px
        ));
    }
    let spec = PageSpec {
        width_px: hdr.width_px,
        height_px: hdr.height_px,
        dpi: hdr.dpi.clamp(72, 2400),
        color_mode: hdr.color_mode,
        duplex: hdr.duplex,
    };
    let line_bytes = spec.bytes_per_line()?;
    let total = line_bytes
        .checked_mul(hdr.height_px as usize)
        .ok_or_else(|| "page byte size overflow".to_string())?;
    if total > MAX_PAGE_BYTES {
        return Err(format!("page exceeds MAX_PAGE_BYTES ({total} bytes)"));
    }
    Ok((spec, total))
}

fn pick_format(caps: &PrinterCapabilities, ticket: &SubmitTicket) -> Result<SelectedFormat, String> {
    if let Some(pref) = &ticket.preferred_format {
        match pref.as_str() {
            "image/urf" => return Ok(SelectedFormat::Urf),
            "image/pwg-raster" => return Ok(SelectedFormat::PwgRaster),
            "application/pdf" => return Ok(SelectedFormat::Pdf),
            "image/jpeg" => return Ok(SelectedFormat::Jpeg),
            _ => {}
        }
    }
    let prof = negotiate_profile(caps, ticket.dpi, ticket.color_mode)?;
    Ok(prof.format)
}

fn handle_submit_raster_job(
    stream: &mut UnixStream,
    state: &SharedState,
    target: PrinterTarget,
    ticket: SubmitTicket,
    page_count: u32,
) {
    if page_count == 0 || page_count > MAX_JOB_PAGES {
        let _ = write_frame(
            stream,
            &AirPrintResponse::Error {
                message: format!("invalid page_count: {page_count}"),
            },
        );
        return;
    }

    let (ipp, _) = match state.resolve_endpoint(&target, false) {
        Ok(v) => v,
        Err(message) => {
            let _ = write_frame(stream, &AirPrintResponse::Error { message });
            return;
        }
    };

    let (caps, _) = match ipp.get_printer_attributes() {
        Ok(v) => v,
        Err(message) => {
            let _ = write_frame(stream, &AirPrintResponse::Error { message });
            return;
        }
    };

    let format = match pick_format(&caps, &ticket) {
        Ok(f) => f,
        Err(message) => {
            let _ = write_frame(stream, &AirPrintResponse::Error { message });
            return;
        }
    };

    // Acknowledge ready to stream pages
    if write_frame(stream, &AirPrintResponse::ReadyForPages).is_err() {
        return;
    }

    let mut pages: Vec<(PageSpec, Vec<u8>)> = Vec::with_capacity(page_count as usize);
    for _ in 0..page_count {
        let page_hdr: RasterPageHeader = match read_frame(stream) {
            Ok(h) => h,
            Err(message) => {
                let _ = write_frame(stream, &AirPrintResponse::Error { message });
                return;
            }
        };
        let (spec, expected_bytes) = match validate_page_header(page_hdr) {
            Ok(v) => v,
            Err(message) => {
                let _ = write_frame(stream, &AirPrintResponse::Error { message });
                return;
            }
        };
        let mut pixels = vec![0u8; expected_bytes];
        if let Err(e) = stream.read_exact(&mut pixels) {
            let _ = write_frame(
                stream,
                &AirPrintResponse::Error {
                    message: format!("failed reading page raster bytes: {e}"),
                },
            );
            return;
        }
        pages.push((spec, pixels));
    }

    let encoded_doc = match format {
        SelectedFormat::Urf => {
            let res: Result<Vec<u8>, String> = (|| {
                let mut enc = UrfEncoder::new(Vec::new(), page_count)?;
                for (spec, px) in &pages {
                    enc.write_page(*spec, px)?;
                }
                enc.finish()
            })();
            res
        }
        SelectedFormat::PwgRaster => {
            let res: Result<Vec<u8>, String> = (|| {
                let mut enc = PwgRasterEncoder::new(Vec::new())?;
                for (spec, px) in &pages {
                    enc.write_page(*spec, px)?;
                }
                enc.finish()
            })();
            res
        }
        SelectedFormat::Pdf => {
            let refs: Vec<(PageSpec, &[u8])> =
                pages.iter().map(|(s, p)| (*s, p.as_slice())).collect();
            encode_pdf_document(&refs)
        }
        SelectedFormat::Jpeg => encode_jpeg_page(pages[0].0, &pages[0].1, 90),
    };

    let doc_bytes = match encoded_doc {
        Ok(b) => b,
        Err(message) => {
            let _ = write_frame(stream, &AirPrintResponse::Error { message });
            return;
        }
    };

    let ipp_ticket = JobTicket {
        job_name: ticket.job_name.clone(),
        user_name: ticket.user_name.clone(),
        document_format: format.mime_type().into(),
        copies: ticket.copies.clamp(1, caps.max_copies),
        color_mode: ticket.color_mode,
        duplex: ticket.duplex,
        media_name: ticket.media_name.clone(),
        dpi: ticket.dpi as i32,
    };

    let mut cursor = Cursor::new(doc_bytes);
    let submit_res = if caps.supports_create_job {
        ipp.create_job(&ipp_ticket).and_then(|jid| {
            ipp.send_document_stream(jid, &ipp_ticket.user_name, &ipp_ticket.document_format, &mut cursor)
        })
    } else {
        ipp.print_job_stream(&ipp_ticket, &mut cursor)
    };

    let local_id = state.next_job_id.fetch_add(1, Ordering::Relaxed);
    match submit_res {
        Ok(status) => {
            let job = JobRecord {
                local_id,
                remote_job_id: Some(status.job_id),
                printer_name: caps.name,
                job_name: ticket.job_name,
                pages: page_count,
                document_format: format.mime_type().into(),
                state: match status.state {
                    3 | 4 => "pending".into(),
                    5 | 6 => "processing".into(),
                    7 => "canceled".into(),
                    8 => "aborted".into(),
                    9 => "completed".into(),
                    _ => "submitted".into(),
                },
                detail: status.state_reasons.join(", "),
            };
            state.record_job(job.clone());
            let _ = write_frame(stream, &AirPrintResponse::JobSubmitted { job });
        }
        Err(message) => {
            let job = JobRecord {
                local_id,
                remote_job_id: None,
                printer_name: caps.name,
                job_name: ticket.job_name,
                pages: page_count,
                document_format: format.mime_type().into(),
                state: "failed".into(),
                detail: message.clone(),
            };
            state.record_job(job);
            let _ = write_frame(stream, &AirPrintResponse::Error { message });
        }
    }
}
