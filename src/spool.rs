// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use renku_airprintd::ipc::SavedPrinter;
use renku_airprintd::log::{log_error, log_info};
use renku_ipp::model::{ColorMode, DuplexMode};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Converts a human-readable printer name into a safe, stable `SavedPrinter.id`
/// matching `renku_airprintd::store::valid_printer_id`.
pub fn slugify_printer_id(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "airprint-printer".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Sanitizes a printer folder name for `B_USER_PRINTERS_DIRECTORY`.
/// Strips path separators, control characters, leading dots, and leading dashes
/// so names can never be misinterpreted as traversal or CLI option flags.
pub fn sanitize_spool_folder_name(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\' && *c != ':')
        .take(64)
        .collect();
    let trimmed = clean.trim().trim_start_matches(['.', '-']).trim();
    if trimmed.is_empty() {
        "AirPrint Printer".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Strips control/bidi characters from attribute values written to BFS xattrs.
pub fn sanitize_attr_value(raw: &str) -> String {
    raw.chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
        })
        .take(256)
        .collect()
}

/// Formats a full 64-hex SHA-256 fingerprint into two 16-byte grouped lines
/// (`AA:BB:...:00` / `11:22:...:FF`) so users can verify all 256 bits in TOFU dialogs.
pub fn format_fingerprint_lines(sha256_hex: &str) -> (String, String) {
    let upper: String = sha256_hex
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(64)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let bytes = upper.as_bytes();
    let mut pairs = Vec::with_capacity(32);
    for chunk in bytes.chunks(2) {
        if let Ok(s) = std::str::from_utf8(chunk) {
            pairs.push(s);
        }
    }
    if pairs.is_empty() {
        return ("Unknown".into(), String::new());
    }
    let split = pairs.len().min(16);
    let line1 = pairs[..split].join(":");
    let line2 = pairs[split..].join(":");
    (line1, line2)
}

/// Default Haiku/RenkuOS `B_USER_PRINTERS_DIRECTORY`.
pub fn haiku_printers_dir() -> PathBuf {
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join("config/settings/printers");
    }
    PathBuf::from("/boot/home/config/settings/printers")
}

/// Builds a safe `/bin/addattr` argument list with `-P` (never follow symlinks)
/// and `--` before positional operands so values starting with `-` (e.g., `-f`)
/// can never be parsed by `getopt_long` as CLI flags.
pub fn build_addattr_args<'a>(
    attr_type: &'a str,
    attr_name: &'a str,
    attr_val: &'a str,
    target_path: &'a str,
) -> [&'a str; 7] {
    [
        "-P",
        "-t",
        attr_type,
        "--",
        attr_name,
        attr_val,
        target_path,
    ]
}

fn run_addattr(
    addattr: &Path,
    attr_type: &str,
    attr_name: &str,
    attr_val: &str,
    dir_str: &str,
) -> Result<(), String> {
    let args = build_addattr_args(attr_type, attr_name, attr_val, dir_str);
    let status = Command::new(addattr)
        .args(args)
        .status()
        .map_err(|e| format!("failed spawning addattr for {attr_name}: {e}"))?;
    if !status.success() {
        return Err(format!("addattr failed for {attr_name} (status {status})"));
    }
    Ok(())
}

/// Chooses the best default DPI from printer capabilities (preferring 300 DPI when available).
pub fn choose_default_dpi(printer: &SavedPrinter) -> i32 {
    let Some(caps) = &printer.capabilities else {
        return 300;
    };
    if caps.resolutions.iter().any(|r| r.x_dpi == 300) {
        return 300;
    }
    caps.resolutions
        .iter()
        .map(|r| r.x_dpi)
        .filter(|&d| (72..=2400).contains(&d))
        .min_by_key(|&d| (d - 300).abs())
        .unwrap_or(300)
}

/// Computes full media-matched page dimensions in pixels `(width_px, height_px)`
/// for a given printer and DPI (defaulting to A4 `210x297mm` -> `2480x3508` at 300 DPI).
pub fn test_page_dimensions_px(printer: &SavedPrinter, dpi: u32) -> (u32, u32) {
    let dpi_u64 = u64::from(dpi.clamp(72, 600));
    let (w_hmm, h_hmm) = printer
        .capabilities
        .as_ref()
        .map(|caps| {
            if let Some(def) = &caps.default_media
                && let Some(ms) = caps.media_sizes.iter().find(|m| &m.name == def)
            {
                return (ms.width_hundredths_mm, ms.height_hundredths_mm);
            }
            if caps
                .default_media
                .as_deref()
                .is_some_and(|m| m.contains("letter"))
            {
                return (21_590, 27_940);
            }
            (21_000, 29_700)
        })
        .unwrap_or((21_000, 29_700));
    let w_px = ((w_hmm.max(1000) as u64 * dpi_u64 + 1270) / 2540).clamp(300, 4960) as u32;
    let h_px = ((h_hmm.max(1000) as u64 * dpi_u64 + 1270) / 2540).clamp(300, 7016) as u32;
    (w_px, h_px)
}

