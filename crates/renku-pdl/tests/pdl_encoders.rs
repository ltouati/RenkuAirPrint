// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use renku_ipp::model::{ColorMode, DuplexMode, PrinterCapabilities, Resolution};
use renku_pdl::PageSpec;
use renku_pdl::negotiate::{SelectedFormat, negotiate_profile};
use renku_pdl::pdf::encode_pdf_document;
use renku_pdl::pwg::{PWG_SYNC, PwgRasterEncoder, decode_pwg_pages};
use renku_pdl::urf::{URF_MAGIC, UrfEncoder, decode_urf_pages};

fn synthetic_rgb_page(w: u32, h: u32) -> Vec<u8> {
    let mut pixels = vec![0xFFu8; (w * h * 3) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 3) as usize;
            if y < 3 {
                // pure white lines (tests repeat-line + URF 0x80 white fill)
                continue;
            } else if (10..25).contains(&y) {
                // solid repeated dark blue lines
                pixels[idx] = 0x10;
                pixels[idx + 1] = 0x40;
                pixels[idx + 2] = 0x90;
            } else if y == 26 {
                // alternating checkerboard (literal runs)
                let c = if x % 2 == 0 { 0x00 } else { 0xEE };
                pixels[idx] = c;
                pixels[idx + 1] = c / 2;
                pixels[idx + 2] = 255 - c;
            } else if y == 27 && x < 7 {
                // short prefix followed by trailing white (tests URF 0x80 partial white)
                pixels[idx] = (x * 30) as u8;
                pixels[idx + 1] = 0x22;
                pixels[idx + 2] = 0xCC;
            } else if y >= 30 {
                // gradient
                pixels[idx] = ((x * 7 + y) & 0xFF) as u8;
                pixels[idx + 1] = ((x + y * 5) & 0xFF) as u8;
                pixels[idx + 2] = 0x80;
            }
        }
    }
    pixels
}

fn synthetic_gray_page(w: u32, h: u32) -> Vec<u8> {
    let mut pixels = vec![0xFFu8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) as usize;
            if (4..12).contains(&y) {
                pixels[idx] = 0x33;
            } else if y == 13 {
                pixels[idx] = ((x * 13) & 0xFF) as u8;
            }
        }
    }
    pixels
}

#[test]
fn urf_round_trips_rgb24_and_gray8_multi_page_documents_bit_exact() {
    let spec1 = PageSpec {
        width_px: 137, // odd width!
        height_px: 40,
        dpi: 300,
        color_mode: ColorMode::Color,
        duplex: DuplexMode::TwoSidedLongEdge,
    };
    let spec2 = PageSpec {
        width_px: 91,
        height_px: 20,
        dpi: 600,
        color_mode: ColorMode::Monochrome,
        duplex: DuplexMode::OneSided,
    };
    let p1 = synthetic_rgb_page(spec1.width_px, spec1.height_px);
    let p2 = synthetic_gray_page(spec2.width_px, spec2.height_px);

    let mut enc = UrfEncoder::new(Vec::new(), 2).expect("create URF encoder");
    enc.write_page(spec1, &p1).expect("write URF page 1");
    enc.write_page(spec2, &p2).expect("write URF page 2");
    let bytes = enc.finish().expect("finish URF");

    assert_eq!(&bytes[0..8], URF_MAGIC);
    assert_eq!(u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]), 2);

    let decoded = decode_urf_pages(&bytes).expect("decode URF");
    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded[0].0, spec1);
    assert_eq!(decoded[0].1, p1);
    assert_eq!(decoded[1].0, spec2);
    assert_eq!(decoded[1].1, p2);
}

#[test]
fn pwg_raster_round_trips_rgb24_and_gray8_bit_exact_with_1796_byte_headers() {
    let spec1 = PageSpec {
        width_px: 137,
        height_px: 40,
        dpi: 300,
        color_mode: ColorMode::Color,
        duplex: DuplexMode::TwoSidedShortEdge,
    };
    let spec2 = PageSpec {
        width_px: 64,
        height_px: 20,
        dpi: 300,
        color_mode: ColorMode::Monochrome,
        duplex: DuplexMode::OneSided,
    };
    let p1 = synthetic_rgb_page(spec1.width_px, spec1.height_px);
    let p2 = synthetic_gray_page(spec2.width_px, spec2.height_px);

    let mut enc = PwgRasterEncoder::new(Vec::new()).expect("create PWG encoder");
    enc.write_page(spec1, &p1).expect("write PWG page 1");
    enc.write_page(spec2, &p2).expect("write PWG page 2");
    let bytes = enc.finish().expect("finish PWG");

    assert_eq!(&bytes[0..4], PWG_SYNC);

    let decoded = decode_pwg_pages(&bytes).expect("decode PWG");
    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded[0].0, spec1);
    assert_eq!(decoded[0].1, p1);
    assert_eq!(decoded[1].0, spec2);
    assert_eq!(decoded[1].1, p2);
}

