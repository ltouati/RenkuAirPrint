// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::discovery::discover_airprint_printers;
use crate::ipc::{
    AirPrintRequest, AirPrintResponse, JobRecord, MAX_JOB_BYTES, MAX_JOB_PAGES, MAX_PAGE_BYTES,
    MAX_PAGE_HEIGHT_PX, MAX_PAGE_WIDTH_PX, PrinterTarget, RasterPageHeader, SubmitTicket,
    read_frame, write_frame,
};
use crate::log::{log_error, log_info, log_warn};
use crate::store::{MAX_SAVED_PRINTERS, PrinterStore, valid_printer_id};
use renku_ipp::client::IppClient;
use renku_ipp::http::{
    IppEndpoint, is_allowed_printer_ip, validate_host_header, validate_resource_path,
};
use renku_ipp::model::{ColorMode, JobTicket, PrinterCapabilities};
use renku_ipp::tls::{TofuPolicy, TrustStore};
use renku_mdns::client::MdnsClient;
use renku_pdl::PageSpec;
use renku_pdl::negotiate::{SelectedFormat, negotiate_profile};
use renku_pdl::pdf::{encode_jpeg_page, encode_pdf_document};
use renku_pdl::pwg::PwgRasterEncoder;
use renku_pdl::urf::UrfEncoder;
use std::io::{Cursor, Read};
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_CONCURRENT_CLIENTS: usize = 16;
const MAX_JOB_HISTORY: usize = 64;
const MAX_TRUST_PINS: usize = 128;
const DEFAULT_IPP_TIMEOUT: Duration = Duration::from_secs(15);
const POLL_JOB_IPP_TIMEOUT: Duration = Duration::from_secs(2);
const POLL_JOBS_TOTAL_BUDGET: Duration = Duration::from_secs(4);
const CANCEL_JOB_IPP_TIMEOUT: Duration = Duration::from_secs(5);

fn ipp_job_state_label(state: i32) -> &'static str {
    match state {
        3 | 4 => "pending",
        5 | 6 => "processing",
        7 => "canceled",
        8 => "aborted",
        9 => "completed",
        _ => "submitted",
    }
}

struct ClientSlotGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for ClientSlotGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct AirPrintDaemonHandle {
    pub socket_path: PathBuf,
    pub stop_flag: Arc<AtomicBool>,
    pub join: Option<std::thread::JoinHandle<()>>,
}

