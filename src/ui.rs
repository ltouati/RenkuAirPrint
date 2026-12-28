// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use gpui::{
    Context, InteractiveElement, IntoElement, MouseButton, ParentElement, Render, Styled, Window,
    div, px, rgb,
};
use renku_airprint::i18n::Catalog;
use renku_airprint::spool::{
    format_fingerprint_preview, haiku_printers_dir, register_haiku_printer_folder,
    slugify_printer_id,
};
use renku_airprintd::client::AirPrintClient;
use renku_airprintd::ipc::{
    DiscoveredPrinter, JobRecord, PrinterTarget, RasterPageHeader, SavedPrinter, SubmitTicket,
};
use renku_ipp::model::{ColorMode, DuplexMode, MarkerInfo, PrinterCapabilities, Resolution};
use renku_kit::HaikuTheme;
use renku_kit::controls::{renku_badge, renku_separator};
use renku_kit::theme::{B_DARKEN_1_TINT, tint_color};
use std::net::Ipv4Addr;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AirPrintTab {
    Printers,
    Queue,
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
    ProbeFinished {
        printer: Box<DiscoveredPrinter>,
        result: Box<ProbeOutcome>,
    },
    StatusNote(String),
}

pub struct AirPrintView {
    theme: HaikuTheme,
    catalog: Catalog,
    active_tab: AirPrintTab,
    client: AirPrintClient,
    discovered: Vec<DiscoveredPrinter>,
    saved: Vec<SavedPrinter>,
    jobs: Vec<JobRecord>,
    scanning: bool,
    status_message: String,
    pending_tls: Option<PendingTlsApproval>,
    rx: Receiver<BgEvent>,
    tx: mpsc::SyncSender<BgEvent>,
}

