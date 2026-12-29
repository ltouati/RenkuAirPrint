// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use gpui::{
    AnyElement, Context, FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent,
    Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Render,
    ScrollDelta, ScrollEvent, StatefulInteractiveElement, Styled, Window, div, px, rgb,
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
use renku_kit::{HaikuTheme, ScrollBarState, renku_vertical_scrollbar};
use std::net::Ipv4Addr;
use std::path::PathBuf;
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProbeKey {
    ip: Ipv4Addr,
    port: u16,
    use_tls: bool,
    resource_path: String,
}

impl ProbeKey {
    fn from_discovered(d: &DiscoveredPrinter) -> Self {
        Self {
            ip: d.ip,
            port: d.port,
            use_tls: d.use_tls,
            resource_path: d.resource_path.trim_start_matches('/').to_string(),
        }
    }
}

fn normalize_resource_path(path: &str) -> &str {
    path.trim_start_matches('/')
}

fn is_discovered_already_added(saved: &[SavedPrinter], d: &DiscoveredPrinter) -> bool {
    saved.iter().any(|s| {
        s.target.ip == d.ip
            && s.target.port == d.port
            && s.target.use_tls == d.use_tls
            && normalize_resource_path(&s.target.resource_path)
                == normalize_resource_path(&d.resource_path)
    })
}

fn make_unique_printer_id(saved: &[SavedPrinter], d: &DiscoveredPrinter) -> String {
    let base = slugify_printer_id(&d.name);
    let collides_with_other_endpoint = saved.iter().any(|s| {
        s.id == base
            && (s.target.ip != d.ip
                || s.target.port != d.port
                || s.target.use_tls != d.use_tls
                || normalize_resource_path(&s.target.resource_path)
                    != normalize_resource_path(&d.resource_path))
    });
    if !collides_with_other_endpoint {
        return base;
    }
    let scheme = if d.use_tls { "ipps" } else { "ipp" };
    slugify_printer_id(&format!("{base}-{scheme}-{}", d.port))
}

fn is_shortcut_modifier(mods: Modifiers) -> bool {
    #[cfg(target_os = "haiku")]
    {
        mods.platform || mods.control
    }
    #[cfg(not(target_os = "haiku"))]
    {
        mods.alt || mods.control || mods.platform
    }
}

/// Computes how many trailing items fit inside `viewport_h` given each item's
/// estimated height and the inter-item gap. When all items fit, returns `heights.len()`.
fn compute_visible_items(heights: &[f32], gap: f32, viewport_h: f32) -> usize {
    if heights.is_empty() {
        return 1;
    }
    let total_h: f32 =
        heights.iter().sum::<f32>() + gap * (heights.len().saturating_sub(1) as f32);
    if total_h <= viewport_h {
        return heights.len();
    }
    let mut used = 0.0f32;
    let mut fit = 0usize;
    for &h in heights.iter().rev() {
        let next = if fit == 0 { h } else { used + gap + h };
        if next <= viewport_h || fit == 0 {
            used = next;
            fit += 1;
        } else {
            break;
        }
    }
    fit.max(1)
}

fn demo_capabilities_for(printer: &DiscoveredPrinter) -> PrinterCapabilities {
    let color_modes = if printer.color {
        vec![ColorMode::Color, ColorMode::Monochrome]
    } else {
        vec![ColorMode::Monochrome]
    };
    let duplex_modes = if printer.duplex {
        vec![DuplexMode::OneSided, DuplexMode::TwoSidedLongEdge]
    } else {
        vec![DuplexMode::OneSided]
    };
    PrinterCapabilities {
        name: printer.name.clone(),
        make_and_model: printer.model.clone(),
        uuid: printer.uuid.clone(),
        state: 3,
        state_reasons: vec!["none".into()],
        document_formats: if printer.pdl.is_empty() {
            vec!["image/urf".into(), "application/pdf".into()]
        } else {
            printer.pdl.clone()
        },
        urf_supported: printer.urf.clone(),
        pwg_resolutions: vec![],
        resolutions: vec![Resolution {
            x_dpi: 300,
            y_dpi: 300,
        }],
        media_sizes: vec![],
        default_media: Some("iso_a4_210x297mm".into()),
        color_modes,
        default_color: if printer.color {
            ColorMode::Color
        } else {
            ColorMode::Monochrome
        },
        duplex_modes,
        default_duplex: if printer.duplex {
            DuplexMode::TwoSidedLongEdge
        } else {
            DuplexMode::OneSided
        },
        max_copies: 99,
        supports_create_job: true,
        markers: vec![MarkerInfo {
            name: "Black".into(),
            level: 92,
        }],
    }
}

