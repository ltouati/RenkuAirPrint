// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use renku_ipp::model::{ColorMode, DuplexMode, PrinterCapabilities};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::net::Ipv4Addr;
use std::path::PathBuf;

pub const MAX_CONTROL_FRAME_BYTES: usize = 256 * 1024;
pub const MAX_PAGE_WIDTH_PX: u32 = 12_000;
pub const MAX_PAGE_HEIGHT_PX: u32 = 18_000;
pub const MAX_PAGE_BYTES: usize = 128 * 1024 * 1024;
pub const MAX_JOB_BYTES: usize = 128 * 1024 * 1024;
pub const MAX_JOB_PAGES: u32 = 1_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredPrinter {
    pub name: String,
    pub model: String,
    pub instance_name: String,
    pub hostname: String,
    pub ip: Ipv4Addr,
    pub port: u16,
    pub resource_path: String,
    pub use_tls: bool,
    pub uuid: Option<String>,
    pub pdl: Vec<String>,
    pub urf: Vec<String>,
    pub color: bool,
    pub duplex: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrinterTarget {
    pub ip: Ipv4Addr,
    pub port: u16,
    pub host_header: String,
    pub resource_path: String,
    pub use_tls: bool,
    pub instance_name: Option<String>,
    pub uuid: Option<String>,
}

impl PrinterTarget {
    pub fn ipp_uri(&self) -> String {
        let scheme = if self.use_tls { "ipps" } else { "ipp" };
        let path = if self.resource_path.starts_with('/') {
            self.resource_path.clone()
        } else {
            format!("/{}", self.resource_path)
        };
        format!("{scheme}://{}:{}{path}", self.host_header, self.port)
    }

    pub fn trust_key(&self) -> String {
        if let Some(raw) = &self.uuid {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let lower = trimmed.to_ascii_lowercase();
                let norm = lower.strip_prefix("urn:uuid:").unwrap_or(&lower);
                return format!("urn:uuid:{norm}");
            }
        }
        format!("{}:{}", self.host_header.to_ascii_lowercase(), self.port)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPrinter {
    pub id: String,
    pub name: String,
    pub model: String,
    pub target: PrinterTarget,
    pub capabilities: Option<PrinterCapabilities>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitTicket {
    pub job_name: String,
    pub user_name: String,
    pub copies: i32,
    pub color_mode: ColorMode,
    pub duplex: DuplexMode,
    pub media_name: Option<String>,
    pub dpi: u32,
    pub preferred_format: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RasterPageHeader {
    pub width_px: u32,
    pub height_px: u32,
    pub dpi: u32,
    pub color_mode: ColorMode,
    pub duplex: DuplexMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRecord {
    pub local_id: u64,
    pub remote_job_id: Option<i32>,
    pub printer_name: String,
    pub job_name: String,
    pub pages: u32,
    pub document_format: String,
    pub state: String,
    pub detail: String,
}

impl JobRecord {
    /// Returns true while the job has not reached a terminal state
    /// (`completed`, `canceled`, `aborted`, or `failed`).
    pub fn is_active(&self) -> bool {
        matches!(self.state.as_str(), "pending" | "processing" | "submitted")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum AirPrintRequest {
    Ping,
    DiscoverPrinters {
        timeout_ms: u32,
    },
    ProbePrinter {
        target: PrinterTarget,
        allow_first_use_tls: bool,
    },
    TrustCertificate {
        printer_key: String,
        sha256_hex: String,
        #[serde(default)]
        replace_existing: bool,
    },
    SavePrinter {
        printer: Box<SavedPrinter>,
    },
    ListSavedPrinters,
    RemovePrinter {
        id: String,
    },
    GetSavedPrinter {
        id: String,
    },
    SubmitRasterJob {
        target: PrinterTarget,
        ticket: SubmitTicket,
        page_count: u32,
    },
    ListJobs,
    ClearCompletedJobs,
    CancelJob {
        local_id: u64,
        user_name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AirPrintResponse {
    Ok,
    Pong,
    Discovered {
        printers: Vec<DiscoveredPrinter>,
    },
    Probed {
        capabilities: PrinterCapabilities,
        peer_cert_sha256: Option<String>,
        tls_pinned: bool,
    },
    SavedPrinters {
        printers: Vec<SavedPrinter>,
    },
    SavedPrinter {
        printer: Option<SavedPrinter>,
    },
    ReadyForPages,
    JobSubmitted {
        job: JobRecord,
    },
    Jobs {
        jobs: Vec<JobRecord>,
    },
    Error {
        message: String,
    },
}

pub fn default_socket_path() -> PathBuf {
    if let Ok(p) = std::env::var("RENKU_AIRPRINTD_SOCKET")
        && !p.is_empty()
    {
        return PathBuf::from(p);
    }
    renku_mdns::ipc::private_runtime_dir().join("renku-airprintd.sock")
}

pub fn default_state_dir() -> PathBuf {
    if let Ok(p) = std::env::var("RENKU_AIRPRINT_STATE_DIR")
        && !p.is_empty()
    {
        return PathBuf::from(p);
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        let haiku_dir = PathBuf::from(&home).join("config/settings/RenkuAirPrint");
        if PathBuf::from(&home).join("config/settings").exists() {
            return haiku_dir;
        }
        return PathBuf::from(home).join(".config/renku-airprint");
    }
    PathBuf::from("/boot/home/config/settings/RenkuAirPrint")
}

pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> Result<(), String> {
    let payload = serde_json::to_vec(msg).map_err(|e| format!("IPC serialize error: {e}"))?;
    if payload.is_empty() || payload.len() > MAX_CONTROL_FRAME_BYTES {
        return Err("IPC control frame exceeds MAX_CONTROL_FRAME_BYTES".into());
    }
    writer
        .write_all(&(payload.len() as u32).to_be_bytes())
        .map_err(|e| format!("IPC write len error: {e}"))?;
    writer
        .write_all(&payload)
        .map_err(|e| format!("IPC write payload error: {e}"))?;
    writer
        .flush()
        .map_err(|e| format!("IPC flush error: {e}"))
}

pub fn read_frame<R: Read, T: for<'de> Deserialize<'de>>(reader: &mut R) -> Result<T, String> {
    let mut len_buf = [0u8; 4];
    reader
        .read_exact(&mut len_buf)
        .map_err(|e| format!("IPC read len error: {e}"))?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_CONTROL_FRAME_BYTES {
        return Err(format!("invalid IPC control frame size: {len}"));
    }
    let mut payload = vec![0u8; len];
    reader
        .read_exact(&mut payload)
        .map_err(|e| format!("IPC read payload error: {e}"))?;
    serde_json::from_slice(&payload).map_err(|e| format!("IPC deserialize error: {e}"))
}
