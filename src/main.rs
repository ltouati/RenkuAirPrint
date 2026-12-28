// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

mod ui;

use crate::ui::{AirPrintLaunchOpts, AirPrintTab, AirPrintView};
use gpui::{AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use gpui_renku::RenkuPlatform;
use renku_airprint::i18n::{APP_SIGNATURE, Catalog};
use renku_airprint::spool::sanitize_attr_value;
use renku_ipp::client::IppClient;
use renku_ipp::http::IppEndpoint;
use renku_ipp::tls::TofuPolicy;
use renku_kit::HaikuTheme;
use std::net::{Ipv4Addr, SocketAddr};
use std::process::ExitCode;
use std::time::Duration;

fn print_help() {
    println!("RenkuAirPrint — Pure-Rust AirPrint & IPP Everywhere Manager for RenkuOS");
    println!();
    println!("Usage: renku-airprint [options]");
    println!("  --probe-ipp <ip[:port]>    Probe IPP/AirPrint capabilities on a LAN printer");
    println!("  --demo                     Populate sample AirPrint printers & queue");
    println!("  --demo-tofu                Show certificate verification prompt in demo mode");
    println!("  --empty                    Show empty-state view without live scanning");
    println!("  --tab <printers|queue>     Start on the Printers or Queue tab");
    println!("  --dark / --light           Force Dark or Light theme");
    println!("  --locale <locale>          Override locale");
    println!("  -h, --help                 Show this help message");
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

fn main() -> ExitCode {
    let mut launch = AirPrintLaunchOpts::default();
    let mut force_dark: Option<bool> = None;
    let mut locale_override: Option<String> = None;
    let mut probe_ipp: Option<String> = None;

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
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("AirPrint".into()),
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