/// Renders a full-page AirPrint test page matching the printer's exact media size
/// with margins, header banner, and color/grayscale calibration bars.
pub fn render_test_page(width_px: u32, height_px: u32, color_mode: ColorMode) -> Vec<u8> {
    let w = (width_px.clamp(1, 4960)) as usize;
    let h = (height_px.clamp(1, 7016)) as usize;
    let bpp = match color_mode {
        ColorMode::Color => 3usize,
        ColorMode::Monochrome => 1usize,
    };
    let total_bytes = w
        .checked_mul(h)
        .and_then(|px| px.checked_mul(bpp))
        .expect("bounded test page buffer size");
    let margin_x = (w / 10).max(24);
    let margin_y = (h / 12).max(24);
    let inner_right = w.saturating_sub(margin_x);
    let inner_bottom = h.saturating_sub(margin_y);
    let banner_top = margin_y + (h / 40);
    let banner_bot = banner_top + (h / 10);
    let bars_top = banner_bot + (h / 20);
    let bars_bot = bars_top + (h / 12);
    let border_t = (w / 300).max(4);

    match color_mode {
        ColorMode::Color => {
            let mut pixels = vec![0xFFu8; total_bytes];
            let set_rect = |buf: &mut [u8], x0: usize, y0: usize, x1: usize, y1: usize, rgb: [u8; 3]| {
                for y in y0.min(h)..y1.min(h) {
                    let row_off = y * w * 3;
                    for x in x0.min(w)..x1.min(w) {
                        let idx = row_off + x * 3;
                        buf[idx] = rgb[0];
                        buf[idx + 1] = rgb[1];
                        buf[idx + 2] = rgb[2];
                    }
                }
            };
            // Outer frame inside safe margins
            set_rect(&mut pixels, margin_x, margin_y, inner_right, margin_y + border_t, [0x33, 0x66, 0x98]);
            set_rect(&mut pixels, margin_x, inner_bottom.saturating_sub(border_t), inner_right, inner_bottom, [0x33, 0x66, 0x98]);
            set_rect(&mut pixels, margin_x, margin_y, margin_x + border_t, inner_bottom, [0x33, 0x66, 0x98]);
            set_rect(&mut pixels, inner_right.saturating_sub(border_t), margin_y, inner_right, inner_bottom, [0x33, 0x66, 0x98]);

            // RenkuOS steel-blue header bar + Haiku gold accent stripe
            let bx0 = margin_x + border_t * 4;
            let bx1 = inner_right.saturating_sub(border_t * 4);
            set_rect(&mut pixels, bx0, banner_top, bx1, banner_bot, [0x33, 0x66, 0x98]);
            set_rect(&mut pixels, bx0, banner_bot, bx1, banner_bot + (h / 80).max(8), [0xFF, 0xCB, 0x00]);

            // CMYK + RGB calibration blocks
            let swatches: [[u8; 3]; 6] = [
                [0x1A, 0x1C, 0x20], // Black
                [0x00, 0xA4, 0xE4], // Cyan
                [0xD8, 0x1B, 0x60], // Magenta
                [0xF5, 0xC4, 0x00], // Yellow
                [0x22, 0x99, 0x54], // Green
                [0x33, 0x66, 0x98], // Renku Blue
            ];
            let span = bx1.saturating_sub(bx0);
            let cell = span / swatches.len();
            let gap = (cell / 10).max(6);
            for (i, rgb) in swatches.iter().enumerate() {
                let x0 = bx0 + i * cell;
                let x1 = (x0 + cell).saturating_sub(gap);
                set_rect(&mut pixels, x0, bars_top, x1, bars_bot, *rgb);
            }

            // Horizontal alignment rules
            let mut ry = bars_bot + (h / 16);
            for step in 0..5 {
                let shade = (40 + step * 35) as u8;
                set_rect(&mut pixels, bx0, ry, bx1, ry + (border_t * 2), [shade, shade, shade]);
                ry += h / 18;
            }
            pixels
        }
        ColorMode::Monochrome => {
            let mut pixels = vec![0xFFu8; total_bytes];
            let set_rect = |buf: &mut [u8], x0: usize, y0: usize, x1: usize, y1: usize, g: u8| {
                for y in y0.min(h)..y1.min(h) {
                    let row_off = y * w;
                    for x in x0.min(w)..x1.min(w) {
                        buf[row_off + x] = g;
                    }
                }
            };
            set_rect(&mut pixels, margin_x, margin_y, inner_right, margin_y + border_t, 0x20);
            set_rect(&mut pixels, margin_x, inner_bottom.saturating_sub(border_t), inner_right, inner_bottom, 0x20);
            set_rect(&mut pixels, margin_x, margin_y, margin_x + border_t, inner_bottom, 0x20);
            set_rect(&mut pixels, inner_right.saturating_sub(border_t), margin_y, inner_right, inner_bottom, 0x20);

            let bx0 = margin_x + border_t * 4;
            let bx1 = inner_right.saturating_sub(border_t * 4);
            set_rect(&mut pixels, bx0, banner_top, bx1, banner_bot, 0x30);
            let span = bx1.saturating_sub(bx0);
            let cell = span / 6;
            let gap = (cell / 10).max(6);
            for i in 0..6 {
                let x0 = bx0 + i * cell;
                let x1 = (x0 + cell).saturating_sub(gap);
                set_rect(&mut pixels, x0, bars_top, x1, bars_bot, (i * 40) as u8);
            }
            pixels
        }
    }
}

