// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use renku_ipp::model::{ColorMode, PrinterCapabilities, Resolution};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectedFormat {
    Urf,
    PwgRaster,
    Pdf,
    Jpeg,
}

impl SelectedFormat {
    pub fn mime_type(self) -> &'static str {
        match self {
            SelectedFormat::Urf => "image/urf",
            SelectedFormat::PwgRaster => "image/pwg-raster",
            SelectedFormat::Pdf => "application/pdf",
            SelectedFormat::Jpeg => "image/jpeg",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NegotiatedProfile {
    pub format: SelectedFormat,
    pub dpi: u32,
    pub color_mode: ColorMode,
}

fn pick_closest_dpi(supported: &[Resolution], preferred: u32) -> u32 {
    if supported.is_empty() {
        return preferred.clamp(150, 600);
    }
    supported
        .iter()
        .map(|r| r.x_dpi.max(72) as u32)
        .min_by_key(|&d| d.abs_diff(preferred))
        .unwrap_or(300)
}

fn urf_resolutions(urf: &[String]) -> Vec<Resolution> {
    let mut out = Vec::new();
    for tok in urf {
        if let Some(rest) = tok.strip_prefix("RS") {
            for part in rest.split('-') {
                if let Ok(dpi) = part.parse::<i32>()
                    && (72..=2400).contains(&dpi)
                {
                    out.push(Resolution {
                        x_dpi: dpi,
                        y_dpi: dpi,
                    });
                }
            }
        }
    }
    out
}

pub fn negotiate_profile(
    caps: &PrinterCapabilities,
    preferred_dpi: u32,
    preferred_color: ColorMode,
) -> Result<NegotiatedProfile, String> {
    let has_fmt = |mime: &str| {
        caps.document_formats
            .iter()
            .any(|f| f.eq_ignore_ascii_case(mime))
    };

    let format = if has_fmt("image/urf") {
        SelectedFormat::Urf
    } else if has_fmt("image/pwg-raster") {
        SelectedFormat::PwgRaster
    } else if has_fmt("application/pdf") {
        SelectedFormat::Pdf
    } else if has_fmt("image/jpeg") {
        SelectedFormat::Jpeg
    } else {
        return Err("printer advertises no supported AirPrint/IPP Everywhere document format".into());
    };

    let color_mode = if preferred_color == ColorMode::Color
        && caps.color_modes.contains(&ColorMode::Color)
    {
        if format == SelectedFormat::Urf
            && !caps.urf_supported.is_empty()
            && !caps
                .urf_supported
                .iter()
                .any(|u| u.eq_ignore_ascii_case("SRGB24"))
        {
            ColorMode::Monochrome
        } else {
            ColorMode::Color
        }
    } else {
        ColorMode::Monochrome
    };

    let dpi = match format {
        SelectedFormat::Urf => {
            let urf_res = urf_resolutions(&caps.urf_supported);
            let pool = if urf_res.is_empty() {
                &caps.resolutions
            } else {
                &urf_res
            };
            pick_closest_dpi(pool, preferred_dpi)
        }
        SelectedFormat::PwgRaster => {
            let pool = if caps.pwg_resolutions.is_empty() {
                &caps.resolutions
            } else {
                &caps.pwg_resolutions
            };
            pick_closest_dpi(pool, preferred_dpi)
        }
        SelectedFormat::Pdf | SelectedFormat::Jpeg => {
            pick_closest_dpi(&caps.resolutions, preferred_dpi)
        }
    };

    Ok(NegotiatedProfile {
        format,
        dpi,
        color_mode,
    })
}
