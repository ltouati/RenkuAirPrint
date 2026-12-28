// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use gpui::{
    Context, FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    ParentElement, Render, Styled, Window, div, px, rgb,
};
use renku_airprint::i18n::Catalog;
use renku_airprint::spool::{
    choose_default_dpi, format_fingerprint_lines, haiku_printers_dir,
    register_haiku_printer_folder, render_test_page, slugify_printer_id, test_page_dimensions_px,
    unregister_haiku_printer_folder,
};
use renku_airprintd::client::AirPrintClient;
use renku_airprintd::ipc::{
    DiscoveredPrinter, JobRecord, PrinterTarget, RasterPageHeader, SavedPrinter, SubmitTicket,
};
use renku_airprintd::log::{log_error, log_info};
use renku_ipp::model::{ColorMode, DuplexMode, MarkerInfo, PrinterCapabilities, Resolution};
use renku_kit::HaikuTheme;
use std::net::Ipv4Addr;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AirPrintTab {
    #[default]
    Printers,
    Queue,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AirPrintLaunchOpts {
    pub demo_mode: bool,
    pub demo_tofu: bool,
    pub empty_mode: bool,
    pub initial_tab: AirPrintTab,
}

#[derive(Clone, Copy)]
struct AirPrintPalette {
    bg: u32,
    card: u32,
    control: u32,
    control_hover: u32,
    border: u32,
    text: u32,
    muted: u32,
    accent: u32,
    accent_hover: u32,
    badge_bg: u32,
    badge_text: u32,
    success_bg: u32,
    success_text: u32,
    warn_bg: u32,
    warn_border: u32,
    track_bg: u32,
}

#[derive(Debug, Clone)]
struct PendingTlsApproval {
    printer: DiscoveredPrinter,
    capabilities: PrinterCapabilities,
    fingerprint: String,
}

type ProbeOutcome = Result<(PrinterCapabilities, Option<String>, bool), String>;

enum BgEvent {
    Discovered(Vec<DiscoveredPrinter>),
    SavedLoaded(Vec<SavedPrinter>),
    JobsLoaded(Vec<JobRecord>),
    JobsPollFailed,
    ProbeFinished {
        printer: Box<DiscoveredPrinter>,
        result: Box<ProbeOutcome>,
    },
    PrinterAdded {
        saved: Box<SavedPrinter>,
        warning: Option<String>,
    },
    PrinterRemoved {
        id: String,
        warning: Option<String>,
    },
    JobCanceled {
        local_id: u64,
    },
    StatusNote(String),
    StatusError(String),
}

pub struct AirPrintView {
    focus_handle: FocusHandle,
    theme: HaikuTheme,
    catalog: Catalog,
    active_tab: AirPrintTab,
    client: AirPrintClient,
    discovered: Vec<DiscoveredPrinter>,
    saved: Vec<SavedPrinter>,
    jobs: Vec<JobRecord>,
    scanning: bool,
    polling_jobs: bool,
    demo_mode: bool,
    last_job_poll: Instant,
    status_message: String,
    status_is_error: bool,
    pending_tls: Option<PendingTlsApproval>,
    rx: Receiver<BgEvent>,
    tx: mpsc::SyncSender<BgEvent>,
}

impl Focusable for AirPrintView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl AirPrintView {
    pub fn new(
        theme: HaikuTheme,
        catalog: Catalog,
        launch: AirPrintLaunchOpts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let (tx, rx) = mpsc::sync_channel(32);
        let ready_text = catalog.tr("Ready").to_string();
        let mut view = Self {
            focus_handle,
            theme,
            catalog,
            active_tab: launch.initial_tab,
            client: AirPrintClient::default(),
            discovered: Vec::new(),
            saved: Vec::new(),
            jobs: Vec::new(),
            scanning: false,
            polling_jobs: false,
            demo_mode: launch.demo_mode,
            last_job_poll: Instant::now(),
            status_message: ready_text,
            status_is_error: false,
            pending_tls: None,
            rx,
            tx,
        };

        if launch.demo_mode {
            view.populate_demo_data(launch.demo_tofu);
        } else if launch.empty_mode {
            view.status_message = view.catalog.tr("No nearby printers found").to_string();
        } else {
            log_info("ui", "AirPrint UI started; triggering initial network refresh");
            view.trigger_refresh(cx);
        }

        // Periodic UI poll for background channel updates
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let keep_going = this
                    .update(cx, |view, cx| {
                        let mut dirty = view.drain_bg_events();
                        if !view.demo_mode
                            && !view.polling_jobs
                            && view.active_job_count() > 0
                            && view.last_job_poll.elapsed() >= Duration::from_secs(3)
                        {
                            view.refresh_jobs();
                            dirty = true;
                        }
                        if dirty {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
            }
        })
        .detach();

        view
    }

    fn palette(&self) -> AirPrintPalette {
        if self.theme.is_dark() {
            AirPrintPalette {
                bg: 0x1A1C20,
                card: 0x252830,
                control: 0x2F3440,
                control_hover: 0x3A404F,
                border: 0x393E4A,
                text: 0xF1F4F8,
                muted: 0x9AA3B2,
                accent: 0x3B82F6,
                accent_hover: 0x2563EB,
                badge_bg: 0x2E3B52,
                badge_text: 0xA5C8FF,
                success_bg: 0x1E3A2A,
                success_text: 0x6EE7B7,
                warn_bg: 0x2C271B,
                warn_border: 0xD99B26,
                track_bg: 0x16181D,
            }
        } else {
            AirPrintPalette {
                bg: 0xF2F3F5,
                card: 0xFFFFFF,
                control: 0xF4F5F7,
                control_hover: 0xE6E9EE,
                border: 0xD4D8DF,
                text: 0x1B1F26,
                muted: 0x5A6370,
                accent: 0x336698,
                accent_hover: 0x28537D,
                badge_bg: 0xE8F0FA,
                badge_text: 0x234E7A,
                success_bg: 0xE6F6EC,
                success_text: 0x176B3A,
                warn_bg: 0xFDF8EB,
                warn_border: 0xC88A1E,
                track_bg: 0xE3E6EC,
            }
        }
    }

    fn populate_demo_data(&mut self, show_tofu: bool) {
        let ip1 = Ipv4Addr::new(192, 168, 86, 42);
        let ip2 = Ipv4Addr::new(192, 168, 86, 77);
        let hp_caps = PrinterCapabilities {
            name: "Office HP 9010".into(),
            make_and_model: "HP OfficeJet Pro 9010".into(),
            uuid: Some("urn:uuid:54525320-1111-2222-3333-444455556666".into()),
            state: 3,
            state_reasons: vec!["none".into()],
            document_formats: vec!["image/urf".into(), "application/pdf".into()],
            urf_supported: vec!["W8".into(), "SRGB24".into(), "RS300-600".into()],
            pwg_resolutions: vec![],
            resolutions: vec![Resolution {
                x_dpi: 300,
                y_dpi: 300,
            }],
            media_sizes: vec![],
            default_media: Some("iso_a4_210x297mm".into()),
            color_modes: vec![ColorMode::Color, ColorMode::Monochrome],
            default_color: ColorMode::Color,
            duplex_modes: vec![DuplexMode::OneSided, DuplexMode::TwoSidedLongEdge],
            default_duplex: DuplexMode::TwoSidedLongEdge,
            max_copies: 99,
            supports_create_job: true,
            markers: vec![
                MarkerInfo {
                    name: "Black".into(),
                    level: 84,
                },
                MarkerInfo {
                    name: "Cyan".into(),
                    level: 62,
                },
                MarkerInfo {
                    name: "Magenta".into(),
                    level: 48,
                },
                MarkerInfo {
                    name: "Yellow".into(),
                    level: 71,
                },
            ],
        };

        self.saved = vec![SavedPrinter {
            id: "office-hp-9010".into(),
            name: "Office HP 9010".into(),
            model: "HP OfficeJet Pro 9010".into(),
            target: PrinterTarget {
                ip: ip1,
                port: 631,
                host_header: "hp9010.local".into(),
                resource_path: "/ipp/print".into(),
                use_tls: true,
                instance_name: Some("Office HP 9010._ipps._tcp.local".into()),
                uuid: Some("urn:uuid:54525320-1111-2222-3333-444455556666".into()),
            },
            capabilities: Some(hp_caps.clone()),
        }];

        let brother = DiscoveredPrinter {
            name: "Studio Brother Laser".into(),
            model: "Brother HL-L2395DW".into(),
            instance_name: "Studio Brother Laser._ipps._tcp.local".into(),
            hostname: "brother-studio.local".into(),
            ip: ip2,
            port: 631,
            resource_path: "/ipp/print".into(),
            use_tls: true,
            uuid: Some("urn:uuid:88990011-aaaa-bbbb-cccc-ddddeeeeffff".into()),
            pdl: vec!["image/urf".into(), "image/pwg-raster".into()],
            urf: vec!["W8".into(), "RS300-600".into()],
            color: false,
            duplex: true,
            note: Some("2nd Floor".into()),
        };
        self.discovered = vec![brother.clone()];

        if show_tofu {
            self.pending_tls = Some(PendingTlsApproval {
                printer: brother,
                capabilities: hp_caps,
                fingerprint:
                    "9b74c9897bac770ffc029102a200c5de3f1a4e8c92b014d56a7c33881122aabb".into(),
            });
            self.status_message = self
                .catalog
                .tr("Verify the printer certificate to finish setup")
                .to_string();
        } else {
            self.status_message = self.catalog.tr("Ready").to_string();
        }

        self.jobs = vec![
            JobRecord {
                local_id: 1,
                remote_job_id: Some(14),
                printer_name: "Office HP 9010".into(),
                job_name: "RenkuOS Architecture Notes.pdf".into(),
                pages: 4,
                document_format: "image/urf".into(),
                state: "completed".into(),
                detail: String::new(),
            },
            JobRecord {
                local_id: 2,
                remote_job_id: Some(15),
                printer_name: "Office HP 9010".into(),
                job_name: "Boarding Pass".into(),
                pages: 1,
                document_format: "image/urf".into(),
                state: "processing".into(),
                detail: String::new(),
            },
        ];
    }

    fn drain_bg_events(&mut self) -> bool {
        let mut changed = false;
        while let Ok(ev) = self.rx.try_recv() {
            changed = true;
            match ev {
                BgEvent::Discovered(list) => {
                    self.scanning = false;
                    self.discovered = list;
                    self.status_is_error = false;
                    self.status_message = if self.discovered.is_empty() {
                        self.catalog.tr("No nearby printers found").to_string()
                    } else {
                        format!(
                            "{} {}",
                            self.discovered.len(),
                            self.catalog.tr("nearby printer(s)")
                        )
                    };
                }
                BgEvent::SavedLoaded(list) => {
                    self.saved = list;
                }
                BgEvent::JobsLoaded(list) => {
                    self.polling_jobs = false;
                    self.jobs = list;
                }
                BgEvent::JobsPollFailed => {
                    // Preserve existing queue items on transient IPC error so active
                    // jobs do not disappear and auto-polling continues.
                    self.polling_jobs = false;
                }
                BgEvent::ProbeFinished { printer, result } => match *result {
                    Ok((caps, Some(fp), false)) if printer.use_tls => {
                        self.pending_tls = Some(PendingTlsApproval {
                            printer: *printer,
                            capabilities: caps,
                            fingerprint: fp,
                        });
                        self.status_is_error = false;
                        self.status_message = self
                            .catalog
                            .tr("Verify the printer certificate to finish setup")
                            .to_string();
                    }
                    Ok((caps, _, _)) => {
                        self.spawn_finish_add_printer(*printer, caps, None);
                    }
                    Err(e) => {
                        log_error(
                            "ui",
                            &format!("probe failed for '{}': {e}", printer.name),
                        );
                        self.status_is_error = true;
                        self.status_message =
                            format!("{}: {e}", self.catalog.tr("Could not connect to printer"));
                    }
                },
                BgEvent::PrinterAdded { saved, warning } => {
                    let name = saved.name.clone();
                    self.saved.retain(|p| p.id != saved.id);
                    self.saved.push(*saved);
                    if let Some(warn) = warning {
                        self.status_is_error = true;
                        self.status_message = warn;
                    } else {
                        self.status_is_error = false;
                        self.status_message = format!("{} {}", self.catalog.tr("Added"), name);
                    }
                }
                BgEvent::PrinterRemoved { id, warning } => {
                    self.saved.retain(|p| p.id != id);
                    if let Some(warn) = warning {
                        self.status_is_error = true;
                        self.status_message = warn;
                    } else {
                        self.status_is_error = false;
                        self.status_message = self.catalog.tr("Printer removed").to_string();
                    }
                }
                BgEvent::JobCanceled { local_id } => {
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.local_id == local_id) {
                        job.state = "canceled".into();
                    }
                    self.status_is_error = false;
                    self.status_message = self.catalog.tr("Print job canceled").to_string();
                }
                BgEvent::StatusNote(note) => {
                    self.status_is_error = false;
                    self.status_message = note;
                }
                BgEvent::StatusError(err) => {
                    self.status_is_error = true;
                    self.status_message = err;
                }
            }
        }
        changed
    }

    fn trigger_refresh(&mut self, cx: &mut Context<Self>) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        self.status_is_error = false;
        self.status_message = self.catalog.tr("Scanning local network...").to_string();
        let tx = self.tx.clone();
        let client = self.client.clone();
        std::thread::spawn(move || {
            client.ensure_daemon_running();
            if let Ok(saved) = client.list_saved_printers() {
                let _ = tx.send(BgEvent::SavedLoaded(saved));
            }
            if let Ok(jobs) = client.list_jobs() {
                let _ = tx.send(BgEvent::JobsLoaded(jobs));
            }
            match client.discover(Duration::from_millis(1200)) {
                Ok(list) => {
                    let _ = tx.send(BgEvent::Discovered(list));
                }
                Err(e) => {
                    log_error("ui", &format!("daemon discover failed ({e}); falling back to direct mDNS"));
                    let direct = renku_airprintd::discovery::discover_airprint_printers(
                        Duration::from_millis(800),
                    );
                    let _ = tx.send(BgEvent::Discovered(direct));
                }
            }
        });
        cx.notify();
    }

    fn start_add_discovered(&mut self, printer: DiscoveredPrinter, cx: &mut Context<Self>) {
        log_info(
            "ui",
            &format!(
                "user clicked Add for '{}' ({}:{}, tls={})",
                printer.name, printer.ip, printer.port, printer.use_tls
            ),
        );
        self.status_is_error = false;
        self.status_message = format!("{} {}...", self.catalog.tr("Connecting to"), printer.name);
        let target = PrinterTarget {
            ip: printer.ip,
            port: printer.port,
            host_header: printer.hostname.clone(),
            resource_path: printer.resource_path.clone(),
            use_tls: printer.use_tls,
            instance_name: Some(printer.instance_name.clone()),
            uuid: printer.uuid.clone(),
        };
        let tx = self.tx.clone();
        let client = self.client.clone();
        std::thread::spawn(move || {
            let result = client.probe(target, true);
            let _ = tx.send(BgEvent::ProbeFinished {
                printer: Box::new(printer),
                result: Box::new(result),
            });
        });
        cx.notify();
    }

    fn spawn_finish_add_printer(
        &mut self,
        printer: DiscoveredPrinter,
        caps: PrinterCapabilities,
        trust_fp: Option<String>,
    ) {
        let saved = SavedPrinter {
            id: slugify_printer_id(&printer.name),
            name: printer.name,
            model: caps.make_and_model.clone(),
            target: PrinterTarget {
                ip: printer.ip,
                port: printer.port,
                host_header: printer.hostname,
                resource_path: printer.resource_path,
                use_tls: printer.use_tls,
                instance_name: Some(printer.instance_name),
                uuid: caps.uuid.clone().or(printer.uuid),
            },
            capabilities: Some(caps),
        };
        let tx = self.tx.clone();
        let client = self.client.clone();
        let save_err_prefix = self.catalog.tr("Could not save printer").to_string();
        std::thread::spawn(move || {
            if let Some(fp) = trust_fp
                && let Err(e) = client.trust_certificate(&saved.target.trust_key(), &fp)
            {
                let _ = tx.send(BgEvent::StatusError(format!("{save_err_prefix}: {e}")));
                return;
            }
            if let Err(e) = client.save_printer(saved.clone()) {
                let _ = tx.send(BgEvent::StatusError(format!("{save_err_prefix}: {e}")));
                return;
            }
            let warning = register_haiku_printer_folder(&haiku_printers_dir(), &saved)
                .err()
                .map(|e| format!("{save_err_prefix}: {e}"));
            let _ = tx.send(BgEvent::PrinterAdded {
                saved: Box::new(saved),
                warning,
            });
        });
    }

    fn approve_pending_tls(&mut self, cx: &mut Context<Self>) {
        if let Some(pending) = self.pending_tls.take() {
            self.status_is_error = false;
            self.status_message = self.catalog.tr("Saving printer...").to_string();
            self.spawn_finish_add_printer(
                pending.printer,
                pending.capabilities,
                Some(pending.fingerprint),
            );
            cx.notify();
        }
    }

    fn print_test_page(&mut self, printer: SavedPrinter, cx: &mut Context<Self>) {
        self.status_is_error = false;
        self.status_message = format!(
            "{} {}...",
            self.catalog.tr("Sending test page to"),
            printer.name
        );
        let tx = self.tx.clone();
        let client = self.client.clone();
        let sent_label = self.catalog.tr("Test page sent").to_string();
        let failed_label = self.catalog.tr("Test page failed").to_string();
        std::thread::spawn(move || {
            let color_mode = printer
                .capabilities
                .as_ref()
                .map(|c| {
                    if c.color_modes.contains(&ColorMode::Color) {
                        ColorMode::Color
                    } else {
                        ColorMode::Monochrome
                    }
                })
                .unwrap_or(ColorMode::Color);
            let dpi = choose_default_dpi(&printer).clamp(72, 600) as u32;
            let (width_px, height_px) = test_page_dimensions_px(&printer, dpi);
            let hdr = RasterPageHeader {
                width_px,
                height_px,
                dpi,
                color_mode,
                duplex: DuplexMode::OneSided,
            };
            let pixels = render_test_page(width_px, height_px, color_mode);
            let ticket = SubmitTicket {
                job_name: "RenkuOS AirPrint Test Page".into(),
                user_name: std::env::var("USER").unwrap_or_else(|_| "user".into()),
                copies: 1,
                color_mode,
                duplex: DuplexMode::OneSided,
                media_name: printer
                    .capabilities
                    .as_ref()
                    .and_then(|c| c.default_media.clone()),
                dpi,
                preferred_format: None,
            };
            match client.submit_raster_job(printer.target, ticket, &[(hdr, &pixels)]) {
                Ok(job) => {
                    let _ = tx.send(BgEvent::StatusNote(format!(
                        "{sent_label} (#{})",
                        job.remote_job_id.unwrap_or(job.local_id as i32)
                    )));
                    if let Ok(jobs) = client.list_jobs() {
                        let _ = tx.send(BgEvent::JobsLoaded(jobs));
                    }
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::StatusError(format!("{failed_label}: {e}")));
                }
            }
        });
        cx.notify();
    }

    fn remove_saved(&mut self, printer: SavedPrinter, cx: &mut Context<Self>) {
        let tx = self.tx.clone();
        let client = self.client.clone();
        let err_prefix = self.catalog.tr("Could not remove printer").to_string();
        std::thread::spawn(move || {
            if let Err(e) = client.remove_printer(&printer.id) {
                let _ = tx.send(BgEvent::StatusError(format!("{err_prefix}: {e}")));
                return;
            }
            let warning = unregister_haiku_printer_folder(&haiku_printers_dir(), &printer.name)
                .err()
                .map(|e| format!("{err_prefix}: {e}"));
            let _ = tx.send(BgEvent::PrinterRemoved {
                id: printer.id,
                warning,
            });
        });
        cx.notify();
    }

    fn active_job_count(&self) -> usize {
        self.jobs.iter().filter(|j| j.is_active()).count()
    }

    fn refresh_jobs(&mut self) {
        if self.polling_jobs {
            return;
        }
        self.polling_jobs = true;
        self.last_job_poll = Instant::now();
        let tx = self.tx.clone();
        let client = self.client.clone();
        std::thread::spawn(move || match client.list_jobs() {
            Ok(jobs) => {
                let _ = tx.send(BgEvent::JobsLoaded(jobs));
            }
            Err(e) => {
                log_error("ui", &format!("queue refresh failed: {e}"));
                let _ = tx.send(BgEvent::JobsPollFailed);
            }
        });
    }

    fn clear_completed_jobs(&mut self, cx: &mut Context<Self>) {
        let tx = self.tx.clone();
        let client = self.client.clone();
        std::thread::spawn(move || match client.clear_completed_jobs() {
            Ok(()) => {
                if let Ok(jobs) = client.list_jobs() {
                    let _ = tx.send(BgEvent::JobsLoaded(jobs));
                }
            }
            Err(e) => {
                log_error("ui", &format!("clear_completed_jobs failed: {e}"));
                let _ = tx.send(BgEvent::StatusError(e));
            }
        });
        self.jobs.retain(JobRecord::is_active);
        cx.notify();
    }

    fn cancel_print_job(&mut self, local_id: u64, cx: &mut Context<Self>) {
        log_info("ui", &format!("user clicked Cancel for job #{local_id}"));
        let tx = self.tx.clone();
        let client = self.client.clone();
        let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
        let err_prefix = self.catalog.tr("Could not cancel job").to_string();
        std::thread::spawn(move || match client.cancel_job(local_id, &user) {
            Ok(()) => {
                let _ = tx.send(BgEvent::JobCanceled { local_id });
                if let Ok(jobs) = client.list_jobs() {
                    let _ = tx.send(BgEvent::JobsLoaded(jobs));
                }
            }
            Err(e) => {
                log_error("ui", &format!("cancel job #{local_id} failed: {e}"));
                if let Ok(jobs) = client.list_jobs() {
                    let _ = tx.send(BgEvent::JobsLoaded(jobs));
                }
                let _ = tx.send(BgEvent::StatusError(format!("{err_prefix}: {e}")));
            }
        });
        cx.notify();
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        match ev.keystroke.key.as_str() {
            "escape" if self.pending_tls.is_some() => {
                self.pending_tls = None;
                self.status_is_error = false;
                self.status_message = self.catalog.tr("Ready").to_string();
                cx.notify();
            }
            "f5" => {
                self.trigger_refresh(cx);
            }
            "r" if ev.keystroke.modifiers.control || ev.keystroke.modifiers.platform => {
                self.trigger_refresh(cx);
            }
            _ => {}
        }
    }

    fn localized_job_state(&self, state: &str) -> (&str, bool) {
        match state {
            "completed" => (self.catalog.tr("Completed"), true),
            "processing" => (self.catalog.tr("Printing"), false),
            "pending" | "submitted" => (self.catalog.tr("Waiting"), false),
            "canceled" => (self.catalog.tr("Canceled"), false),
            "aborted" | "failed" => (self.catalog.tr("Failed"), false),
            _ => (self.catalog.tr("Waiting"), false),
        }
    }

    fn localized_marker_name<'a>(&'a self, name: &'a str) -> &'a str {
        let lower = name.to_ascii_lowercase();
        if lower == "black" || lower == "black ink" {
            self.catalog.tr("Black")
        } else if lower == "cyan" || lower == "cyan ink" {
            self.catalog.tr("Cyan")
        } else if lower == "magenta" || lower == "magenta ink" {
            self.catalog.tr("Magenta")
        } else if lower == "yellow" || lower == "yellow ink" {
            self.catalog.tr("Yellow")
        } else if lower.contains("tri-color") || lower.contains("tricolor") || lower == "color ink" {
            self.catalog.tr("Color")
        } else {
            name
        }
    }
}