impl AirPrintView {
    pub fn new(
        theme: HaikuTheme,
        catalog: Catalog,
        demo_mode: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (tx, rx) = mpsc::sync_channel(32);
        let mut view = Self {
            theme,
            catalog,
            active_tab: AirPrintTab::Printers,
            client: AirPrintClient::default(),
            discovered: Vec::new(),
            saved: Vec::new(),
            jobs: Vec::new(),
            scanning: false,
            status_message: String::new(),
            pending_tls: None,
            rx,
            tx,
        };

        if demo_mode {
            view.populate_demo_data();
        } else {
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
                        if view.drain_bg_events() {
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

    fn populate_demo_data(&mut self) {
        let ip1 = Ipv4Addr::new(192, 168, 86, 42);
        let ip2 = Ipv4Addr::new(192, 168, 86, 77);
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
            capabilities: Some(PrinterCapabilities {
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
            }),
        }];

        self.discovered = vec![DiscoveredPrinter {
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
        }];

        self.jobs = vec![
            JobRecord {
                local_id: 1,
                remote_job_id: Some(14),
                printer_name: "Office HP 9010".into(),
                job_name: "RenkuOS Architecture Notes.pdf".into(),
                pages: 4,
                document_format: "image/urf".into(),
                state: "completed".into(),
                detail: "job-completed-successfully".into(),
            },
            JobRecord {
                local_id: 2,
                remote_job_id: Some(15),
                printer_name: "Office HP 9010".into(),
                job_name: "Boarding Pass".into(),
                pages: 1,
                document_format: "image/urf".into(),
                state: "processing".into(),
                detail: "printing".into(),
            },
        ];
        self.status_message = self.catalog.tr("Ready").to_string();
    }

    fn drain_bg_events(&mut self) -> bool {
        let mut changed = false;
        while let Ok(ev) = self.rx.try_recv() {
            changed = true;
            match ev {
                BgEvent::Discovered(list) => {
                    self.scanning = false;
                    self.discovered = list;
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
                    self.jobs = list;
                }
                BgEvent::ProbeFinished { printer, result } => match *result {
                    Ok((caps, Some(fp), false)) if printer.use_tls => {
                        self.pending_tls = Some(PendingTlsApproval {
                            printer: *printer,
                            capabilities: caps,
                            fingerprint: fp,
                        });
                        self.status_message = self
                            .catalog
                            .tr("Approve printer certificate to finish setup")
                            .to_string();
                    }
                    Ok((caps, _, _)) => {
                        self.finish_add_printer(*printer, caps);
                    }
                    Err(e) => {
                        self.status_message = format!("Setup failed: {e}");
                    }
                },
                BgEvent::StatusNote(note) => {
                    self.status_message = note;
                }
            }
        }
        changed
    }

    fn trigger_refresh(&mut self, cx: &mut Context<Self>) {
        self.scanning = true;
        self.status_message = self.catalog.tr("Scanning local network...").to_string();
        let tx = self.tx.clone();
        let client = self.client.clone();
        std::thread::spawn(move || {
            if let Ok(saved) = client.list_saved_printers() {
                let _ = tx.send(BgEvent::SavedLoaded(saved));
            }
            if let Ok(jobs) = client.list_jobs() {
                let _ = tx.send(BgEvent::JobsLoaded(jobs));
            }
            match client.discover(Duration::from_millis(800)) {
                Ok(list) => {
                    let _ = tx.send(BgEvent::Discovered(list));
                }
                Err(_) => {
                    // Fallback direct discovery if daemon isn't running yet
                    let direct = renku_airprintd::discovery::discover_airprint_printers(
                        Duration::from_millis(600),
                    );
                    let _ = tx.send(BgEvent::Discovered(direct));
                }
            }
        });
        cx.notify();
    }

    fn start_add_discovered(&mut self, printer: DiscoveredPrinter, cx: &mut Context<Self>) {
        self.status_message = format!("Connecting to {}...", printer.name);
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

    fn finish_add_printer(&mut self, printer: DiscoveredPrinter, caps: PrinterCapabilities) {
        let saved = SavedPrinter {
            id: slugify_printer_id(&printer.name),
            name: printer.name.clone(),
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
        let _ = self.client.save_printer(saved.clone());
        let _ = register_haiku_printer_folder(&haiku_printers_dir(), &saved);
        self.saved.retain(|p| p.id != saved.id);
        self.saved.push(saved);
        self.status_message = format!("Added {}", printer.name);
    }

    fn approve_pending_tls(&mut self, cx: &mut Context<Self>) {
        if let Some(pending) = self.pending_tls.take() {
            let target = PrinterTarget {
                ip: pending.printer.ip,
                port: pending.printer.port,
                host_header: pending.printer.hostname.clone(),
                resource_path: pending.printer.resource_path.clone(),
                use_tls: pending.printer.use_tls,
                instance_name: Some(pending.printer.instance_name.clone()),
                uuid: pending.capabilities.uuid.clone().or(pending.printer.uuid.clone()),
            };
            let _ = self
                .client
                .trust_certificate(&target.trust_key(), &pending.fingerprint);
            self.finish_add_printer(pending.printer, pending.capabilities);
            cx.notify();
        }
    }

    fn print_test_page(&mut self, printer: SavedPrinter, cx: &mut Context<Self>) {
        self.status_message = format!("Sending test page to {}...", printer.name);
        let tx = self.tx.clone();
        let client = self.client.clone();
        std::thread::spawn(move || {
            let hdr = RasterPageHeader {
                width_px: 300,
                height_px: 200,
                dpi: 150,
                color_mode: ColorMode::Color,
                duplex: DuplexMode::OneSided,
            };
            // Clean white page with RenkuOS accent header bar
            let mut pixels = vec![0xFFu8; (300 * 200 * 3) as usize];
            for y in 20..52 {
                for x in 24..276 {
                    let idx = ((y * 300 + x) * 3) as usize;
                    pixels[idx] = 0x33;
                    pixels[idx + 1] = 0x66;
                    pixels[idx + 2] = 0x98;
                }
            }
            let ticket = SubmitTicket {
                job_name: "RenkuOS AirPrint Test Page".into(),
                user_name: std::env::var("USER").unwrap_or_else(|_| "user".into()),
                copies: 1,
                color_mode: ColorMode::Color,
                duplex: DuplexMode::OneSided,
                media_name: printer
                    .capabilities
                    .as_ref()
                    .and_then(|c| c.default_media.clone()),
                dpi: 150,
                preferred_format: None,
            };
            match client.submit_raster_job(printer.target, ticket, &[(hdr, &pixels)]) {
                Ok(job) => {
                    let _ = tx.send(BgEvent::StatusNote(format!(
                        "Test page sent (#{})",
                        job.remote_job_id.unwrap_or(job.local_id as i32)
                    )));
                    if let Ok(jobs) = client.list_jobs() {
                        let _ = tx.send(BgEvent::JobsLoaded(jobs));
                    }
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::StatusNote(format!("Test page failed: {e}")));
                }
            }
        });
        cx.notify();
    }

    fn remove_saved(&mut self, id: String, cx: &mut Context<Self>) {
        let _ = self.client.remove_printer(&id);
        self.saved.retain(|p| p.id != id);
        self.status_message = self.catalog.tr("Printer removed").to_string();
        cx.notify();
    }
}

impl Render for AirPrintView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let is_dark = ((theme.panel_bg >> 16) & 0xff) < 128;
        let card_bg = if is_dark { 0x353941 } else { theme.doc_bg };
        let muted_text = if is_dark { 0xB8C0CC } else { 0x5C6470 };
        let accent = theme.control_highlight;

        let tab_printers_active = self.active_tab == AirPrintTab::Printers;
        let tab_queue_active = self.active_tab == AirPrintTab::Queue;

        let mut root = div()
            .size_full()
            .bg(rgb(theme.panel_bg))
            .text_color(rgb(theme.panel_text))
            .flex()
            .flex_col()
            .p(px(14.0))
            .gap(px(10.0));

        // Top bar: segmented tabs + Refresh button
        root = root.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("tab-printers")
                                .px(px(12.0))
                                .py(px(5.0))
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(rgb(if tab_printers_active {
                                    accent
                                } else {
                                    theme.control_border
                                }))
                                .bg(rgb(if tab_printers_active {
                                    accent
                                } else {
                                    theme.control_bg
                                }))
                                .text_color(rgb(if tab_printers_active {
                                    0xFFFFFF
                                } else {
                                    theme.control_text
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
                                .px(px(12.0))
                                .py(px(5.0))
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(rgb(if tab_queue_active {
                                    accent
                                } else {
                                    theme.control_border
                                }))
                                .bg(rgb(if tab_queue_active {
                                    accent
                                } else {
                                    theme.control_bg
                                }))
                                .text_color(rgb(if tab_queue_active {
                                    0xFFFFFF
                                } else {
                                    theme.control_text
                                }))
                                .text_sm()
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.active_tab = AirPrintTab::Queue;
                                        cx.notify();
                                    }),
                                )
                                .child(format!(
                                    "{} ({})",
                                    self.catalog.tr("Queue"),
                                    self.jobs.len()
                                )),
                        ),
                )
                .child(
                    div()
                        .id("btn-refresh")
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(rgb(theme.control_border))
                        .bg(rgb(theme.control_bg))
                        .text_color(rgb(theme.control_text))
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

        root = root.child(renku_separator(&theme));

        // Optional TOFU TLS certificate approval banner
        if let Some(pending) = &self.pending_tls {
            let fp_preview = format_fingerprint_preview(&pending.fingerprint);
            let pname = pending.printer.name.clone();
            root = root.child(
                div()
                    .p(px(10.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(accent))
                    .bg(rgb(card_bg))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_sm()
                            .child(format!("Trust certificate for {pname}?")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(muted_text))
                            .child(format!("SHA-256: {fp_preview}")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("btn-trust-tls")
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(4.0))
                                    .bg(rgb(accent))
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
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(4.0))
                                    .border_1()
                                    .border_color(rgb(theme.control_border))
                                    .bg(rgb(theme.control_bg))
                                    .text_xs()
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.pending_tls = None;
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
            // Section 1: Installed Printers
            content = content.child(
                div()
                    .text_xs()
                    .text_color(rgb(muted_text))
                    .child(self.catalog.tr("MY PRINTERS").to_string()),
            );

            if self.saved.is_empty() {
                content = content.child(
                    div()
                        .p(px(12.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(rgb(theme.control_border))
                        .bg(rgb(card_bg))
                        .text_sm()
                        .text_color(rgb(muted_text))
                        .child(
                            self.catalog
                                .tr("No AirPrint printers added yet. Pick one below.")
                                .to_string(),
                        ),
                );
            } else {
                for (idx, p) in self.saved.iter().cloned().enumerate() {
                    let p_test = p.clone();
                    let p_rem_id = p.id.clone();
                    let mut card = div()
                        .p(px(10.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(rgb(theme.control_border))
                        .bg(rgb(card_bg))
                        .flex()
                        .flex_col()
                        .gap(px(6.0));

                    let badges = div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(renku_badge(
                            &theme,
                            if p.target.use_tls { "IPPS" } else { "IPP" },
                        ));

                    card = card.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(div().text_sm().child(p.name.clone()))
                                            .child(badges),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(muted_text))
                                            .child(format!("{} • {}", p.model, p.target.ip)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id(("btn-test", idx))
                                            .px(px(8.0))
                                            .py(px(4.0))
                                            .rounded(px(4.0))
                                            .border_1()
                                            .border_color(rgb(theme.control_border))
                                            .bg(rgb(theme.control_bg))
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
                                            .px(px(8.0))
                                            .py(px(4.0))
                                            .rounded(px(4.0))
                                            .border_1()
                                            .border_color(rgb(theme.control_border))
                                            .bg(rgb(theme.control_bg))
                                            .text_xs()
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.remove_saved(p_rem_id.clone(), cx);
                                                }),
                                            )
                                            .child(self.catalog.tr("Remove").to_string()),
                                    ),
                            ),
                    );

                    // Marker / ink level pills if reported by printer
                    if let Some(caps) = &p.capabilities
                        && !caps.markers.is_empty()
                    {
                        let mut bar_row = div().flex().gap(px(8.0));
                        for m in caps.markers.iter().take(4) {
                            let pct = m.level.clamp(0, 100);
                            let fill_color = match m.name.to_ascii_lowercase().as_str() {
                                s if s.contains("cyan") => 0x00A4E4,
                                s if s.contains("magenta") => 0xD81B60,
                                s if s.contains("yellow") => 0xE6B800,
                                _ => 0x333A45,
                            };
                            bar_row = bar_row.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .w(px(36.0))
                                            .h(px(6.0))
                                            .rounded(px(3.0))
                                            .bg(rgb(tint_color(theme.panel_bg, B_DARKEN_1_TINT)))
                                            .child(
                                                div()
                                                    .w(px(36.0 * (pct as f32) / 100.0))
                                                    .h(px(6.0))
                                                    .rounded(px(3.0))
                                                    .bg(rgb(fill_color)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(muted_text))
                                            .child(format!("{} {pct}%", m.name)),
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
                    .text_color(rgb(muted_text))
                    .child(self.catalog.tr("NEARBY AIRPRINT PRINTERS").to_string()),
            );

            if self.discovered.is_empty() {
                content = content.child(
                    div()
                        .p(px(12.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(rgb(theme.control_border))
                        .bg(rgb(card_bg))
                        .text_sm()
                        .text_color(rgb(muted_text))
                        .child(if self.scanning {
                            self.catalog.tr("Looking for AirPrint printers on your network...").to_string()
                        } else {
                            self.catalog.tr("No new printers found on the local network.").to_string()
                        }),
                );
            } else {
                for (idx, d) in self.discovered.iter().cloned().enumerate() {
                    let already_added = self.saved.iter().any(|s| {
                        s.target.ip == d.ip && s.target.resource_path == d.resource_path
                    });
                    let d_add = d.clone();
                    let caps_summary = format!(
                        "{} • {}{}",
                        d.model,
                        if d.color { "Color" } else { "Mono" },
                        if d.duplex { " • Duplex" } else { "" }
                    );
                    content = content.child(
                        div()
                            .p(px(10.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(rgb(theme.control_border))
                            .bg(rgb(card_bg))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(div().text_sm().child(d.name.clone()))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(muted_text))
                                            .child(caps_summary),
                                    ),
                            )
                            .child(if already_added {
                                div()
                                    .text_xs()
                                    .text_color(rgb(muted_text))
                                    .child(self.catalog.tr("Added").to_string())
                                    .into_any_element()
                            } else {
                                div()
                                    .id(("btn-add", idx))
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(4.0))
                                    .bg(rgb(accent))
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
            content = content.child(
                div()
                    .text_xs()
                    .text_color(rgb(muted_text))
                    .child(self.catalog.tr("PRINT QUEUE").to_string()),
            );

            if self.jobs.is_empty() {
                content = content.child(
                    div()
                        .p(px(12.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(rgb(theme.control_border))
                        .bg(rgb(card_bg))
                        .text_sm()
                        .text_color(rgb(muted_text))
                        .child(self.catalog.tr("No active or recent print jobs.").to_string()),
                );
            } else {
                for j in &self.jobs {
                    content = content.child(
                        div()
                            .p(px(10.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(rgb(theme.control_border))
                            .bg(rgb(card_bg))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(div().text_sm().child(j.job_name.clone()))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(muted_text))
                                            .child(format!(
                                                "{} • {} page(s) • {}",
                                                j.printer_name, j.pages, j.document_format
                                            )),
                                    ),
                            )
                            .child(renku_badge(&theme, j.state.clone())),
                    );
                }
            }
        }

        root = root.child(content);

        // Status footer
        root = root.child(renku_separator(&theme)).child(
            div()
                .text_xs()
                .text_color(rgb(muted_text))
                .child(self.status_message.clone()),
        );

        root
    }
}
