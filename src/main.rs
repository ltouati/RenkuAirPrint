// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

mod ui;

use crate::ui::{AirPrintLaunchOpts, AirPrintTab, AirPrintView};
use gpui::{AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use gpui_renku::RenkuPlatform;
use renku_airprint::i18n::{APP_SIGNATURE, Catalog};
use renku_airprint::spool::{
    haiku_printers_dir, register_haiku_printer_folder, render_test_page, sanitize_attr_value,
    slugify_printer_id, unregister_haiku_printer_folder,
};
use renku_airprintd::client::AirPrintClient;
use renku_airprintd::ipc::{PrinterTarget, RasterPageHeader, SavedPrinter, SubmitTicket};
use renku_ipp::client::IppClient;
use renku_ipp::http::IppEndpoint;
use renku_ipp::model::{ColorMode, DuplexMode};
use renku_ipp::tls::TofuPolicy;
use renku_kit::HaikuTheme;
use std::net::{Ipv4Addr, SocketAddr};
use std::process::ExitCode;
use std::time::Duration;

fn print_help() {
    println!("RenkuAirPrint — Pure-Rust AirPrint & IPP Everywhere Manager for RenkuOS");
    println!();
    println!("Usage: renku-airprint [options]");
    println!("  --probe-ipp <ip[:port]>       Probe IPP/AirPrint capabilities on a LAN printer");
    println!("  --ipc-ping                    Ping renku-airprintd over Unix IPC");
    println!("  --ipc-discover                Discover AirPrint printers via daemon + mDNS");
    println!("  --ipc-probe <ip[:port]>       Probe printer via daemon (--tls, --allow-first-use)");
    println!("  --ipc-add-printer <ip[:port]> Probe, trust (--trust-tofu), save & register spool");
    println!("  --ipc-list-printers           List saved printers from daemon");
    println!("  --ipc-remove-printer <id>     Remove saved printer (and spool if --register-spool)");
    println!("  --ipc-print-test <id>         Submit test page (--format <mime>, --mono)");
    println!("  --ipc-jobs                    List active/completed jobs from daemon");
    println!("  --ipc-cancel-job <local_id>   Cancel job via IPP Cancel-Job");
    println!("  --ipc-clear-jobs              Clear completed jobs from daemon queue");
    println!("  --demo                        Populate sample AirPrint printers & queue");
    println!("  --demo-tofu                   Show certificate verification prompt in demo mode");
    println!("  --empty                       Show empty-state view without live scanning");
    println!("  --tab <printers|queue>        Start on the Printers or Queue tab");
    println!("  --dark / --light              Force Dark or Light theme");
    println!("  --locale <locale>             Override locale");
    println!("  -h, --help                    Show this help message");
}

fn parse_ip_port(spec: &str, default_port: u16) -> Result<(Ipv4Addr, u16), String> {
    if let Some((ip_s, port_s)) = spec.split_once(':') {
        let ip = ip_s.parse::<Ipv4Addr>().map_err(|e| format!("invalid IP: {e}"))?;
        let port = port_s.parse::<u16>().map_err(|e| format!("invalid port: {e}"))?;
        Ok((ip, port))
    } else {
        let ip = spec.parse::<Ipv4Addr>().map_err(|e| format!("invalid IP: {e}"))?;
        Ok((ip, default_port))
    }
}

fn build_target(ip: Ipv4Addr, port: u16, use_tls: bool, uuid: Option<String>) -> PrinterTarget {
    PrinterTarget {
        ip,
        port,
        host_header: ip.to_string(),
        resource_path: "/ipp/print".into(),
        use_tls,
        instance_name: None,
        uuid,
    }
}

fn main() -> ExitCode {
    let mut launch = AirPrintLaunchOpts::default();
    let mut force_dark: Option<bool> = None;
    let mut locale_override: Option<String> = None;
    let mut probe_ipp: Option<String> = None;
    let mut ipc_cmd: Option<String> = None;
    let mut ipc_arg: Option<String> = None;
    let mut use_tls = false;
    let mut allow_first_use = false;
    let mut trust_tofu = false;
    let mut register_spool = false;
    let mut format_override: Option<String> = None;
    let mut mono = false;
    let mut uuid_override: Option<String> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return ExitCode::SUCCESS;
            }
            "--demo" => launch.demo_mode = true,
            "--demo-tofu" => {
                launch.demo_mode = true;
                launch.demo_tofu = true;
            }
            "--empty" => launch.empty_mode = true,
            "--tls" => use_tls = true,
            "--allow-first-use" => allow_first_use = true,
            "--trust-tofu" => trust_tofu = true,
            "--register-spool" => register_spool = true,
            "--mono" => mono = true,
            "--format" => match args.next() {
                Some(v) => format_override = Some(v),
                None => {
                    eprintln!("Error: --format requires a MIME type");
                    return ExitCode::FAILURE;
                }
            },
            "--uuid" => match args.next() {
                Some(v) => uuid_override = Some(v),
                None => {
                    eprintln!("Error: --uuid requires a value");
                    return ExitCode::FAILURE;
                }
            },
            "--ipc-ping" | "--ipc-discover" | "--ipc-list-printers" | "--ipc-jobs"
            | "--ipc-clear-jobs" => ipc_cmd = Some(arg),
            "--ipc-probe" | "--ipc-add-printer" | "--ipc-remove-printer" | "--ipc-print-test"
            | "--ipc-cancel-job" => match args.next() {
                Some(v) => {
                    ipc_cmd = Some(arg);
                    ipc_arg = Some(v);
                }
                None => {
                    eprintln!("Error: {arg} requires a value");
                    return ExitCode::FAILURE;
                }
            },
            "--tab" => match args.next().as_deref() {
                Some("queue") => launch.initial_tab = AirPrintTab::Queue,
                Some("printers") => launch.initial_tab = AirPrintTab::Printers,
                _ => {
                    eprintln!("Error: --tab requires 'printers' or 'queue'");
                    return ExitCode::FAILURE;
                }
            },
            "--dark" => force_dark = Some(true),
            "--light" => force_dark = Some(false),
            "--locale" => match args.next() {
                Some(v) => locale_override = Some(v),
                None => {
                    eprintln!("Error: --locale requires a value");
                    return ExitCode::FAILURE;
                }
            },
            "--probe-ipp" => match args.next() {
                Some(v) => probe_ipp = Some(v),
                None => {
                    eprintln!("Error: --probe-ipp requires <ip[:port]>");
                    return ExitCode::FAILURE;
                }
            },
            other => {
                eprintln!("Error: unknown option '{other}' (use --help)");
                return ExitCode::FAILURE;
            }
        }
    }

    if let Some(cmd) = ipc_cmd {
        let client = AirPrintClient::default();
        return match cmd.as_str() {
            "--ipc-ping" => match client.ping() {
                Ok(()) => {
                    println!("pong");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("[ERROR] {e}");
                    ExitCode::FAILURE
                }
            },
            "--ipc-discover" => match client.discover(Duration::from_secs(2)) {
                Ok(printers) => {
                    for p in &printers {
                        println!(
                            "[PRINTER] name={} ip={} port={} tls={} rp={}",
                            sanitize_attr_value(&p.name),
                            p.ip,
                            p.port,
                            p.use_tls,
                            sanitize_attr_value(&p.resource_path)
                        );
                    }
                    println!("[OK] discovered {} printer(s)", printers.len());
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("[ERROR] discover failed: {e}");
                    ExitCode::FAILURE
                }
            },
            "--ipc-probe" => {
                let spec = ipc_arg.unwrap_or_default();
                let (ip, port) = match parse_ip_port(&spec, if use_tls { 443 } else { 631 }) {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!("[ERROR] {e}");
                        return ExitCode::FAILURE;
                    }
                };
                let target = build_target(ip, port, use_tls, uuid_override);
                match client.probe(target, allow_first_use) {
                    Ok((caps, fp, pinned)) => {
                        println!(
                            "[OK] probed name={} pinned={} fp={}",
                            sanitize_attr_value(&caps.name),
                            pinned,
                            fp.as_deref().unwrap_or("none")
                        );
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("[ERROR] probe failed: {e}");
                        ExitCode::FAILURE
                    }
                }
            }
            "--ipc-add-printer" => {
                let spec = ipc_arg.unwrap_or_default();
                let (ip, port) = match parse_ip_port(&spec, if use_tls { 443 } else { 631 }) {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!("[ERROR] {e}");
                        return ExitCode::FAILURE;
                    }
                };
                let target = build_target(ip, port, use_tls, uuid_override);
                let (caps, fp, _) = match client.probe(target.clone(), trust_tofu || allow_first_use) {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!("[ERROR] probe failed: {e}");
                        return ExitCode::FAILURE;
                    }
                };
                if trust_tofu
                    && let Some(ref sha) = fp
                    && let Err(e) = client.trust_certificate(&target.trust_key(), sha)
                {
                    eprintln!("[ERROR] trust_certificate failed: {e}");
                    return ExitCode::FAILURE;
                }
                let id = slugify_printer_id(&caps.name);
                let saved = SavedPrinter {
                    id: id.clone(),
                    name: caps.name.clone(),
                    model: caps.make_and_model.clone(),
                    target: target.clone(),
                    capabilities: Some(caps),
                };
                if let Err(e) = client.save_printer(saved.clone()) {
                    eprintln!("[ERROR] save_printer failed: {e}");
                    return ExitCode::FAILURE;
                }
                if register_spool
                    && let Err(e) = register_haiku_printer_folder(&haiku_printers_dir(), &saved)
                {
                    eprintln!("[ERROR] register_haiku_printer_folder failed: {e}");
                    return ExitCode::FAILURE;
                }
                println!(
                    "[OK] saved id={} name={} fp={}",
                    saved.id,
                    sanitize_attr_value(&saved.name),
                    fp.as_deref().unwrap_or("none")
                );
                ExitCode::SUCCESS
            }
            "--ipc-list-printers" => match client.list_saved_printers() {
                Ok(printers) => {
                    for p in &printers {
                        println!(
                            "[SAVED] id={} name={} uri={}",
                            p.id,
                            sanitize_attr_value(&p.name),
                            p.target.ipp_uri()
                        );
                    }
                    println!("[OK] {} saved printer(s)", printers.len());
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("[ERROR] list_saved_printers failed: {e}");
                    ExitCode::FAILURE
                }
            },
            "--ipc-remove-printer" => {
                let id = ipc_arg.unwrap_or_default();
                let name_for_spool = client
                    .get_saved_printer(&id)
                    .ok()
                    .flatten()
                    .map(|p| p.name);
                if let Err(e) = client.remove_printer(&id) {
                    eprintln!("[ERROR] remove_printer failed: {e}");
                    return ExitCode::FAILURE;
                }
                if register_spool && let Some(name) = name_for_spool {
                    let _ = unregister_haiku_printer_folder(&haiku_printers_dir(), &name);
                }
                println!("[OK] removed {id}");
                ExitCode::SUCCESS
            }
            "--ipc-print-test" => {
                let id = ipc_arg.unwrap_or_default();
                let saved = match client.get_saved_printer(&id) {
                    Ok(Some(p)) => p,
                    Ok(None) => {
                        eprintln!("[ERROR] printer '{id}' not found");
                        return ExitCode::FAILURE;
                    }
                    Err(e) => {
                        eprintln!("[ERROR] get_saved_printer failed: {e}");
                        return ExitCode::FAILURE;
                    }
                };
                let color_mode = if mono { ColorMode::Monochrome } else { ColorMode::Color };
                let (w, h) = (256u32, 256u32);
                let pixels = render_test_page(w, h, color_mode);
                let hdr = RasterPageHeader {
                    width_px: w,
                    height_px: h,
                    dpi: 150,
                    color_mode,
                    duplex: DuplexMode::OneSided,
                };
                let ticket = SubmitTicket {
                    job_name: format!("E2E Test ({})", format_override.as_deref().unwrap_or("auto")),
                    user_name: "renku-ci".into(),
                    copies: 1,
                    color_mode,
                    duplex: DuplexMode::OneSided,
                    media_name: Some("iso_a4_210x297mm".into()),
                    dpi: 150,
                    preferred_format: format_override,
                };
                match client.submit_raster_job(saved.target, ticket, &[(hdr, pixels.as_slice())]) {
                    Ok(job) => {
                        println!(
                            "[OK] job local_id={} remote_id={:?} format={} state={}",
                            job.local_id, job.remote_job_id, job.document_format, job.state
                        );
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("[ERROR] submit_raster_job failed: {e}");
                        ExitCode::FAILURE
                    }
                }
            }
            "--ipc-jobs" => match client.list_jobs() {
                Ok(jobs) => {
                    for j in &jobs {
                        println!(
                            "[JOB] local_id={} remote_id={:?} format={} state={}",
                            j.local_id, j.remote_job_id, j.document_format, j.state
                        );
                    }
                    println!("[OK] {} job(s)", jobs.len());
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("[ERROR] list_jobs failed: {e}");
                    ExitCode::FAILURE
                }
            },
            "--ipc-cancel-job" => {
                let Ok(lid) = ipc_arg.unwrap_or_default().parse::<u64>() else {
                    eprintln!("[ERROR] invalid local_id");
                    return ExitCode::FAILURE;
                };
                match client.cancel_job(lid, "renku-ci") {
                    Ok(()) => {
                        println!("[OK] canceled job {lid}");
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("[ERROR] cancel_job failed: {e}");
                        ExitCode::FAILURE
                    }
                }
            }
            "--ipc-clear-jobs" => match client.clear_completed_jobs() {
                Ok(()) => {
                    println!("[OK] cleared completed jobs");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("[ERROR] clear_completed_jobs failed: {e}");
                    ExitCode::FAILURE
                }
            },
            _ => ExitCode::FAILURE,
        };
    }

    if let Some(target) = probe_ipp {
        let (ip, port) = match parse_ip_port(&target, 631) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[ERROR] {e}");
                return ExitCode::FAILURE;
            }
        };
        let endpoint = IppEndpoint {
            addr: SocketAddr::from((ip, port)),
            host_header: format!("{ip}:{port}"),
            resource_path: "/ipp/print".into(),
            use_tls: false,
            tls_policy: TofuPolicy::RecordFirstUse,
            timeout: Duration::from_secs(5),
            allow_loopback: ip.is_loopback(),
        };
        let client = IppClient::new(endpoint, format!("ipp://{ip}:{port}/ipp/print"));
        return match client.get_printer_attributes() {
            Ok((caps, _)) => {
                println!(
                    "[OK] Printer: {} ({})",
                    sanitize_attr_value(&caps.name),
                    sanitize_attr_value(&caps.make_and_model)
                );
                let formats: Vec<String> = caps
                    .document_formats
                    .iter()
                    .map(|f| sanitize_attr_value(f))
                    .collect();
                println!("     Formats: {}", formats.join(", "));
                println!(
                    "     Media:   {} size(s), default={:?}",
                    caps.media_sizes.len(),
                    caps.default_media.as_deref().map(sanitize_attr_value)
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("[ERROR] Probe failed: {}", sanitize_attr_value(&e));
                ExitCode::FAILURE
            }
        };
    }

    let catalog = Catalog::load_for_locale(locale_override.as_deref());
    let platform = match RenkuPlatform::new(APP_SIGNATURE) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Failed to initialize RenkuPlatform: {e}");
            return ExitCode::FAILURE;
        }
    };

    Application::with_platform(platform).run(move |cx| {
        let mut theme = HaikuTheme::from_system();
        let sys_plain = theme.plain_font_size;
        let sys_bold = theme.bold_font_size;
        if let Some(dark) = force_dark {
            theme = if dark {
                HaikuTheme::dark()
            } else {
                HaikuTheme::light()
            };
            theme.plain_font_size = sys_plain;
            theme.bold_font_size = sys_bold;
        }
        let ui_scale = (theme.plain_font_size / 12.0).clamp(1.0, 2.0);
        let display_id = cx.primary_display().map(|d| d.id());
        let bounds = Bounds::centered(
            display_id,
            size(px((560.0 * ui_scale).round()), px((475.0 * ui_scale).round())),
            cx,
        );
        let window_title = catalog.tr("AirPrint").to_string();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(window_title.into()),
                ..Default::default()
            }),
            focus: true,
            show: true,
            ..Default::default()
        };
        cx.open_window(options, move |window, cx| {
            window.set_rem_size(px(16.0 * ui_scale));
            cx.new(|cx| AirPrintView::new(theme, catalog, launch, window, cx))
        })
        .detach();
    });

    ExitCode::SUCCESS
}