/// Registers a saved AirPrint printer as a native RenkuOS printer spool directory
/// (watched live by `print_server`) using `/bin/addattr` on Haiku.
pub fn register_haiku_printer_folder(
    printers_root: &Path,
    printer: &SavedPrinter,
) -> Result<PathBuf, String> {
    if let Ok(meta) = std::fs::symlink_metadata(printers_root)
        && meta.file_type().is_symlink()
    {
        return Err("refusing to register printer in symlinked printers root".into());
    }
    let folder_name = sanitize_spool_folder_name(&printer.name);
    let dir = printers_root.join(&folder_name);
    if let Ok(meta) = std::fs::symlink_metadata(&dir)
        && meta.file_type().is_symlink()
    {
        return Err("refusing to write printer attributes to a symlink".into());
    }
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("failed creating printer spool directory: {e}"))?;

    let color = printer
        .capabilities
        .as_ref()
        .map(|c| c.color_modes.contains(&ColorMode::Color))
        .unwrap_or(true);
    let duplex_str = match printer
        .capabilities
        .as_ref()
        .map(|c| c.default_duplex)
        .unwrap_or(DuplexMode::OneSided)
    {
        DuplexMode::OneSided => "one_sided",
        DuplexMode::TwoSidedLongEdge => "two_sided_long_edge",
        DuplexMode::TwoSidedShortEdge => "two_sided_short_edge",
    };
    let dpi = choose_default_dpi(printer);
    let media = sanitize_attr_value(
        printer
            .capabilities
            .as_ref()
            .and_then(|c| c.default_media.as_deref())
            .unwrap_or("iso_a4_210x297mm"),
    );

    let addattr = Path::new("/bin/addattr");
    if addattr.exists() {
        let dir_str = dir
            .to_str()
            .ok_or_else(|| "non-UTF8 printer folder path".to_string())?;
        let model = sanitize_attr_value(&printer.model);
        let ipp_uri = sanitize_attr_value(&printer.target.ipp_uri());
        let ip_str = printer.target.ip.to_string();
        let host = sanitize_attr_value(&printer.target.host_header);
        let path = sanitize_attr_value(&printer.target.resource_path);

        // Haiku BNodeInfo::GetType() requires B_MIME_STRING_TYPE ("mime"), not plain string!
        run_addattr(addattr, "mime", "BEOS:TYPE", "application/x-vnd.Be.printer", dir_str)?;

        // Keep "transport" empty (matching Haiku's built-in Preview printer) so
        // print_server invokes our add-ons/Print/AirPrint driver directly without
        // requiring a separate Print/transport add-on.
        let str_attrs: [(&str, &str); 11] = [
            ("Driver Name", "AirPrint"),
            ("Printer Name", &folder_name),
            ("Comments", &model),
            ("transport", ""),
            ("transport_address", &ipp_uri),
            ("connection", "Network"),
            ("be:airprint_ip", &ip_str),
            ("be:airprint_host", &host),
            ("be:airprint_path", &path),
            ("be:airprint_media", &media),
            ("be:airprint_duplex", duplex_str),
        ];
        for (k, v) in str_attrs {
            run_addattr(addattr, "string", k, v, dir_str)?;
        }
        if let Some(inst) = &printer.target.instance_name {
            let clean_inst = sanitize_attr_value(inst);
            run_addattr(addattr, "string", "be:airprint_instance", &clean_inst, dir_str)?;
        }
        if let Some(uuid) = &printer.target.uuid {
            let clean_uuid = sanitize_attr_value(uuid);
            run_addattr(addattr, "string", "be:airprint_uuid", &clean_uuid, dir_str)?;
        }
        run_addattr(
            addattr,
            "int32",
            "be:airprint_port",
            &printer.target.port.to_string(),
            dir_str,
        )?;
        run_addattr(addattr, "int32", "be:airprint_dpi", &dpi.to_string(), dir_str)?;
        run_addattr(
            addattr,
            "bool",
            "be:airprint_tls",
            if printer.target.use_tls { "1" } else { "0" },
            dir_str,
        )?;
        run_addattr(
            addattr,
            "bool",
            "be:airprint_color",
            if color { "1" } else { "0" },
            dir_str,
        )?;
        // Writing state = "free" last signals print_server's FolderWatcher to register the printer.
        run_addattr(addattr, "string", "state", "free", dir_str)?;
        log_info(
            "spool",
            &format!(
                "registered Haiku printer folder '{}' (dpi={dpi}, color={color}, duplex={duplex_str})",
                dir.display()
            ),
        );
    }

    Ok(dir)
}

