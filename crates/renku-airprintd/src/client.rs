// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::ipc::{
    AirPrintRequest, AirPrintResponse, DiscoveredPrinter, JobRecord, PrinterTarget,
    RasterPageHeader, SavedPrinter, SubmitTicket, default_socket_path, read_frame, write_frame,
};
use crate::log::{log_info, log_warn};
use renku_ipp::model::PrinterCapabilities;
use renku_mdns::client::MdnsClient;
use std::io::{ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

static SPAWN_LOCK: Mutex<()> = Mutex::new(());

fn spawn_detached_daemon(bin: &Path) -> std::io::Result<()> {
    let mut child = Command::new(bin)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // Reap the child handle in a background waiter so exiting daemons never
    // accumulate as <defunct> zombies inside long-lived UI processes.
    let _ = std::thread::Builder::new()
        .name("daemon-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

#[derive(Debug, Clone)]
pub struct AirPrintClient {
    socket_path: PathBuf,
}

impl Default for AirPrintClient {
    fn default() -> Self {
        Self::new(default_socket_path())
    }
}

impl AirPrintClient {
    pub fn new(socket_path: PathBuf) -> Self {
        Self { socket_path }
    }

    /// Ensures `renku-mdnsd` and `renku-airprintd` are running when using the
    /// default socket path (e.g. immediately after `.hpkg` installation before a reboot).
    pub fn ensure_daemon_running(&self) {
        if self.socket_path != default_socket_path() {
            return;
        }
        if UnixStream::connect(&self.socket_path).is_ok() {
            return;
        }
        let _guard = SPAWN_LOCK.lock().ok();
        // Re-check inside lock in case a sibling thread just brought the daemon up.
        if UnixStream::connect(&self.socket_path).is_ok() {
            return;
        }

        // Start shared mDNS daemon first if installed and not yet listening.
        let mdns = MdnsClient::default();
        if mdns.ping().is_err() {
            let mdns_bin = Path::new("/boot/system/bin/renku-mdnsd");
            if mdns_bin.exists() {
                log_info("client", "auto-starting /boot/system/bin/renku-mdnsd");
                match spawn_detached_daemon(mdns_bin) {
                    Ok(()) => {
                        for _ in 0..10 {
                            std::thread::sleep(Duration::from_millis(50));
                            if mdns.ping().is_ok() {
                                break;
                            }
                        }
                    }
                    Err(e) => log_warn("client", &format!("failed spawning renku-mdnsd: {e}")),
                }
            }
        }

        let airprintd_bin = Path::new("/boot/system/bin/renku-airprintd");
        if airprintd_bin.exists() {
            log_info("client", "auto-starting /boot/system/bin/renku-airprintd");
            match spawn_detached_daemon(airprintd_bin) {
                Ok(()) => {
                    for _ in 0..40 {
                        std::thread::sleep(Duration::from_millis(50));
                        if UnixStream::connect(&self.socket_path).is_ok() {
                            log_info("client", "renku-airprintd socket is ready");
                            return;
                        }
                    }
                    log_warn("client", "timed out waiting for renku-airprintd socket");
                }
                Err(e) => log_warn("client", &format!("failed spawning renku-airprintd: {e}")),
            }
        }
    }

    fn connect(&self) -> Result<UnixStream, String> {
        let stream = match UnixStream::connect(&self.socket_path) {
            Ok(s) => s,
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused
                ) && self.socket_path == default_socket_path() =>
            {
                self.ensure_daemon_running();
                UnixStream::connect(&self.socket_path).map_err(|e2| {
                    let msg = format!(
                        "failed to connect to renku-airprintd at {}: {e2}",
                        self.socket_path.display()
                    );
                    log_warn("client", &msg);
                    msg
                })?
            }
            Err(e) => {
                let msg = format!(
                    "failed to connect to renku-airprintd at {}: {e}",
                    self.socket_path.display()
                );
                log_warn("client", &msg);
                return Err(msg);
            }
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
        Ok(stream)
    }

    fn call(&self, req: &AirPrintRequest) -> Result<AirPrintResponse, String> {
        let mut stream = self.connect()?;
        write_frame(&mut stream, req)?;
        read_frame(&mut stream)
    }

    pub fn ping(&self) -> Result<(), String> {
        match self.call(&AirPrintRequest::Ping)? {
            AirPrintResponse::Pong => Ok(()),
            AirPrintResponse::Error { message } => Err(message),
            other => Err(format!("unexpected ping response: {other:?}")),
        }
    }

    pub fn discover(&self, timeout: Duration) -> Result<Vec<DiscoveredPrinter>, String> {
        let timeout_ms = timeout.as_millis().clamp(100, 3_000) as u32;
        match self.call(&AirPrintRequest::DiscoverPrinters { timeout_ms })? {
            AirPrintResponse::Discovered { printers } => Ok(printers),
            AirPrintResponse::Error { message } => Err(message),
            other => Err(format!("unexpected discover response: {other:?}")),
        }
    }

    pub fn probe(
        &self,
        target: PrinterTarget,
        allow_first_use_tls: bool,
    ) -> Result<(PrinterCapabilities, Option<String>, bool), String> {
        match self.call(&AirPrintRequest::ProbePrinter {
            target,
            allow_first_use_tls,
        })? {
            AirPrintResponse::Probed {
                capabilities,
                peer_cert_sha256,
                tls_pinned,
            } => Ok((capabilities, peer_cert_sha256, tls_pinned)),
            AirPrintResponse::Error { message } => Err(message),
            other => Err(format!("unexpected probe response: {other:?}")),
        }
    }

    pub fn trust_certificate(&self, printer_key: &str, sha256_hex: &str) -> Result<(), String> {
        self.trust_certificate_with_replace(printer_key, sha256_hex, false)
    }

    pub fn trust_certificate_with_replace(
        &self,
        printer_key: &str,
        sha256_hex: &str,
        replace_existing: bool,
    ) -> Result<(), String> {
        match self.call(&AirPrintRequest::TrustCertificate {
            printer_key: printer_key.to_string(),
            sha256_hex: sha256_hex.to_string(),
            replace_existing,
        })? {
            AirPrintResponse::Ok => Ok(()),
            AirPrintResponse::Error { message } => Err(message),
            other => Err(format!("unexpected trust response: {other:?}")),
        }
    }

    pub fn save_printer(&self, printer: SavedPrinter) -> Result<(), String> {
        match self.call(&AirPrintRequest::SavePrinter {
            printer: Box::new(printer),
        })? {
            AirPrintResponse::Ok => Ok(()),
            AirPrintResponse::Error { message } => Err(message),
            other => Err(format!("unexpected save_printer response: {other:?}")),
        }
    }

    pub fn list_saved_printers(&self) -> Result<Vec<SavedPrinter>, String> {
        match self.call(&AirPrintRequest::ListSavedPrinters)? {
            AirPrintResponse::SavedPrinters { printers } => Ok(printers),
            AirPrintResponse::Error { message } => Err(message),
            other => Err(format!("unexpected list_saved_printers response: {other:?}")),
        }
    }

    pub fn get_saved_printer(&self, id: &str) -> Result<Option<SavedPrinter>, String> {
        match self.call(&AirPrintRequest::GetSavedPrinter { id: id.to_string() })? {
            AirPrintResponse::SavedPrinter { printer } => Ok(printer),
            AirPrintResponse::Error { message } => Err(message),
            other => Err(format!("unexpected get_saved_printer response: {other:?}")),
        }
    }

    pub fn remove_printer(&self, id: &str) -> Result<(), String> {
        match self.call(&AirPrintRequest::RemovePrinter { id: id.to_string() })? {
            AirPrintResponse::Ok => Ok(()),
            AirPrintResponse::Error { message } => Err(message),
            other => Err(format!("unexpected remove_printer response: {other:?}")),
        }
    }

    pub fn submit_raster_job(
        &self,
        target: PrinterTarget,
        ticket: SubmitTicket,
        pages: &[(RasterPageHeader, &[u8])],
    ) -> Result<JobRecord, String> {
        let mut stream = self.connect()?;
        write_frame(
            &mut stream,
            &AirPrintRequest::SubmitRasterJob {
                target,
                ticket,
                page_count: pages.len() as u32,
            },
        )?;
        match read_frame::<_, AirPrintResponse>(&mut stream)? {
            AirPrintResponse::ReadyForPages => {}
            AirPrintResponse::Error { message } => return Err(message),
            other => return Err(format!("unexpected submit handshake: {other:?}")),
        }

        for (hdr, pixels) in pages {
            write_frame(&mut stream, hdr)?;
            stream
                .write_all(pixels)
                .map_err(|e| format!("failed streaming raster pixels: {e}"))?;
        }
        stream
            .flush()
            .map_err(|e| format!("failed flushing raster job stream: {e}"))?;

        match read_frame::<_, AirPrintResponse>(&mut stream)? {
            AirPrintResponse::JobSubmitted { job } => Ok(job),
            AirPrintResponse::Error { message } => Err(message),
            other => Err(format!("unexpected job result: {other:?}")),
        }
    }

    pub fn list_jobs(&self) -> Result<Vec<JobRecord>, String> {
        match self.call(&AirPrintRequest::ListJobs)? {
            AirPrintResponse::Jobs { jobs } => Ok(jobs),
            AirPrintResponse::Error { message } => Err(message),
            other => Err(format!("unexpected list_jobs response: {other:?}")),
        }
    }

    pub fn clear_completed_jobs(&self) -> Result<(), String> {
        match self.call(&AirPrintRequest::ClearCompletedJobs)? {
            AirPrintResponse::Ok => Ok(()),
            AirPrintResponse::Error { message } => Err(message),
            other => Err(format!("unexpected clear_completed_jobs response: {other:?}")),
        }
    }

    pub fn cancel_job(&self, local_id: u64, user_name: &str) -> Result<(), String> {
        match self.call(&AirPrintRequest::CancelJob {
            local_id,
            user_name: user_name.to_string(),
        })? {
            AirPrintResponse::Ok => Ok(()),
            AirPrintResponse::Error { message } => Err(message),
            other => Err(format!("unexpected cancel_job response: {other:?}")),
        }
    }
}