impl Render for AirPrintView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.focus_handle.is_focused(window) {
            window.focus(&self.focus_handle, cx);
        }
        let p = self.palette();
        let tab_printers_active = self.active_tab == AirPrintTab::Printers;
        let tab_queue_active = self.active_tab == AirPrintTab::Queue;

        let mut root = div()
            .id("airprint-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .bg(rgb(p.bg))
            .text_color(rgb(p.text))
            .flex()
            .flex_col()
            .p(px(16.0))
            .gap(px(12.0));

        // Top toolbar: segmented tabs + Refresh action
        root = root.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("tab-printers")
                                .px(px(14.0))
                                .py(px(6.0))
                                .rounded(px(5.0))
                                .border_1()
                                .border_color(rgb(if tab_printers_active {
                                    p.accent
                                } else {
                                    p.border
                                }))
                                .bg(rgb(if tab_printers_active {
                                    p.accent
                                } else {
                                    p.control
                                }))
                                .text_color(rgb(if tab_printers_active {
                                    0xFFFFFF
                                } else {
                                    p.text
                                }))
                                .text_sm()
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.active_tab = AirPrintTab::Printers;
                                        cx.notify();
                                    }),
                                )
                                .child(self.catalog.tr("Printers").to_string()),
                        )
                        .child(
                            div()
                                .id("tab-queue")
                                .px(px(14.0))
                                .py(px(6.0))
                                .rounded(px(5.0))
                                .border_1()
                                .border_color(rgb(if tab_queue_active {
                                    p.accent
                                } else {
                                    p.border
                                }))
                                .bg(rgb(if tab_queue_active {
                                    p.accent
                                } else {
                                    p.control
                                }))
                                .text_color(rgb(if tab_queue_active {
                                    0xFFFFFF
                                } else {
                                    p.text
                                }))
                                .text_sm()
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.active_tab = AirPrintTab::Queue;
                                        this.refresh_jobs();
                                        cx.notify();
                                    }),
                                )
                                .child({
                                    let active = self.active_job_count();
                                    if active > 0 {
                                        format!("{} ({active})", self.catalog.tr("Queue"))
                                    } else {
                                        self.catalog.tr("Queue").to_string()
                                    }
                                }),
                        ),
                )
                .child(
                    div()
                        .id("btn-refresh")
                        .px(px(14.0))
                        .py(px(6.0))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.control))
                        .hover(|s| s.bg(rgb(p.control_hover)))
                        .text_color(rgb(p.text))
                        .text_sm()
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.trigger_refresh(cx);
                            }),
                        )
                        .child(if self.scanning {
                            self.catalog.tr("Scanning...").to_string()
                        } else {
                            self.catalog.tr("Refresh").to_string()
                        }),
                ),
        );

        root = root.child(div().w_full().h(px(1.0)).bg(rgb(p.border)));

        // Optional TOFU TLS certificate verification banner (full 256-bit SHA-256 on two lines)
        if let Some(pending) = &self.pending_tls {
            let (fp_line1, fp_line2) = format_fingerprint_lines(&pending.fingerprint);
            let pname = pending.printer.name.clone();
            root = root.child(
                div()
                    .p(px(12.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(p.warn_border))
                    .bg(rgb(p.warn_bg))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(div().text_sm().child(format!(
                        "{} {}",
                        self.catalog.tr("Trust printer certificate:"),
                        pname
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child(self.catalog.tr("Certificate fingerprint").to_string()),
                            )
                            .child(
                                div()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(4.0))
                                    .bg(rgb(p.track_bg))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(div().text_xs().text_color(rgb(p.text)).child(fp_line1))
                                    .children((!fp_line2.is_empty()).then(|| {
                                        div().text_xs().text_color(rgb(p.text)).child(fp_line2)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .pt(px(2.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("btn-trust-tls")
                                    .px(px(14.0))
                                    .py(px(5.0))
                                    .rounded(px(5.0))
                                    .bg(rgb(p.accent))
                                    .hover(|s| s.bg(rgb(p.accent_hover)))
                                    .text_color(rgb(0xFFFFFF))
                                    .text_xs()
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.approve_pending_tls(cx);
                                        }),
                                    )
                                    .child(self.catalog.tr("Trust & Add").to_string()),
                            )
                            .child(
                                div()
                                    .id("btn-cancel-tls")
                                    .px(px(14.0))
                                    .py(px(5.0))
                                    .rounded(px(5.0))
                                    .border_1()
                                    .border_color(rgb(p.border))
                                    .bg(rgb(p.control))
                                    .hover(|s| s.bg(rgb(p.control_hover)))
                                    .text_color(rgb(p.text))
                                    .text_xs()
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.pending_tls = None;
                                            this.status_is_error = false;
                                            this.status_message =
                                                this.catalog.tr("Ready").to_string();
                                            cx.notify();
                                        }),
                                    )
                                    .child(self.catalog.tr("Cancel").to_string()),
                            ),
                    ),
            );
        }

        // Main content area
        let mut content = div().flex_1().flex().flex_col().gap(px(10.0));

        if tab_printers_active {
            content = content.child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(self.catalog.tr("MY PRINTERS").to_string()),
            );

            if self.saved.is_empty() {
                let empty_saved_msg = if self.discovered.is_empty() {
                    self.catalog.tr("No AirPrint printers added yet.")
                } else {
                    self.catalog
                        .tr("No AirPrint printers added yet. Pick one below.")
                };
                content = content.child(
                    div()
                        .p(px(14.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.card))
                        .text_sm()
                        .text_color(rgb(p.muted))
                        .child(empty_saved_msg.to_string()),
                );
            } else {
                for (idx, printer) in self.saved.iter().cloned().enumerate() {
                    let p_test = printer.clone();
                    let p_rem = printer.clone();
                    let mut card = div()
                        .p(px(12.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.card))
                        .flex()
                        .flex_col()
                        .gap(px(8.0));

                    let title_row = div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(div().text_sm().child(printer.name.clone()))
                        .children(printer.target.use_tls.then(|| {
                            div()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(rgb(p.badge_bg))
                                .text_color(rgb(p.badge_text))
                                .text_xs()
                                .child(self.catalog.tr("Encrypted").to_string())
                        }));

                    card = card.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .child(title_row)
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(p.muted))
                                            .child(format!("{} • {}", printer.model, printer.target.ip)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id(("btn-test", idx))
                                            .px(px(12.0))
                                            .py(px(5.0))
                                            .rounded(px(5.0))
                                            .border_1()
                                            .border_color(rgb(p.border))
                                            .bg(rgb(p.control))
                                            .hover(|s| s.bg(rgb(p.control_hover)))
                                            .text_color(rgb(p.text))
                                            .text_xs()
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.print_test_page(p_test.clone(), cx);
                                                }),
                                            )
                                            .child(self.catalog.tr("Test Page").to_string()),
                                    )
                                    .child(
                                        div()
                                            .id(("btn-remove", idx))
                                            .px(px(12.0))
                                            .py(px(5.0))
                                            .rounded(px(5.0))
                                            .border_1()
                                            .border_color(rgb(p.border))
                                            .bg(rgb(p.control))
                                            .hover(|s| s.bg(rgb(p.control_hover)))
                                            .text_color(rgb(p.text))
                                            .text_xs()
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.remove_saved(p_rem.clone(), cx);
                                                }),
                                            )
                                            .child(self.catalog.tr("Remove").to_string()),
                                    ),
                            ),
                    );

                    // Ink / toner supply bars when reported by the printer
                    if let Some(caps) = &printer.capabilities
                        && !caps.markers.is_empty()
                    {
                        let mut bar_row = div().flex().flex_wrap().gap(px(10.0));
                        for m in caps.markers.iter().take(4) {
                            let pct = m.level.clamp(0, 100);
                            let fill_color = match m.name.to_ascii_lowercase().as_str() {
                                s if s.contains("cyan") => 0x00A4E4,
                                s if s.contains("magenta") => 0xD81B60,
                                s if s.contains("yellow") => 0xE6B800,
                                s if s.contains("tri-color")
                                    || s.contains("tricolor")
                                    || s.contains("color") =>
                                {
                                    0x0EA5E9
                                }
                                _ => {
                                    if self.theme.is_dark() {
                                        0x9AA3B2
                                    } else {
                                        0x333A45
                                    }
                                }
                            };
                            let label = self.localized_marker_name(&m.name);
                            bar_row = bar_row.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .w(px(34.0))
                                            .h(px(6.0))
                                            .rounded(px(3.0))
                                            .bg(rgb(p.track_bg))
                                            .child(
                                                div()
                                                    .w(px(34.0 * (pct as f32) / 100.0))
                                                    .h(px(6.0))
                                                    .rounded(px(3.0))
                                                    .bg(rgb(fill_color)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(p.muted))
                                            .child(format!("{label} {pct}%")),
                                    ),
                            );
                        }
                        card = card.child(bar_row);
                    }

                    content = content.child(card);
                }
            }

            // Section 2: Nearby Discovered Printers
            content = content.child(
                div()
                    .pt(px(4.0))
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(self.catalog.tr("NEARBY AIRPRINT PRINTERS").to_string()),
            );

            if self.discovered.is_empty() {
                let scanning = self.scanning;
                content = content.child(
                    div()
                        .p(px(14.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.card))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(p.text))
                                        .child(if scanning {
                                            self.catalog
                                                .tr("Looking for AirPrint printers on your network...")
                                                .to_string()
                                        } else {
                                            self.catalog
                                                .tr("No new printers found on the local network.")
                                                .to_string()
                                        }),
                                )
                                .children((!scanning).then(|| {
                                    div()
                                        .text_xs()
                                        .text_color(rgb(p.muted))
                                        .child(
                                            self.catalog
                                                .tr("Make sure your printer is powered on and on the same Wi-Fi network.")
                                                .to_string(),
                                        )
                                })),
                        )
                        .children((!scanning).then(|| {
                            div()
                                .id("btn-scan-again")
                                .px(px(12.0))
                                .py(px(5.0))
                                .rounded(px(5.0))
                                .bg(rgb(p.accent))
                                .hover(|s| s.bg(rgb(p.accent_hover)))
                                .text_color(rgb(0xFFFFFF))
                                .text_xs()
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.trigger_refresh(cx);
                                    }),
                                )
                                .child(self.catalog.tr("Scan Again").to_string())
                        })),
                );
            } else {
                for (idx, d) in self.discovered.iter().cloned().enumerate() {
                    let already_added = self.saved.iter().any(|s| {
                        s.target.ip == d.ip && s.target.resource_path == d.resource_path
                    });
                    let d_add = d.clone();
                    let color_label = if d.color {
                        self.catalog.tr("Color")
                    } else {
                        self.catalog.tr("Black & White")
                    };
                    let caps_summary = if d.duplex {
                        format!(
                            "{} • {} • {}",
                            d.model,
                            color_label,
                            self.catalog.tr("Two-sided")
                        )
                    } else {
                        format!("{} • {}", d.model, color_label)
                    };
                    content = content.child(
                        div()
                            .p(px(12.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(rgb(p.border))
                            .bg(rgb(p.card))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .child(div().text_sm().child(d.name.clone()))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(p.muted))
                                            .child(caps_summary),
                                    ),
                            )
                            .child(if already_added {
                                div()
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child(self.catalog.tr("Added").to_string())
                                    .into_any_element()
                            } else {
                                div()
                                    .id(("btn-add", idx))
                                    .px(px(14.0))
                                    .py(px(5.0))
                                    .rounded(px(5.0))
                                    .bg(rgb(p.accent))
                                    .hover(|s| s.bg(rgb(p.accent_hover)))
                                    .text_color(rgb(0xFFFFFF))
                                    .text_xs()
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.start_add_discovered(d_add.clone(), cx);
                                        }),
                                    )
                                    .child(self.catalog.tr("Add").to_string())
                                    .into_any_element()
                            }),
                    );
                }
            }
        } else {
            // Queue Tab
            let has_finished = self.jobs.iter().any(|j| !j.is_active());
            content = content.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child(self.catalog.tr("PRINT QUEUE").to_string()),
                    )
                    .children(has_finished.then(|| {
                        div()
                            .id("btn-clear-completed")
                            .px(px(10.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(rgb(p.border))
                            .bg(rgb(p.control))
                            .hover(|s| s.bg(rgb(p.control_hover)))
                            .text_color(rgb(p.text))
                            .text_xs()
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.clear_completed_jobs(cx);
                                }),
                            )
                            .child(self.catalog.tr("Clear Completed").to_string())
                    })),
            );

            if self.jobs.is_empty() {
                content = content.child(
                    div()
                        .p(px(14.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.card))
                        .text_sm()
                        .text_color(rgb(p.muted))
                        .child(self.catalog.tr("No active or recent print jobs.").to_string()),
                );
            } else {
                for (idx, j) in self.jobs.iter().cloned().enumerate() {
                    let (state_label, is_done) = self.localized_job_state(&j.state);
                    let can_cancel = j.is_active() && j.remote_job_id.is_some();
                    let pages_text = if j.pages == 1 {
                        self.catalog.tr("1 page").to_string()
                    } else {
                        format!("{} {}", j.pages, self.catalog.tr("pages"))
                    };
                    let job_id = j.local_id;
                    content = content.child(
                        div()
                            .p(px(12.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(rgb(p.border))
                            .bg(rgb(p.card))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .child(div().text_sm().child(j.job_name.clone()))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(p.muted))
                                            .child(format!("{} • {}", j.printer_name, pages_text)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(4.0))
                                            .bg(rgb(if is_done {
                                                p.success_bg
                                            } else {
                                                p.badge_bg
                                            }))
                                            .text_color(rgb(if is_done {
                                                p.success_text
                                            } else {
                                                p.badge_text
                                            }))
                                            .text_xs()
                                            .child(state_label.to_string()),
                                    )
                                    .children(can_cancel.then(|| {
                                        div()
                                            .id(("btn-cancel-job", idx))
                                            .px(px(10.0))
                                            .py(px(4.0))
                                            .rounded(px(5.0))
                                            .border_1()
                                            .border_color(rgb(p.border))
                                            .bg(rgb(p.control))
                                            .hover(|s| s.bg(rgb(p.control_hover)))
                                            .text_color(rgb(p.text))
                                            .text_xs()
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.cancel_print_job(job_id, cx);
                                                }),
                                            )
                                            .child(self.catalog.tr("Cancel").to_string())
                                    })),
                            ),
                    );
                }
            }
        }

        root = root.child(content);

        // Status footer
        root = root
            .child(div().w_full().h(px(1.0)).bg(rgb(p.border)))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(if self.status_is_error {
                        p.warn_border
                    } else {
                        p.muted
                    }))
                    .child(self.status_message.clone()),
            );

        root
    }
}