/// Removes the native RenkuOS spool directory when a user deletes an AirPrint printer.
pub fn unregister_haiku_printer_folder(printers_root: &Path, printer_name: &str) -> Result<(), String> {
    let folder_name = sanitize_spool_folder_name(printer_name);
    let dir = printers_root.join(&folder_name);
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            log_error("spool", &format!("refusing to remove symlinked printer folder {}", dir.display()));
            Err("refusing to remove symlinked printer folder".into())
        }
        Ok(meta) if meta.is_dir() => {
            std::fs::remove_dir_all(&dir)
                .map_err(|e| format!("failed removing printer spool directory: {e}"))?;
            log_info("spool", &format!("removed Haiku printer folder '{}'", dir.display()));
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("failed inspecting printer spool directory: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugifies_and_sanitizes_printer_names_safely() {
        assert_eq!(slugify_printer_id("HP OfficeJet Pro 9010"), "hp-officejet-pro-9010");
        assert_eq!(slugify_printer_id("../etc/passwd"), "etc-passwd");
        assert_eq!(slugify_printer_id("-leading-dash"), "leading-dash");
        assert_eq!(slugify_printer_id("!!!"), "airprint-printer");
        assert_eq!(sanitize_spool_folder_name("..Bad/Name:1\n"), "BadName1");
        assert_eq!(sanitize_spool_folder_name("-f /etc/passwd"), "f etcpasswd");
        let (l1, l2) = format_fingerprint_lines(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        );
        assert_eq!(l1, "01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF");
        assert_eq!(l2, "01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF");
        let args = build_addattr_args("mime", "BEOS:TYPE", "-f", "/tmp/x");
        assert_eq!(args[0], "-P");
        assert_eq!(args[3], "--");
    }

    #[test]
    fn unregister_removes_created_printer_folder() {
        let root = std::env::temp_dir().join(format!("renku-spool-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("Office HP");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(dir.exists());
        unregister_haiku_printer_folder(&root, "Office HP").expect("unregister");
        assert!(!dir.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn computes_full_media_test_page_dimensions_and_renders_valid_buffer() {
        let printer = SavedPrinter {
            id: "hp".into(),
            name: "HP".into(),
            model: "HP DeskJet".into(),
            target: renku_airprintd::ipc::PrinterTarget {
                ip: std::net::Ipv4Addr::new(192, 168, 86, 38),
                port: 631,
                host_header: "hp.local".into(),
                resource_path: "/ipp/print".into(),
                use_tls: true,
                instance_name: None,
                uuid: None,
            },
            capabilities: None,
        };
        let (w, h) = test_page_dimensions_px(&printer, 300);
        assert_eq!((w, h), (2480, 3508)); // exact A4 at 300 DPI
        let rgb = render_test_page(320, 440, ColorMode::Color);
        assert_eq!(rgb.len(), 320 * 440 * 3);
        let gray = render_test_page(320, 440, ColorMode::Monochrome);
        assert_eq!(gray.len(), 320 * 440);
        // Zero and oversized inputs are safely clamped without panicking or OOM
        assert_eq!(render_test_page(0, 0, ColorMode::Monochrome).len(), 1);
    }
}