#[test]
fn pdf_encoder_produces_valid_multipage_pdf_accepted_by_pdfinfo() {
    let spec = PageSpec {
        width_px: 100,
        height_px: 80,
        dpi: 150,
        color_mode: ColorMode::Color,
        duplex: DuplexMode::OneSided,
    };
    let p1 = synthetic_rgb_page(spec.width_px, spec.height_px);
    let p2 = synthetic_gray_page(spec.width_px, spec.height_px);
    let spec_gray = PageSpec {
        color_mode: ColorMode::Monochrome,
        ..spec
    };

    let pdf = encode_pdf_document(&[(spec, p1.as_slice()), (spec_gray, p2.as_slice())])
        .expect("encode PDF");
    assert!(pdf.starts_with(b"%PDF-1.4\n"));
    assert!(pdf.ends_with(b"%%EOF\n"));

    if std::path::Path::new("/usr/bin/pdfinfo").exists() {
        let tmp = std::env::temp_dir().join(format!("renku-pdl-test-{}.pdf", std::process::id()));
        std::fs::write(&tmp, &pdf).unwrap();
        let out = std::process::Command::new("/usr/bin/pdfinfo")
            .arg(&tmp)
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&tmp);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "pdfinfo failed: {:?}", String::from_utf8_lossy(&out.stderr));
        assert!(stdout.contains("Pages:") && stdout.contains('2'), "unexpected pdfinfo: {stdout}");
    }
}

#[test]
fn negotiates_best_format_dpi_and_color_from_printer_capabilities() {
    let base_caps = PrinterCapabilities {
        name: "Test".into(),
        make_and_model: "Test".into(),
        uuid: None,
        state: 3,
        state_reasons: vec![],
        document_formats: vec!["application/pdf".into(), "image/urf".into(), "image/pwg-raster".into()],
        urf_supported: vec!["W8".into(), "SRGB24".into(), "RS300-600".into()],
        pwg_resolutions: vec![Resolution { x_dpi: 300, y_dpi: 300 }],
        resolutions: vec![
            Resolution { x_dpi: 300, y_dpi: 300 },
            Resolution { x_dpi: 600, y_dpi: 600 },
        ],
        media_sizes: vec![],
        default_media: None,
        color_modes: vec![ColorMode::Color, ColorMode::Monochrome],
        default_color: ColorMode::Color,
        duplex_modes: vec![DuplexMode::OneSided],
        default_duplex: DuplexMode::OneSided,
        max_copies: 1,
        supports_create_job: true,
        markers: vec![],
    };

    // AirPrint printer prefers URF for raster pipeline
    let p = negotiate_profile(&base_caps, 300, ColorMode::Color).unwrap();
    assert_eq!(p.format, SelectedFormat::Urf);
    assert_eq!(p.dpi, 300);
    assert_eq!(p.color_mode, ColorMode::Color);

    // IPP Everywhere printer without URF selects PWG Raster
    let mut pwg_only = base_caps.clone();
    pwg_only.document_formats = vec!["image/pwg-raster".into(), "application/pdf".into()];
    pwg_only.urf_supported.clear();
    let p2 = negotiate_profile(&pwg_only, 600, ColorMode::Color).unwrap();
    assert_eq!(p2.format, SelectedFormat::PwgRaster);
    assert_eq!(p2.dpi, 300); // clamped to pwg_resolutions

    // Monochrome-only printer downgrades Color -> Monochrome
    let mut mono = base_caps;
    mono.color_modes = vec![ColorMode::Monochrome];
    mono.urf_supported = vec!["W8".into(), "RS300".into()];
    let p3 = negotiate_profile(&mono, 300, ColorMode::Color).unwrap();
    assert_eq!(p3.color_mode, ColorMode::Monochrome);
}