impl AirPrintDaemonHandle {
    fn shutdown_inner(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.socket_path);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }

    pub fn stop(mut self) {
        self.shutdown_inner();
    }

    /// Blocks until the IPC accept loop exits cleanly, then removes the Unix socket.
    pub fn wait(mut self) {
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for AirPrintDaemonHandle {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

#[derive(Debug, Clone)]
struct JobEntry {
    record: JobRecord,
    target: PrinterTarget,
    user_name: String,
}

struct SharedState {
    printers_path: PathBuf,
    trust_path: PathBuf,
    allow_loopback: bool,
    printers: Mutex<PrinterStore>,
    trust: Mutex<TrustStore>,
    jobs: Mutex<Vec<JobEntry>>,
    next_job_id: AtomicU64,
}

fn validate_target(target: &PrinterTarget, allow_loopback: bool) -> Result<String, String> {
    if target.port == 0 {
        return Err("invalid printer port 0".into());
    }
    if !is_allowed_printer_ip(IpAddr::V4(target.ip), allow_loopback) {
        return Err(format!(
            "refusing non-LAN printer address {}",
            target.ip
        ));
    }
    validate_host_header(&target.host_header)?;
    let resource_path = if target.resource_path.starts_with('/') {
        target.resource_path.clone()
    } else {
        format!("/{}", target.resource_path)
    };
    validate_resource_path(&resource_path)?;
    Ok(resource_path)
}

fn valid_trust_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key.bytes().all(|b| b.is_ascii_graphic())
}

impl SharedState {
    fn open(state_dir: PathBuf, allow_loopback: bool) -> Result<Self, String> {
        if let Ok(meta) = std::fs::symlink_metadata(&state_dir) {
            if meta.file_type().is_symlink() {
                return Err("refusing to open symlink state directory".into());
            }
        } else {
            std::fs::create_dir_all(&state_dir)
                .map_err(|e| format!("failed creating state dir: {e}"))?;
            let _ = std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o700));
        }
        let printers_path = state_dir.join("printers.json");
        let trust_path = state_dir.join("trust.json");
        let printers = PrinterStore::load(&printers_path)?;
        let trust = TrustStore::load(&trust_path)?;
        Ok(Self {
            printers_path,
            trust_path,
            allow_loopback,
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
        self.resolve_endpoint_with_timeout(target, allow_first_use_tls, DEFAULT_IPP_TIMEOUT, false)
    }

    fn resolve_endpoint_with_timeout(
        &self,
        target: &PrinterTarget,
        allow_first_use_tls: bool,
        timeout: Duration,
        skip_mdns: bool,
    ) -> Result<(IppClient, bool), String> {
        let resource_path = validate_target(target, self.allow_loopback)?;

        let mut ip = target.ip;
        if !skip_mdns
            && let Some(inst) = &target.instance_name
            && !inst.is_empty()
        {
            let mdns = MdnsClient::default();
            if let Ok(Some(fresh_ip)) =
                mdns.resolve_host(&target.host_header, Duration::from_millis(200))
                && is_allowed_printer_ip(IpAddr::V4(fresh_ip), self.allow_loopback)
            {
                ip = fresh_ip;
            }
        }
        let trust_key = target.trust_key();
        let pinned_fp = self
            .trust
            .lock()
            .map_err(|_| "trust store lock poisoned".to_string())?
            .get(&trust_key)
            .map(ToString::to_string);

        // Never allow silent TLS -> plaintext downgrade when a certificate is already pinned.
        if pinned_fp.is_some() && !target.use_tls {
            return Err(
                "refusing plaintext IPP connection to printer with a pinned TLS certificate".into(),
            );
        }

        let (tls_policy, is_pinned) = match pinned_fp {
            Some(fp) => (TofuPolicy::StrictPinned { expected_sha256: fp }, true),
            None if !target.use_tls || allow_first_use_tls => (TofuPolicy::RecordFirstUse, false),
            None => {
                return Err(
                    "printer TLS certificate is not trusted yet; probe and approve first".into(),
                );
            }
        };

        let endpoint = IppEndpoint {
            addr: SocketAddr::from((ip, target.port)),
            host_header: format!("{}:{}", target.host_header, target.port),
            resource_path,
            use_tls: target.use_tls,
            tls_policy,
            timeout,
            allow_loopback: self.allow_loopback,
        };
        Ok((IppClient::new(endpoint, target.ipp_uri()), is_pinned))
    }

    fn record_job(&self, job: JobRecord, target: PrinterTarget, user_name: String) {
        if let Ok(mut list) = self.jobs.lock() {
            list.push(JobEntry {
                record: job,
                target,
                user_name,
            });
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
    spawn_airprintd_with_options(socket_path, state_dir, false)
}

pub fn spawn_airprintd_with_options(
    socket_path: PathBuf,
    state_dir: PathBuf,
    allow_loopback: bool,
) -> Result<AirPrintDaemonHandle, String> {
    if let Some(parent) = socket_path.parent()
        && !parent.as_os_str().is_empty()
    {
        if let Ok(meta) = std::fs::symlink_metadata(parent) {
            if meta.file_type().is_symlink() {
                return Err(format!("refusing to use symlink socket dir {:?}", parent));
            }
        } else {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed creating socket dir: {e}"))?;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    if let Ok(meta) = std::fs::symlink_metadata(&socket_path) {
        if meta.file_type().is_symlink() {
            return Err(format!("refusing to unlink symlink socket {:?}", socket_path));
        }
        if UnixStream::connect(&socket_path).is_ok() {
            return Err(format!(
                "another airprintd instance is already listening on {:?}",
                socket_path
            ));
        }
        std::fs::remove_file(&socket_path)
            .map_err(|e| format!("failed removing stale socket {:?}: {e}", socket_path))?;
    }
    let state = Arc::new(SharedState::open(state_dir, allow_loopback)?);
    let listener = UnixListener::bind(&socket_path)
        .map_err(|e| format!("failed binding airprintd socket {:?}: {e}", socket_path))?;
    let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));

    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_loop = Arc::clone(&stop_flag);
    let active_clients = Arc::new(AtomicUsize::new(0));

    let join = std::thread::Builder::new()
        .name("airprintd-ipc".into())
        .spawn(move || {
            while !stop_loop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if stop_loop.load(Ordering::SeqCst) {
                            drop(stream);
                            break;
                        }
                        let mut acquired = false;
                        let mut cur = active_clients.load(Ordering::SeqCst);
                        while cur < MAX_CONCURRENT_CLIENTS {
                            match active_clients.compare_exchange_weak(
                                cur,
                                cur + 1,
                                Ordering::SeqCst,
                                Ordering::SeqCst,
                            ) {
                                Ok(_) => {
                                    acquired = true;
                                    break;
                                }
                                Err(actual) => cur = actual,
                            }
                        }
                        if !acquired {
                            drop(stream);
                            continue;
                        }
                        let guard = ClientSlotGuard {
                            counter: Arc::clone(&active_clients),
                        };
                        let st = Arc::clone(&state);
                        let _ = std::thread::Builder::new()
                            .name("airprintd-client".into())
                            .spawn(move || {
                                let _guard = guard;
                                handle_client(stream, st);
                            });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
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
            log_info(
                "airprintd",
                &format!(
                    "probe_printer {} (ip={}:{}, tls={}, first_use={})",
                    target.ipp_uri(),
                    target.ip,
                    target.port,
                    target.use_tls,
                    allow_first_use_tls
                ),
            );
            let resp = match state.resolve_endpoint(&target, allow_first_use_tls) {
                Ok((ipp, tls_pinned)) => match ipp.get_printer_attributes() {
                    Ok((capabilities, peer_cert_sha256)) => {
                        log_info(
                            "airprintd",
                            &format!(
                                "probe_printer OK: '{}' ({}), formats={:?}, tls_pinned={}, has_cert={}",
                                capabilities.name,
                                capabilities.make_and_model,
                                capabilities.document_formats,
                                tls_pinned,
                                peer_cert_sha256.is_some()
                            ),
                        );
                        AirPrintResponse::Probed {
                            capabilities,
                            peer_cert_sha256,
                            tls_pinned,
                        }
                    }
                    Err(message) => {
                        log_error(
                            "airprintd",
                            &format!("probe_printer IPP error for {}: {message}", target.ipp_uri()),
                        );
                        AirPrintResponse::Error { message }
                    }
                },
                Err(message) => {
                    log_error(
                        "airprintd",
                        &format!("probe_printer resolve error for {}: {message}", target.ipp_uri()),
                    );
                    AirPrintResponse::Error { message }
                }
            };
            let _ = write_frame(&mut stream, &resp);
        }
        AirPrintRequest::TrustCertificate {
            printer_key,
            sha256_hex,
            replace_existing,
        } => {
            let resp = if !valid_trust_key(&printer_key) {
                AirPrintResponse::Error {
                    message: "invalid printer trust key".into(),
                }
            } else if sha256_hex.len() != 64 || !sha256_hex.bytes().all(|b| b.is_ascii_hexdigit())
            {
                AirPrintResponse::Error {
                    message: "invalid SHA-256 fingerprint".into(),
                }
            } else {
                match state.trust.lock() {
                    Ok(mut guard) => {
                        let existing = guard.get(&printer_key).map(ToString::to_string);
                        if let Some(prev) = existing
                            && !prev.eq_ignore_ascii_case(&sha256_hex)
                            && !replace_existing
                        {
                            AirPrintResponse::Error {
                                message: "a different TLS certificate is already pinned for this printer".into(),
                            }
                        } else if !guard.pins.contains_key(&printer_key)
                            && guard.pins.len() >= MAX_TRUST_PINS
                        {
                            AirPrintResponse::Error {
                                message: "maximum trusted certificates reached".into(),
                            }
                        } else {
                            let mut next = guard.clone();
                            next.pin(&printer_key, &sha256_hex);
                            match next.save_atomic(&state.trust_path) {
                                Ok(()) => {
                                    *guard = next;
                                    log_info(
                                        "airprintd",
                                        &format!("trusted TLS certificate for key={printer_key}"),
                                    );
                                    AirPrintResponse::Ok
                                }
                                Err(message) => {
                                    log_error("airprintd", &format!("save trust store failed: {message}"));
                                    AirPrintResponse::Error { message }
                                }
                            }
                        }
                    }
                    Err(_) => AirPrintResponse::Error {
                        message: "trust store lock poisoned".into(),
                    },
                }
            };
            let _ = write_frame(&mut stream, &resp);
        }
        AirPrintRequest::SavePrinter { printer } => {
            let resp = if !valid_printer_id(&printer.id) {
                AirPrintResponse::Error {
                    message: "invalid printer id".into(),
                }
            } else if let Err(message) = validate_target(&printer.target, state.allow_loopback) {
                AirPrintResponse::Error { message }
            } else {
                match state.printers.lock() {
                    Ok(mut guard) => {
                        if !guard.printers.contains_key(&printer.id)
                            && guard.printers.len() >= MAX_SAVED_PRINTERS
                        {
                            AirPrintResponse::Error {
                                message: "maximum saved printers reached".into(),
                            }
                        } else {
                            let saved_id = printer.id.clone();
                            let saved_name = printer.name.clone();
                            let mut next = guard.clone();
                            next.printers.insert(printer.id.clone(), *printer);
                            match next.save_atomic(&state.printers_path) {
                                Ok(()) => {
                                    *guard = next;
                                    log_info(
                                        "airprintd",
                                        &format!("saved printer id={saved_id} ('{saved_name}')"),
                                    );
                                    AirPrintResponse::Ok
                                }
                                Err(message) => {
                                    log_error("airprintd", &format!("save printer failed: {message}"));
                                    AirPrintResponse::Error { message }
                                }
                            }
                        }
                    }
                    Err(_) => AirPrintResponse::Error {
                        message: "printer store lock poisoned".into(),
                    },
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
                match state.printers.lock() {
                    Ok(mut guard) => {
                        let mut next = guard.clone();
                        next.printers.remove(&id);
                        match next.save_atomic(&state.printers_path) {
                            Ok(()) => {
                                *guard = next;
                                log_info("airprintd", &format!("removed printer id={id}"));
                                AirPrintResponse::Ok
                            }
                            Err(message) => {
                                log_error("airprintd", &format!("remove printer failed: {message}"));
                                AirPrintResponse::Error { message }
                            }
                        }
                    }
                    Err(_) => AirPrintResponse::Error {
                        message: "printer store lock poisoned".into(),
                    },
                }
            };
            let _ = write_frame(&mut stream, &resp);
        }
        AirPrintRequest::ListJobs => {
            // Refresh active jobs from their printers with a tight per-job timeout and
            // overall budget so an offline printer never stalls ListJobs past IPC timeout.
            let active: Vec<(u64, i32, PrinterTarget, String)> = state
                .jobs
                .lock()
                .map(|g| {
                    g.iter()
                        .filter(|e| e.record.is_active())
                        .filter_map(|e| {
                            e.record.remote_job_id.map(|jid| {
                                (
                                    e.record.local_id,
                                    jid,
                                    e.target.clone(),
                                    e.user_name.clone(),
                                )
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let poll_start = Instant::now();
            for (local_id, remote_id, target, user_name) in active {
                if poll_start.elapsed() >= POLL_JOBS_TOTAL_BUDGET {
                    log_warn("airprintd", "list_jobs poll budget exceeded; returning cached states");
                    break;
                }
                if let Ok((ipp, _)) = state.resolve_endpoint_with_timeout(
                    &target,
                    false,
                    POLL_JOB_IPP_TIMEOUT,
                    true,
                ) {
                    match ipp.get_job_attributes(remote_id, &user_name) {
                        Ok(st) => {
                            let next_state = ipp_job_state_label(st.state);
                            if let Ok(mut g) = state.jobs.lock()
                                && let Some(entry) =
                                    g.iter_mut().find(|e| e.record.local_id == local_id)
                            {
                                if entry.record.state != next_state {
                                    log_info(
                                        "airprintd",
                                        &format!(
                                            "job #{local_id} (remote_id={remote_id}) state {} -> {next_state}",
                                            entry.record.state
                                        ),
                                    );
                                }
                                entry.record.state = next_state.into();
                                entry.record.detail = st.state_reasons.join(", ");
                            }
                        }
                        Err(e) => {
                            log_warn(
                                "airprintd",
                                &format!("get_job_attributes failed for remote_id={remote_id}: {e}"),
                            );
                        }
                    }
                }
            }
            let jobs = state
                .jobs
                .lock()
                .map(|g| g.iter().map(|e| e.record.clone()).collect())
                .unwrap_or_default();
            let _ = write_frame(&mut stream, &AirPrintResponse::Jobs { jobs });
        }
        AirPrintRequest::ClearCompletedJobs => {
            if let Ok(mut g) = state.jobs.lock() {
                g.retain(|e| e.record.is_active());
            }
            let _ = write_frame(&mut stream, &AirPrintResponse::Ok);
        }
        AirPrintRequest::CancelJob {
            local_id,
            user_name,
        } => {
            log_info(
                "airprintd",
                &format!("cancel_job local_id={local_id} user={user_name}"),
            );
            let lookup = state.jobs.lock().ok().and_then(|g| {
                g.iter()
                    .find(|j| j.record.local_id == local_id)
                    .and_then(|j| j.record.remote_job_id.map(|jid| (jid, j.target.clone())))
            });
            let resp = match lookup {
                Some((jid, target)) => match state.resolve_endpoint_with_timeout(
                    &target,
                    false,
                    CANCEL_JOB_IPP_TIMEOUT,
                    false,
                ) {
                    Ok((ipp, _)) => match ipp.cancel_job(jid, &user_name) {
                        Ok(()) => {
                            log_info(
                                "airprintd",
                                &format!("cancel_job OK: local_id={local_id} remote_id={jid}"),
                            );
                            if let Ok(mut g) = state.jobs.lock()
                                && let Some(entry) =
                                    g.iter_mut().find(|j| j.record.local_id == local_id)
                            {
                                entry.record.state = "canceled".into();
                            }
                            AirPrintResponse::Ok
                        }
                        Err(message) => {
                            log_warn(
                                "airprintd",
                                &format!("cancel_job failed for remote_id={jid}: {message}"),
                            );
                            // If the job already completed/stopped on the printer (e.g. IPP 0x0404),
                            // refresh its live state so the UI clears the stale active status.
                            if let Ok(st) = ipp.get_job_attributes(jid, &user_name)
                                && let Ok(mut g) = state.jobs.lock()
                                && let Some(entry) =
                                    g.iter_mut().find(|j| j.record.local_id == local_id)
                            {
                                entry.record.state = ipp_job_state_label(st.state).into();
                                entry.record.detail = st.state_reasons.join(", ");
                            }
                            AirPrintResponse::Error { message }
                        }
                    },
                    Err(message) => {
                        log_error("airprintd", &format!("cancel_job resolve error: {message}"));
                        AirPrintResponse::Error { message }
                    }
                },
                None => {
                    log_warn(
                        "airprintd",
                        &format!("cancel_job: local_id={local_id} not found"),
                    );
                    AirPrintResponse::Error {
                        message: "job not found or already cleared".into(),
                    }
                }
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

fn pick_format_and_color(
    caps: &PrinterCapabilities,
    ticket: &SubmitTicket,
) -> Result<(SelectedFormat, ColorMode), String> {
    let prof = negotiate_profile(caps, ticket.dpi, ticket.color_mode)?;
    if let Some(pref) = &ticket.preferred_format {
        let fmt = match pref.as_str() {
            "image/urf" => Some(SelectedFormat::Urf),
            "image/pwg-raster" => Some(SelectedFormat::PwgRaster),
            "application/pdf" => Some(SelectedFormat::Pdf),
            "image/jpeg" => Some(SelectedFormat::Jpeg),
            _ => None,
        };
        if let Some(f) = fmt {
            return Ok((f, prof.color_mode));
        }
    }
    Ok((prof.format, prof.color_mode))
}

fn rgb24_to_gray8(rgb: &[u8]) -> Vec<u8> {
    let mut gray = Vec::with_capacity(rgb.len() / 3);
    for px in rgb.as_chunks::<3>().0 {
        let luma = (77u32 * u32::from(px[0]) + 150u32 * u32::from(px[1]) + 29u32 * u32::from(px[2]))
            >> 8;
        gray.push(luma as u8);
    }
    gray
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

    let (format, negotiated_color) = match pick_format_and_color(&caps, &ticket) {
        Ok(v) => v,
        Err(message) => {
            log_error("airprintd", &format!("format negotiation failed: {message}"));
            let _ = write_frame(stream, &AirPrintResponse::Error { message });
            return;
        }
    };
    log_info(
        "airprintd",
        &format!(
            "submit_raster_job '{}' to {} ({} page(s), format={}, color={:?}, dpi={})",
            ticket.job_name,
            target.ipp_uri(),
            page_count,
            format.mime_type(),
            negotiated_color,
            ticket.dpi
        ),
    );

    if format == SelectedFormat::Jpeg && page_count > 1 {
        let _ = write_frame(
            stream,
            &AirPrintResponse::Error {
                message: "JPEG-only printer cannot accept multi-page jobs in a single document"
                    .into(),
            },
        );
        return;
    }

    // Acknowledge ready to stream pages
    if write_frame(stream, &AirPrintResponse::ReadyForPages).is_err() {
        return;
    }

    let mut pages: Vec<(PageSpec, Vec<u8>)> = Vec::with_capacity(page_count as usize);
    let mut cumulative_bytes: usize = 0;
    for _ in 0..page_count {
        let page_hdr: RasterPageHeader = match read_frame(stream) {
            Ok(h) => h,
            Err(message) => {
                let _ = write_frame(stream, &AirPrintResponse::Error { message });
                return;
            }
        };
        let (mut spec, expected_bytes) = match validate_page_header(page_hdr) {
            Ok(v) => v,
            Err(message) => {
                let _ = write_frame(stream, &AirPrintResponse::Error { message });
                return;
            }
        };
        cumulative_bytes = match cumulative_bytes.checked_add(expected_bytes) {
            Some(total) if total <= MAX_JOB_BYTES => total,
            _ => {
                let _ = write_frame(
                    stream,
                    &AirPrintResponse::Error {
                        message: "job exceeds cumulative MAX_JOB_BYTES (128 MiB)".into(),
                    },
                );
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
        // Honor negotiated monochrome color mode for mono-only printers.
        if negotiated_color == ColorMode::Monochrome && spec.color_mode == ColorMode::Color {
            pixels = rgb24_to_gray8(&pixels);
            spec.color_mode = ColorMode::Monochrome;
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

    // Release raw uncompressed page buffers before HTTP upload.
    drop(pages);

    let doc_bytes = match encoded_doc {
        Ok(b) => b,
        Err(message) => {
            log_error("airprintd", &format!("PDL encode failed: {message}"));
            let _ = write_frame(stream, &AirPrintResponse::Error { message });
            return;
        }
    };
    log_info(
        "airprintd",
        &format!(
            "encoded {} byte(s) as {} for {} (create_job={})",
            doc_bytes.len(),
            format.mime_type(),
            target.ipp_uri(),
            caps.supports_create_job
        ),
    );

    let ipp_ticket = JobTicket {
        job_name: ticket.job_name.clone(),
        user_name: ticket.user_name.clone(),
        document_format: format.mime_type().into(),
        copies: ticket.copies.clamp(1, caps.max_copies),
        color_mode: negotiated_color,
        duplex: ticket.duplex,
        media_name: ticket.media_name.clone(),
        dpi: ticket.dpi as i32,
    };

    let mut cursor = Cursor::new(doc_bytes);
    let submit_res = if caps.supports_create_job {
        ipp.create_job(&ipp_ticket).and_then(|jid| {
            ipp.send_document_stream(
                jid,
                &ipp_ticket.user_name,
                &ipp_ticket.document_format,
                &mut cursor,
            )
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
                state: ipp_job_state_label(status.state).into(),
                detail: status.state_reasons.join(", "),
            };
            log_info(
                "airprintd",
                &format!(
                    "job #{} submitted (remote_id={:?}, printer='{}', state='{}')",
                    job.local_id, job.remote_job_id, job.printer_name, job.state
                ),
            );
            state.record_job(job.clone(), target, ticket.user_name);
            let _ = write_frame(stream, &AirPrintResponse::JobSubmitted { job });
        }
        Err(message) => {
            log_warn(
                "airprintd",
                &format!("job #{local_id} submission failed: {message}"),
            );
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
            state.record_job(job, target, ticket.user_name);
            let _ = write_frame(stream, &AirPrintResponse::Error { message });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_ipp_job_states_and_active_predicates_consistently() {
        assert_eq!(ipp_job_state_label(3), "pending");
        assert_eq!(ipp_job_state_label(4), "pending");
        assert_eq!(ipp_job_state_label(5), "processing");
        assert_eq!(ipp_job_state_label(6), "processing");
        assert_eq!(ipp_job_state_label(7), "canceled");
        assert_eq!(ipp_job_state_label(8), "aborted");
        assert_eq!(ipp_job_state_label(9), "completed");
        assert_eq!(ipp_job_state_label(99), "submitted");

        let make = |state: &str| JobRecord {
            local_id: 1,
            remote_job_id: Some(1),
            printer_name: "HP".into(),
            job_name: "Doc".into(),
            pages: 1,
            document_format: "image/urf".into(),
            state: state.into(),
            detail: String::new(),
        };
        assert!(make("pending").is_active());
        assert!(make("processing").is_active());
        assert!(make("submitted").is_active());
        assert!(!make("completed").is_active());
        assert!(!make("canceled").is_active());
        assert!(!make("aborted").is_active());
        assert!(!make("failed").is_active());
    }
}
