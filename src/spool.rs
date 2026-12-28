// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use renku_airprintd::ipc::SavedPrinter;
use renku_ipp::model::ColorMode;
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
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "airprint-printer".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Sanitizes a printer folder name for `B_USER_PRINTERS_DIRECTORY`.
pub fn sanitize_spool_folder_name(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\' && *c != ':')
        .take(64)
        .collect();
    let trimmed = clean.trim().trim_start_matches('.');
    if trimmed.is_empty() {
        "AirPrint Printer".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Formats a 64-hex SHA-256 fingerprint as grouped colon pairs (`AA:BB:CC:...`)
/// for clean visual verification in TOFU prompts.
pub fn format_fingerprint_preview(sha256_hex: &str) -> String {
    let upper: String = sha256_hex
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(16)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let bytes = upper.as_bytes();
    let mut parts = Vec::new();
    for chunk in bytes.chunks(2) {
        if let Ok(s) = std::str::from_utf8(chunk) {
            parts.push(s);
        }
    }
    if parts.is_empty() {
        "Unknown".into()
    } else {
        format!("{}...", parts.join(":"))
    }
}

/// Default Haiku/RenkuOS `B_USER_PRINTERS_DIRECTORY`.
pub fn haiku_printers_dir() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join("config/settings/printers");
    }
    PathBuf::from("/boot/home/config/settings/printers")
}

/// Registers a saved AirPrint printer as a native RenkuOS printer spool directory
/// (watched live by `print_server`) using `addattr` on Haiku.
pub fn register_haiku_printer_folder(
    printers_root: &Path,
    printer: &SavedPrinter,
) -> Result<PathBuf, String> {
    let folder_name = sanitize_spool_folder_name(&printer.name);
    let dir = printers_root.join(&folder_name);
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("failed creating printer spool directory: {e}"))?;

    let color = printer
        .capabilities
        .as_ref()
        .map(|c| c.color_modes.contains(&ColorMode::Color))
        .unwrap_or(true);
    let dpi = printer
        .capabilities
        .as_ref()
        .and_then(|c| c.resolutions.first().map(|r| r.x_dpi))
        .unwrap_or(300);
    let media = printer
        .capabilities
        .as_ref()
        .and_then(|c| c.default_media.clone())
        .unwrap_or_else(|| "iso_a4_210x297mm".into());

    let addattr = Path::new("/bin/addattr");
    if addattr.exists() {
        let dir_str = dir
            .to_str()
            .ok_or_else(|| "non-UTF8 printer folder path".to_string())?;
        let str_attrs: [(&str, &str); 11] = [
            ("BEOS:TYPE", "application/x-vnd.Be.printer"),
            ("Driver Name", "AirPrint"),
            ("Printer Name", &folder_name),
            ("Comments", &printer.model),
            ("transport", ""),
            ("transport_address", &printer.target.ipp_uri()),
            ("connection", "Network"),
            ("be:airprint_ip", &printer.target.ip.to_string()),
            ("be:airprint_host", &printer.target.host_header),
            ("be:airprint_path", &printer.target.resource_path),
            ("be:airprint_media", &media),
        ];
        for (k, v) in str_attrs {
            let _ = Command::new(addattr)
                .args(["-t", "string", k, v, dir_str])
                .status();
        }
        if let Some(inst) = &printer.target.instance_name {
            let _ = Command::new(addattr)
                .args(["-t", "string", "be:airprint_instance", inst, dir_str])
                .status();
        }
        if let Some(uuid) = &printer.target.uuid {
            let _ = Command::new(addattr)
                .args(["-t", "string", "be:airprint_uuid", uuid, dir_str])
                .status();
        }
        let _ = Command::new(addattr)
            .args([
                "-t",
                "int32",
                "be:airprint_port",
                &printer.target.port.to_string(),
                dir_str,
            ])
            .status();
        let _ = Command::new(addattr)
            .args(["-t", "int32", "be:airprint_dpi", &dpi.to_string(), dir_str])
            .status();
        let _ = Command::new(addattr)
            .args([
                "-t",
                "bool",
                "be:airprint_tls",
                if printer.target.use_tls { "1" } else { "0" },
                dir_str,
            ])
            .status();
        let _ = Command::new(addattr)
            .args([
                "-t",
                "bool",
                "be:airprint_color",
                if color { "1" } else { "0" },
                dir_str,
            ])
            .status();
        // Writing state = "free" last signals print_server's FolderWatcher to register the printer
        let _ = Command::new(addattr)
            .args(["-t", "string", "state", "free", dir_str])
            .status();
    }

    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugifies_and_sanitizes_printer_names_safely() {
        assert_eq!(slugify_printer_id("HP OfficeJet Pro 9010"), "hp-officejet-pro-9010");
        assert_eq!(slugify_printer_id("../etc/passwd"), "etc-passwd");
        assert_eq!(slugify_printer_id("!!!"), "airprint-printer");
        assert_eq!(sanitize_spool_folder_name("..Bad/Name:1\n"), "BadName1");
        assert_eq!(
            format_fingerprint_preview("a1b2c3d4e5f607089999"),
            "A1:B2:C3:D4:E5:F6:07:08..."
        );
    }
}