fn demo_fingerprint_for(printer: &DiscoveredPrinter) -> String {
    if printer.ip == Ipv4Addr::new(192, 168, 86, 77) && printer.port == 631 {
        "9b74c9897bac770ffc029102a200c5de3f1a4e8c92b014d56a7c33881122aabb".into()
    } else {
        let [a, b, c, d] = printer.ip.octets();
        let hi = (printer.port >> 8) as u8;
        let lo = (printer.port & 0xff) as u8;
        format!(
            "{a:02x}{b:02x}{c:02x}{d:02x}{hi:02x}{lo:02x}9b74c9897bac770ffc029102a200c5de3f1a4e8c92b014d56a7c"
        )
    }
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
    spool_dir: PathBuf,
    discovered: Vec<DiscoveredPrinter>,
    saved: Vec<SavedPrinter>,
    jobs: Vec<JobRecord>,
    scanning: bool,
    polling_jobs: bool,
    demo_mode: bool,
    probing_target: Option<ProbeKey>,
    printers_scroll: ScrollBarState,
    queue_scroll: ScrollBarState,
    last_viewport_h: f32,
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
        Self::new_with_client_and_spool(
            theme,
            catalog,
            launch,
            AirPrintClient::default(),
            haiku_printers_dir(),
            window,
            cx,
        )
    }

    fn new_with_client_and_spool(
        theme: HaikuTheme,
        catalog: Catalog,
        launch: AirPrintLaunchOpts,
        client: AirPrintClient,
        spool_dir: PathBuf,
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
            client,
            spool_dir,
            discovered: Vec::new(),
            saved: Vec::new(),
            jobs: Vec::new(),
            scanning: false,
            polling_jobs: false,
            demo_mode: launch.demo_mode,
            probing_target: None,
            printers_scroll: ScrollBarState::new(),
            queue_scroll: ScrollBarState::new(),
            last_viewport_h: 320.0,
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
                BgEvent::ProbeFinished { printer, result } => {
                    self.probing_target = None;
                    match *result {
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
                            self.status_message = format!(
                                "{}: {e}",
                                self.catalog.tr("Could not connect to printer")
                            );
                        }
                    }
                }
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

    fn active_scroll(&self) -> &ScrollBarState {
        match self.active_tab {
            AirPrintTab::Printers => &self.printers_scroll,
            AirPrintTab::Queue => &self.queue_scroll,
        }
    }

    fn active_scroll_mut(&mut self) -> &mut ScrollBarState {
        match self.active_tab {
            AirPrintTab::Printers => &mut self.printers_scroll,
            AirPrintTab::Queue => &mut self.queue_scroll,
        }
    }

    fn switch_tab(&mut self, tab: AirPrintTab, cx: &mut Context<Self>) {
        self.active_tab = tab;
        if tab == AirPrintTab::Queue && !self.demo_mode {
            self.refresh_jobs();
        }
        cx.notify();
    }

    fn finish_demo_add_printer(&mut self, printer: DiscoveredPrinter, caps: PrinterCapabilities) {
        let id = make_unique_printer_id(&self.saved, &printer);
        let name = printer.name.clone();
        let saved = SavedPrinter {
            id: id.clone(),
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
        self.saved.retain(|p| p.id != id);
        self.saved.push(saved);
        self.status_is_error = false;
        self.status_message = format!("{} {}", self.catalog.tr("Added"), name);
    }

    fn trigger_refresh(&mut self, cx: &mut Context<Self>) {
        if self.pending_tls.is_some() {
            return;
        }
        if self.demo_mode {
            self.scanning = false;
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
            cx.notify();
            return;
        }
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
        if self.probing_target.is_some()
            || self.pending_tls.is_some()
            || is_discovered_already_added(&self.saved, &printer)
        {
            return;
        }
        if self.demo_mode {
            let caps = demo_capabilities_for(&printer);
            if printer.use_tls {
                let fingerprint = demo_fingerprint_for(&printer);
                self.pending_tls = Some(PendingTlsApproval {
                    printer,
                    capabilities: caps,
                    fingerprint,
                });
                self.status_is_error = false;
                self.status_message = self
                    .catalog
                    .tr("Verify the printer certificate to finish setup")
                    .to_string();
            } else {
                self.finish_demo_add_printer(printer, caps);
            }
            cx.notify();
            return;
        }
        log_info(
            "ui",
            &format!(
                "user clicked Add for '{}' ({}:{}, tls={})",
                printer.name, printer.ip, printer.port, printer.use_tls
            ),
        );
        self.probing_target = Some(ProbeKey::from_discovered(&printer));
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
        let id = make_unique_printer_id(&self.saved, &printer);
        let saved = SavedPrinter {
            id,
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
        let spool_dir = self.spool_dir.clone();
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
            let warning = register_haiku_printer_folder(&spool_dir, &saved)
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
            if self.demo_mode {
                self.finish_demo_add_printer(pending.printer, pending.capabilities);
                cx.notify();
                return;
            }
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
        if self.demo_mode {
            let next_id = self.jobs.iter().map(|j| j.local_id).max().unwrap_or(0) + 1;
            let remote_id = 100 + (next_id as i32);
            self.jobs.push(JobRecord {
                local_id: next_id,
                remote_job_id: Some(remote_id),
                printer_name: printer.name,
                job_name: "RenkuOS AirPrint Test Page".into(),
                pages: 1,
                document_format: "image/urf".into(),
                state: "processing".into(),
                detail: String::new(),
            });
            self.status_is_error = false;
            self.status_message = format!("{} (#{remote_id})", self.catalog.tr("Test page sent"));
            cx.notify();
            return;
        }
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
        if self.demo_mode {
            self.saved.retain(|p| p.id != printer.id);
            self.printers_scroll.clamp();
            self.status_is_error = false;
            self.status_message = self.catalog.tr("Printer removed").to_string();
            cx.notify();
            return;
        }
        let tx = self.tx.clone();
        let client = self.client.clone();
        let spool_dir = self.spool_dir.clone();
        let err_prefix = self.catalog.tr("Could not remove printer").to_string();
        std::thread::spawn(move || {
            if let Err(e) = client.remove_printer(&printer.id) {
                let _ = tx.send(BgEvent::StatusError(format!("{err_prefix}: {e}")));
                return;
            }
            let warning = unregister_haiku_printer_folder(&spool_dir, &printer.name)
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
        if self.demo_mode || self.polling_jobs {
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
        self.jobs.retain(JobRecord::is_active);
        self.queue_scroll.clamp();
        if self.demo_mode {
            cx.notify();
            return;
        }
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
        cx.notify();
    }

    fn cancel_print_job(&mut self, local_id: u64, cx: &mut Context<Self>) {
        if self.demo_mode {
            if let Some(job) = self.jobs.iter_mut().find(|j| j.local_id == local_id) {
                job.state = "canceled".into();
            }
            self.status_is_error = false;
            self.status_message = self.catalog.tr("Print job canceled").to_string();
            cx.notify();
            return;
        }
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
        let key = ev.keystroke.key.to_ascii_lowercase();
        let has_mod = is_shortcut_modifier(ev.keystroke.modifiers);
        match key.as_str() {
            "escape" if self.pending_tls.is_some() => {
                self.pending_tls = None;
                self.status_is_error = false;
                self.status_message = self.catalog.tr("Ready").to_string();
                cx.notify();
            }
            "f5" if self.pending_tls.is_none() => {
                self.trigger_refresh(cx);
            }
            "r" if has_mod && self.pending_tls.is_none() => {
                self.trigger_refresh(cx);
            }
            "q" if has_mod => {
                cx.quit();
            }
            "1" if has_mod => {
                self.switch_tab(AirPrintTab::Printers, cx);
            }
            "2" if has_mod => {
                self.switch_tab(AirPrintTab::Queue, cx);
            }
            "pageup" => {
                let page = self.active_scroll().visible_items.max(1) as isize;
                self.active_scroll_mut().scroll_by(-page);
                cx.notify();
            }
            "pagedown" => {
                let page = self.active_scroll().visible_items.max(1) as isize;
                self.active_scroll_mut().scroll_by(page);
                cx.notify();
            }
            _ => {}
        }
    }

    fn on_scroll(&mut self, ev: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let dy = match ev.delta {
            ScrollDelta::Lines(p) => p.y,
            ScrollDelta::Pixels(p) => f32::from(p.y) / 24.0,
        };
        let scroll = self.active_scroll_mut();
        let before = scroll.offset;
        if dy > 0.05 {
            scroll.scroll_by(-1);
        } else if dy < -0.05 {
            scroll.scroll_by(1);
        }
        if scroll.offset != before {
            cx.notify();
        }
    }

    fn on_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.active_scroll().is_dragging() {
            return;
        }
        let m = self.theme.metrics();
        let arrow_count = if self.theme.double_arrows { 4.0 } else { 2.0 };
        let total_h = if self.active_tab == AirPrintTab::Printers {
            self.last_viewport_h
        } else {
            (self.last_viewport_h - 28.0).max(96.0)
        };
        let track_h = (total_h - arrow_count * m.scrollbar_breadth).max(m.min_knob_size);
        let proportional = self.theme.proportional_scrollbar;
        let min_knob = m.min_knob_size;
        let (_, _, travel) = self
            .active_scroll()
            .thumb_geometry(track_h, proportional, min_knob);
        if self
            .active_scroll_mut()
            .drag_to(f32::from(ev.position.y), travel)
        {
            cx.notify();
        }
    }

    fn on_mouse_up(
        &mut self,
        _ev: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut ended = false;
        if self.printers_scroll.is_dragging() {
            self.printers_scroll.end_drag();
            ended = true;
        }
        if self.queue_scroll.is_dragging() {
            self.queue_scroll.end_drag();
            ended = true;
        }
        if ended {
            cx.notify();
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
        let win_h = f32::from(window.viewport_size().height);
        let chrome_h = if self.pending_tls.is_some() {
            285.0
        } else {
            135.0
        };
        let viewport_h = (win_h - chrome_h).max(120.0);
        self.last_viewport_h = viewport_h;

        let mut root = div()
            .id("airprint-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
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
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.switch_tab(AirPrintTab::Printers, cx);
                                }))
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
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.switch_tab(AirPrintTab::Queue, cx);
                                }))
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
                        .text_color(rgb(if self.pending_tls.is_some() {
                            p.muted
                        } else {
                            p.text
                        }))
                        .text_sm()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.trigger_refresh(cx);
                        }))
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
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.approve_pending_tls(cx);
                                    }))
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
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pending_tls = None;
                                        this.status_is_error = false;
                                        this.status_message =
                                            this.catalog.tr("Ready").to_string();
                                        cx.notify();
                                    }))
                                    .child(self.catalog.tr("Cancel").to_string()),
                            ),
                    ),
            );
        }

        // Main scrollable content area
        let probe_busy = self.probing_target.is_some() || self.pending_tls.is_some();
        let mut content_wrapper = div()
            .flex_1()
            .min_h(px(0.0))
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(px(10.0));

        let (visible_elements, scroll_track_h): (Vec<AnyElement>, f32) = if tab_printers_active {
            let mut items: Vec<(f32, AnyElement)> = Vec::new();
            items.push((
                22.0,
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(self.catalog.tr("MY PRINTERS").to_string())
                    .into_any_element(),
            ));

            if self.saved.is_empty() {
                let empty_saved_msg = if self.discovered.is_empty() {
                    self.catalog.tr("No AirPrint printers added yet.")
                } else {
                    self.catalog
                        .tr("No AirPrint printers added yet. Pick one below.")
                };
                items.push((
                    52.0,
                    div()
                        .p(px(14.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.card))
                        .text_sm()
                        .text_color(rgb(p.muted))
                        .child(empty_saved_msg.to_string())
                        .into_any_element(),
                ));
            } else {
                for (idx, printer) in self.saved.iter().cloned().enumerate() {
                    let p_test = printer.clone();
                    let p_rem = printer.clone();
                    let has_markers = printer
                        .capabilities
                        .as_ref()
                        .is_some_and(|c| !c.markers.is_empty());
                    let mut card = div()
                        .flex_shrink_0()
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
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.print_test_page(p_test.clone(), cx);
                                            }))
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
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.remove_saved(p_rem.clone(), cx);
                                            }))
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

                    items.push((if has_markers { 98.0 } else { 68.0 }, card.into_any_element()));
                }
            }

            // Section 2: Nearby Discovered Printers
            items.push((
                26.0,
                div()
                    .flex_shrink_0()
                    .pt(px(4.0))
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(self.catalog.tr("NEARBY AIRPRINT PRINTERS").to_string())
                    .into_any_element(),
            ));

            if self.discovered.is_empty() {
                let scanning = self.scanning;
                items.push((
                    66.0,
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
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.trigger_refresh(cx);
                                }))
                                .child(self.catalog.tr("Scan Again").to_string())
                        }))
                        .into_any_element(),
                ));
            } else {
                for (idx, d) in self.discovered.iter().cloned().enumerate() {
                    let already_added = is_discovered_already_added(&self.saved, &d);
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
                    let action_el = if already_added {
                        div()
                            .px(px(10.0))
                            .py(px(4.0))
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child(self.catalog.tr("Added").to_string())
                            .into_any_element()
                    } else if probe_busy {
                        div()
                            .id(("btn-add", idx))
                            .px(px(14.0))
                            .py(px(5.0))
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(rgb(p.border))
                            .bg(rgb(p.control))
                            .text_color(rgb(p.muted))
                            .text_xs()
                            .child(self.catalog.tr("Add").to_string())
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
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.start_add_discovered(d_add.clone(), cx);
                            }))
                            .child(self.catalog.tr("Add").to_string())
                            .into_any_element()
                    };
                    items.push((
                        66.0,
                        div()
                            .flex_shrink_0()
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
                            .child(action_el)
                            .into_any_element(),
                    ));
                }
            }

            let heights: Vec<f32> = items.iter().map(|(h, _)| *h).collect();
            let visible = compute_visible_items(&heights, 10.0, viewport_h);
            self.printers_scroll.update_bounds(items.len(), visible);
            let offset = self.printers_scroll.offset;
            let els = items.into_iter().skip(offset).map(|(_, el)| el).collect();
            (els, viewport_h)
        } else {
            // Queue Tab: keep section header + Clear Completed sticky above scrollable job list
            let has_finished = self.jobs.iter().any(|j| !j.is_active());
            content_wrapper = content_wrapper.child(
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
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.clear_completed_jobs(cx);
                            }))
                            .child(self.catalog.tr("Clear Completed").to_string())
                    })),
            );

            let mut items: Vec<(f32, AnyElement)> = Vec::new();
            if self.jobs.is_empty() {
                items.push((
                    52.0,
                    div()
                        .p(px(14.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.card))
                        .text_sm()
                        .text_color(rgb(p.muted))
                        .child(self.catalog.tr("No active or recent print jobs.").to_string())
                        .into_any_element(),
                ));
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
                    items.push((
                        64.0,
                        div()
                            .flex_shrink_0()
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
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.cancel_print_job(job_id, cx);
                                            }))
                                            .child(self.catalog.tr("Cancel").to_string())
                                    })),
                            )
                            .into_any_element(),
                    ));
                }
            }

            let queue_h = (viewport_h - 28.0).max(96.0);
            let heights: Vec<f32> = items.iter().map(|(h, _)| *h).collect();
            let visible = compute_visible_items(&heights, 10.0, queue_h);
            self.queue_scroll.update_bounds(items.len(), visible);
            let offset = self.queue_scroll.offset;
            let els = items.into_iter().skip(offset).map(|(_, el)| el).collect();
            (els, queue_h)
        };

        let scroll_snapshot = self.active_scroll().clone();
        let entity = cx.entity().clone();
        let e_step = entity.clone();
        let e_page = entity;

        let mut scroll_row = div()
            .id("airprint-scroll-content")
            .flex_1()
            .min_h(px(0.0))
            .overflow_hidden()
            .flex()
            .flex_row()
            .gap(px(6.0))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .children(visible_elements),
            );

        if scroll_snapshot.is_scrollable() {
            scroll_row = scroll_row.child(renku_vertical_scrollbar(
                &self.theme,
                &scroll_snapshot,
                scroll_track_h,
                move |delta, _, cx| {
                    e_step.update(cx, |this, cx| {
                        this.active_scroll_mut().scroll_by(delta);
                        cx.notify();
                    });
                },
                move |page_delta, _, cx| {
                    e_page.update(cx, |this, cx| {
                        this.active_scroll_mut().scroll_by(page_delta);
                        cx.notify();
                    });
                },
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    this.active_scroll_mut()
                        .begin_drag(f32::from(ev.position.y));
                    cx.notify();
                }),
            ));
        }

        content_wrapper = content_wrapper.child(scroll_row);
        root = root.child(content_wrapper);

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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        AppContext, Application, Bounds, Keystroke, Modifiers, MouseDownEvent, MouseMoveEvent,
        MouseUpEvent, PlatformInput, Point, ScrollDelta, ScrollEvent, WindowBounds, WindowOptions,
        size,
    };
    use gpui_renku::RenkuPlatform;
    use renku_airprintd::daemon::spawn_airprintd_with_options;

    fn mouse_move(x: f32, y: f32) -> PlatformInput {
        PlatformInput::MouseMove(MouseMoveEvent {
            position: Point::new(px(x), px(y)),
            pressed_button: None,
            modifiers: Modifiers::default(),
        })
    }

    fn mouse_down(button: MouseButton, x: f32, y: f32) -> PlatformInput {
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position: Point::new(px(x), px(y)),
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        })
    }

    fn mouse_up(button: MouseButton, x: f32, y: f32) -> PlatformInput {
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position: Point::new(px(x), px(y)),
            modifiers: Modifiers::default(),
            click_count: 1,
        })
    }

    fn scroll_wheel(x: f32, y: f32, lines_y: f32) -> PlatformInput {
        PlatformInput::Scroll(ScrollEvent {
            position: Point::new(px(x), px(y)),
            delta: ScrollDelta::Lines(Point::new(0.0, lines_y)),
            modifiers: Modifiers::default(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::default(),
        })
    }

    fn key_down_with_mods(key: &str, modifiers: Modifiers) -> PlatformInput {
        PlatformInput::KeyDown(KeyDownEvent {
            keystroke: Keystroke {
                modifiers,
                key: key.to_string(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        })
    }

    fn sample_discovered(
        name: &str,
        ip: Ipv4Addr,
        port: u16,
        use_tls: bool,
        resource_path: &str,
    ) -> DiscoveredPrinter {
        DiscoveredPrinter {
            name: name.into(),
            model: format!("{name} Model"),
            instance_name: format!("{name}._ipp._tcp.local"),
            hostname: "printer.local".into(),
            ip,
            port,
            resource_path: resource_path.into(),
            use_tls,
            uuid: Some(format!("urn:uuid:{name}-{port}")),
            pdl: vec!["image/urf".into(), "application/pdf".into()],
            urf: vec!["W8".into(), "RS300".into()],
            color: true,
            duplex: true,
            note: None,
        }
    }

    fn sample_saved(
        id: &str,
        name: &str,
        ip: Ipv4Addr,
        port: u16,
        use_tls: bool,
        resource_path: &str,
    ) -> SavedPrinter {
        SavedPrinter {
            id: id.into(),
            name: name.into(),
            model: format!("{name} Model"),
            target: PrinterTarget {
                ip,
                port,
                host_header: "printer.local".into(),
                resource_path: resource_path.into(),
                use_tls,
                instance_name: None,
                uuid: None,
            },
            capabilities: None,
        }
    }

    #[test]
    fn already_added_distinguishes_port_tls_and_resource_path() {
        let ip = Ipv4Addr::new(10, 0, 2, 2);
        let saved = vec![sample_saved(
            "mock-ipp",
            "Mock IPP",
            ip,
            631,
            false,
            "/ipp/print",
        )];

        // Different port + TLS on same host must NOT be treated as already added
        let ipps_diff_port = sample_discovered("Mock IPPS", ip, 8632, true, "/ipp/print");
        assert!(!is_discovered_already_added(&saved, &ipps_diff_port));

        // Same port + IP but TLS differs must NOT collide
        let ipps_same_port = sample_discovered("Mock IPPS", ip, 631, true, "/ipp/print");
        assert!(!is_discovered_already_added(&saved, &ipps_same_port));

        // Different resource path on same host/port must NOT collide
        let diff_rp = sample_discovered("Mock Tray 2", ip, 631, false, "/ipp/print2");
        assert!(!is_discovered_already_added(&saved, &diff_rp));

        // Same (ip, port, use_tls, normalized resource_path) MUST match
        let exact = sample_discovered("Mock IPP", ip, 631, false, "ipp/print");
        assert!(is_discovered_already_added(&saved, &exact));
    }

    #[test]
    fn demo_mode_full_interactive_flows_tofu_test_page_cancel_clear_remove_and_drag_off() {
        let platform = RenkuPlatform::new_headless_software(2);
        let passed = std::rc::Rc::new(std::cell::Cell::new(false));
        let passed_app = passed.clone();

        Application::with_platform(platform).run(move |cx| {
            let bounds = Bounds::centered(None, size(px(560.0), px(475.0)), cx);
            let launch = AirPrintLaunchOpts {
                demo_mode: true,
                demo_tofu: false,
                empty_mode: false,
                initial_tab: AirPrintTab::Printers,
            };
            let passed_win = passed_app.clone();
            let open_task = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: None,
                    ..Default::default()
                },
                move |window, cx| {
                    window.set_rem_size(px(16.0));
                    let theme = HaikuTheme::light();
                    let catalog = Catalog::load_for_locale(Some("en"));
                    cx.new(|cx| AirPrintView::new(theme, catalog, launch, window, cx))
                },
            );

            cx.spawn(async move |cx| {
                let handle = open_task.await.unwrap();
                let any_win: gpui::AnyWindowHandle = handle.into();
                let draw = |cx: &mut gpui::AsyncApp| {
                    let _ = cx.update_window(any_win, |_, window, cx| {
                        let _ = window.draw(cx);
                    });
                };
                let dispatch = |cx: &mut gpui::AsyncApp, ev: PlatformInput| {
                    let _ = cx.update_window(any_win, |_, window, cx| {
                        window.dispatch_event(ev, cx);
                    });
                };
                let click = |cx: &mut gpui::AsyncApp, x: f32, y: f32| {
                    dispatch(cx, mouse_move(x, y));
                    dispatch(cx, mouse_down(MouseButton::Left, x, y));
                    dispatch(cx, mouse_up(MouseButton::Left, x, y));
                };

                draw(cx);

                // 1. Refresh in demo mode stays strictly in-memory (scanning stays false)
                click(cx, 512.0, 30.0);
                let _ = handle.update(cx, |view, _, _| {
                    assert!(!view.scanning, "demo Refresh must not spawn daemon scan");
                    assert!(view.status_message.contains("1 "));
                });
                draw(cx);

                // 2. Click btn-add on discovered Studio Brother Laser -> opens TOFU banner
                click(cx, 506.0, 276.0);
                let _ = handle.update(cx, |view, _, _| {
                    assert!(
                        view.pending_tls.is_some(),
                        "clicking btn-add on TLS discovered printer must open TOFU banner"
                    );
                    assert_eq!(view.saved.len(), 1);
                });
                draw(cx);

                // 3. F5 and Cmd/Alt+R are guarded while pending_tls is active
                let alt = Modifiers {
                    alt: true,
                    ..Modifiers::default()
                };
                dispatch(cx, key_down_with_mods("F5", Modifiers::default()));
                dispatch(cx, key_down_with_mods("R", alt));
                let _ = handle.update(cx, |view, _, _| {
                    assert!(view.pending_tls.is_some());
                    assert!(
                        view.status_message.contains("certificate"),
                        "F5/Alt+R must be ignored while TOFU banner is active"
                    );
                });

                // 4. Dismiss TOFU banner via btn-cancel-tls click
                click(cx, 160.0, 206.0);
                let _ = handle.update(cx, |view, _, _| {
                    assert!(
                        view.pending_tls.is_none(),
                        "btn-cancel-tls must dismiss TOFU banner"
                    );
                    assert_eq!(view.saved.len(), 1);
                });
                draw(cx);

                // 5. Re-open TOFU banner via btn-add, then dismiss with uppercase Escape
                click(cx, 506.0, 276.0);
                let _ = handle.update(cx, |view, _, _| {
                    assert!(view.pending_tls.is_some());
                });
                draw(cx);
                dispatch(cx, key_down_with_mods("Escape", Modifiers::default()));
                let _ = handle.update(cx, |view, _, _| {
                    assert!(view.pending_tls.is_none(), "Escape must dismiss TOFU banner");
                });
                draw(cx);

                // 6. Retry btn-add -> click btn-trust-tls -> saves Brother printer in-memory
                click(cx, 506.0, 276.0);
                draw(cx);
                click(cx, 72.0, 206.0);
                let _ = handle.update(cx, |view, _, _| {
                    assert!(view.pending_tls.is_none());
                    assert_eq!(
                        view.saved.len(),
                        2,
                        "btn-trust-tls must add printer to saved list"
                    );
                    assert!(view.saved.iter().any(|p| p.name == "Studio Brother Laser"));
                });
                draw(cx);

                // 7. Click btn-test on saved Office HP 9010 -> adds job to in-memory Queue
                click(cx, 390.0, 128.0);
                let _ = handle.update(cx, |view, _, _| {
                    assert_eq!(view.jobs.len(), 3, "btn-test must add a demo test page job");
                    assert!(view.status_message.contains("Test page sent"));
                });
                draw(cx);

                // 8. Switch to Queue via tab-queue click -> demo jobs preserved, no daemon poll
                click(cx, 138.0, 30.0);
                let _ = handle.update(cx, |view, _, _| {
                    assert_eq!(view.active_tab, AirPrintTab::Queue);
                    assert!(!view.polling_jobs, "demo tab-queue must not poll real daemon");
                    assert_eq!(view.jobs.len(), 3);
                });
                draw(cx);

                // 9. Drag-off abort on btn-cancel-job must NOT cancel job (proves .on_click)
                dispatch(cx, mouse_move(502.0, 224.0));
                dispatch(cx, mouse_down(MouseButton::Left, 502.0, 224.0));
                dispatch(cx, mouse_move(20.0, 20.0));
                dispatch(cx, mouse_up(MouseButton::Left, 20.0, 20.0));
                let _ = handle.update(cx, |view, _, _| {
                    assert_eq!(
                        view.jobs[1].state, "processing",
                        "dragging off btn-cancel-job must abort without canceling"
                    );
                });
                draw(cx);

                // 10. Proper click on btn-cancel-job cancels job #2
                click(cx, 502.0, 224.0);
                let _ = handle.update(cx, |view, _, _| {
                    assert_eq!(view.jobs[1].state, "canceled");
                });
                draw(cx);

                // 11. Click btn-clear-completed clears completed & canceled jobs, keeps active test page
                click(cx, 492.0, 82.0);
                let _ = handle.update(cx, |view, _, _| {
                    assert_eq!(
                        view.jobs.len(),
                        1,
                        "btn-clear-completed must keep only active jobs"
                    );
                    assert_eq!(view.jobs[0].job_name, "RenkuOS AirPrint Test Page");
                });
                draw(cx);

                // 12. Switch back to Printers via Alt+1, verify drag-off abort on btn-remove, then remove
                dispatch(cx, key_down_with_mods("1", alt));
                let _ = handle.update(cx, |view, _, _| {
                    assert_eq!(view.active_tab, AirPrintTab::Printers);
                });
                draw(cx);

                // Drag-off abort on btn-remove must NOT remove printer
                dispatch(cx, mouse_move(474.0, 128.0));
                dispatch(cx, mouse_down(MouseButton::Left, 474.0, 128.0));
                dispatch(cx, mouse_move(20.0, 20.0));
                dispatch(cx, mouse_up(MouseButton::Left, 20.0, 20.0));
                let _ = handle.update(cx, |view, _, _| {
                    assert_eq!(
                        view.saved.len(),
                        2,
                        "dragging off btn-remove must abort without deleting printer"
                    );
                });
                draw(cx);

                // Proper click on btn-remove removes Office HP 9010
                click(cx, 474.0, 128.0);
                let _ = handle.update(cx, |view, _, _| {
                    assert_eq!(view.saved.len(), 1, "btn-remove click must remove printer");
                    assert_eq!(view.saved[0].name, "Studio Brother Laser");
                });

                passed_win.set(true);
                cx.update(|cx| cx.quit());
            })
            .detach();
        });

        assert!(passed.get(), "demo interactive test must complete");
    }

    #[test]
    fn keyboard_shortcuts_lowercase_alt_tabs_and_scrolling_with_many_items() {
        let platform = RenkuPlatform::new_headless_software(2);
        let passed = std::rc::Rc::new(std::cell::Cell::new(false));
        let passed_app = passed.clone();

        Application::with_platform(platform).run(move |cx| {
            let bounds = Bounds::centered(None, size(px(560.0), px(475.0)), cx);
            let launch = AirPrintLaunchOpts {
                demo_mode: true,
                demo_tofu: false,
                empty_mode: false,
                initial_tab: AirPrintTab::Printers,
            };
            let passed_win = passed_app.clone();
            let open_task = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: None,
                    ..Default::default()
                },
                move |window, cx| {
                    window.set_rem_size(px(16.0));
                    let theme = HaikuTheme::light();
                    let catalog = Catalog::load_for_locale(Some("en"));
                    cx.new(|cx| AirPrintView::new(theme, catalog, launch, window, cx))
                },
            );

            cx.spawn(async move |cx| {
                let handle = open_task.await.unwrap();
                let any_win: gpui::AnyWindowHandle = handle.into();
                let draw = |cx: &mut gpui::AsyncApp| {
                    let _ = cx.update_window(any_win, |_, window, cx| {
                        let _ = window.draw(cx);
                    });
                };
                let dispatch = |cx: &mut gpui::AsyncApp, ev: PlatformInput| {
                    let _ = cx.update_window(any_win, |_, window, cx| {
                        window.dispatch_event(ev, cx);
                    });
                };

                // Populate 10 saved printers, 10 discovered printers, and 12 jobs
                let _ = handle.update(cx, |view, _, cx| {
                    view.saved.clear();
                    view.discovered.clear();
                    view.jobs.clear();
                    for i in 0..10u8 {
                        view.saved.push(sample_saved(
                            &format!("saved-{i}"),
                            &format!("Saved Printer {i}"),
                            Ipv4Addr::new(192, 168, 1, 10 + i),
                            631,
                            i % 2 == 0,
                            "/ipp/print",
                        ));
                        view.discovered.push(sample_discovered(
                            &format!("Nearby Printer {i}"),
                            Ipv4Addr::new(192, 168, 1, 50 + i),
                            631,
                            true,
                            "/ipp/print",
                        ));
                    }
                    for i in 1..=12u64 {
                        view.jobs.push(JobRecord {
                            local_id: i,
                            remote_job_id: Some(i as i32),
                            printer_name: "Saved Printer 0".into(),
                            job_name: format!("Document {i}.pdf"),
                            pages: i as u32,
                            document_format: "image/urf".into(),
                            state: if i % 2 == 0 {
                                "processing".into()
                            } else {
                                "completed".into()
                            },
                            detail: String::new(),
                        });
                    }
                    cx.notify();
                });
                draw(cx);

                // Printers list must be scrollable and respond to scroll wheel + PageDown/PageUp
                let _ = handle.update(cx, |view, _, _| {
                    assert!(
                        view.printers_scroll.is_scrollable(),
                        "10 saved + 10 discovered printers must enable vertical scrolling"
                    );
                    assert_eq!(view.printers_scroll.offset, 0);
                });

                dispatch(cx, scroll_wheel(260.0, 220.0, -1.0));
                dispatch(cx, scroll_wheel(260.0, 220.0, -1.0));
                let _ = handle.update(cx, |view, _, _| {
                    assert_eq!(view.printers_scroll.offset, 2);
                });
                dispatch(cx, scroll_wheel(260.0, 220.0, 1.0));
                let _ = handle.update(cx, |view, _, _| {
                    assert_eq!(view.printers_scroll.offset, 1);
                });
                dispatch(cx, key_down_with_mods("PageDown", Modifiers::default()));
                let _ = handle.update(cx, |view, _, _| {
                    assert!(view.printers_scroll.offset > 1);
                });
                dispatch(cx, key_down_with_mods("PageUp", Modifiers::default()));
                let _ = handle.update(cx, |view, _, _| {
                    assert_eq!(view.printers_scroll.offset, 1);
                });

                // Uppercase Alt+R (CapsLock/Shift) triggers refresh
                let alt_shift = Modifiers {
                    alt: true,
                    shift: true,
                    ..Modifiers::default()
                };
                dispatch(cx, key_down_with_mods("R", alt_shift));
                let _ = handle.update(cx, |view, _, _| {
                    assert!(view.status_message.contains("10 "));
                });

                // Switch to Queue via Alt+2 and verify 12 jobs scroll smoothly
                let alt = Modifiers {
                    alt: true,
                    ..Modifiers::default()
                };
                dispatch(cx, key_down_with_mods("2", alt));
                draw(cx);
                let _ = handle.update(cx, |view, _, _| {
                    assert_eq!(view.active_tab, AirPrintTab::Queue);
                    assert!(
                        view.queue_scroll.is_scrollable(),
                        "12 jobs must enable Queue scrolling"
                    );
                    assert_eq!(view.queue_scroll.offset, 0);
                });

                dispatch(cx, scroll_wheel(260.0, 220.0, -1.0));
                dispatch(cx, scroll_wheel(260.0, 220.0, -1.0));
                dispatch(cx, scroll_wheel(260.0, 220.0, -1.0));
                let _ = handle.update(cx, |view, _, _| {
                    assert_eq!(view.queue_scroll.offset, 3);
                });

                // Scrollbar thumb drag + mouse_up ends drag cleanly
                let _ = handle.update(cx, |view, _, _| {
                    view.queue_scroll.begin_drag(150.0);
                    assert!(view.queue_scroll.is_dragging());
                });
                dispatch(cx, mouse_move(535.0, 260.0));
                dispatch(cx, mouse_up(MouseButton::Left, 10.0, 10.0));
                let _ = handle.update(cx, |view, _, _| {
                    assert!(!view.queue_scroll.is_dragging());
                });

                passed_win.set(true);
                // Verify Alt+Q quits cleanly
                dispatch(cx, key_down_with_mods("Q", alt));
            })
            .detach();
        });

        assert!(passed.get(), "keyboard & scrolling test must complete");
    }

    #[test]
    fn live_daemon_tab_switching_probe_guard_and_remove() {
        let tmp = std::env::temp_dir().join(format!(
            "renku_airprint_ui_live_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let sock = tmp.join("airprintd.sock");
        let state = tmp.join("state");
        let spool = tmp.join("spool");
        std::fs::create_dir_all(&spool).unwrap();

        let daemon = spawn_airprintd_with_options(sock.clone(), state, true)
            .expect("spawn live airprintd");
        let seed_client = AirPrintClient::new(sock.clone());
        let seeded = sample_saved(
            "lab-ipp",
            "Lab IPP Printer",
            Ipv4Addr::new(10, 0, 2, 2),
            631,
            false,
            "/ipp/print",
        );
        seed_client.save_printer(seeded.clone()).unwrap();

        let platform = RenkuPlatform::new_headless_software(2);
        let passed = std::rc::Rc::new(std::cell::Cell::new(false));
        let passed_app = passed.clone();
        let ui_client = AirPrintClient::new(sock.clone());

        Application::with_platform(platform).run(move |cx| {
            let bounds = Bounds::centered(None, size(px(560.0), px(475.0)), cx);
            let launch = AirPrintLaunchOpts {
                demo_mode: false,
                demo_tofu: false,
                empty_mode: true,
                initial_tab: AirPrintTab::Printers,
            };
            let passed_win = passed_app.clone();
            let open_task = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: None,
                    ..Default::default()
                },
                move |window, cx| {
                    window.set_rem_size(px(16.0));
                    let theme = HaikuTheme::light();
                    let catalog = Catalog::load_for_locale(Some("en"));
                    cx.new(|cx| {
                        AirPrintView::new_with_client_and_spool(
                            theme,
                            catalog,
                            launch,
                            ui_client,
                            spool,
                            window,
                            cx,
                        )
                    })
                },
            );

            cx.spawn(async move |cx| {
                let handle = open_task.await.unwrap();
                let any_win: gpui::AnyWindowHandle = handle.into();
                let draw = |cx: &mut gpui::AsyncApp| {
                    let _ = cx.update_window(any_win, |_, window, cx| {
                        let _ = window.draw(cx);
                    });
                };

                draw(cx);

                // Trigger refresh against live daemon and wait for SavedLoaded
                let _ = handle.update(cx, |view, _, cx| {
                    view.trigger_refresh(cx);
                });
                for _ in 0..80 {
                    std::thread::sleep(Duration::from_millis(25));
                    let loaded = handle
                        .update(cx, |view, _, _| {
                            view.drain_bg_events();
                            !view.saved.is_empty()
                        })
                        .unwrap();
                    if loaded {
                        break;
                    }
                }
                let _ = handle.update(cx, |view, _, _| {
                    assert_eq!(view.saved.len(), 1);
                    assert_eq!(view.saved[0].id, "lab-ipp");
                });

                // Probe guard: when a probe is already in flight, a second start_add_discovered is ignored
                let target_a =
                    sample_discovered("Second IPPS", Ipv4Addr::new(10, 0, 2, 2), 8632, true, "/ipp/print");
                let target_b =
                    sample_discovered("Third IPPS", Ipv4Addr::new(10, 0, 2, 3), 8632, true, "/ipp/print");
                let _ = handle.update(cx, |view, _, cx| {
                    view.probing_target = Some(ProbeKey::from_discovered(&target_a));
                    let before_status = view.status_message.clone();
                    view.start_add_discovered(target_b.clone(), cx);
                    assert_eq!(
                        view.probing_target,
                        Some(ProbeKey::from_discovered(&target_a)),
                        "in-flight probe guard must reject concurrent add attempts"
                    );
                    assert_eq!(view.status_message, before_status);

                    // ProbeFinished clears probing_target
                    let _ = view.tx.send(BgEvent::ProbeFinished {
                        printer: Box::new(target_a),
                        result: Box::new(Err("connection refused".into())),
                    });
                    view.drain_bg_events();
                    assert!(
                        view.probing_target.is_none(),
                        "ProbeFinished must clear probing_target"
                    );
                    assert!(view.status_is_error);
                });

                // Switch to Queue tab queries live daemon jobs
                let _ = handle.update(cx, |view, _, cx| {
                    view.switch_tab(AirPrintTab::Queue, cx);
                    assert!(view.polling_jobs);
                });
                for _ in 0..80 {
                    std::thread::sleep(Duration::from_millis(20));
                    let done = handle
                        .update(cx, |view, _, _| {
                            view.drain_bg_events();
                            !view.polling_jobs
                        })
                        .unwrap();
                    if done {
                        break;
                    }
                }
                let _ = handle.update(cx, |view, _, _| {
                    assert!(!view.polling_jobs);
                });

                // Remove printer updates live daemon
                let _ = handle.update(cx, |view, _, cx| {
                    let p = view.saved[0].clone();
                    view.remove_saved(p, cx);
                });
                for _ in 0..80 {
                    std::thread::sleep(Duration::from_millis(20));
                    let empty = handle
                        .update(cx, |view, _, _| {
                            view.drain_bg_events();
                            view.saved.is_empty()
                        })
                        .unwrap();
                    if empty {
                        break;
                    }
                }
                let _ = handle.update(cx, |view, _, _| {
                    assert!(view.saved.is_empty());
                });

                passed_win.set(true);
                cx.update(|cx| cx.quit());
            })
            .detach();
        });

        assert!(passed.get(), "live daemon UI test must complete");
        assert!(seed_client.list_saved_printers().unwrap().is_empty());
        daemon.stop();
        assert!(!sock.exists(), "daemon.stop() must remove socket file");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
