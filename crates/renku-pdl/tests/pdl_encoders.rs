// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use renku_ipp::model::{ColorMode, DuplexMode, PrinterCapabilities, Resolution};
use renku_pdl::PageSpec;
use renku_pdl::negotiate::{SelectedFormat, negotiate_profile};
use renku_pdl::packbits::encode_scanline;
use renku_pdl::pdf::{encode_jpeg_page, encode_pdf_document};
use renku_pdl::pwg::{PWG_PAGE_HEADER_BYTES, PWG_SYNC, PwgRasterEncoder, decode_pwg_pages};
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

    // Verify Apple URF page header matches CUPS rastertopwg:
    // page 1: bpp=24, cs=1 (sRGB), duplex=3 (TwoSidedLongEdge)
    assert_eq!(bytes[12], 24);
    assert_eq!(bytes[13], 1);
    assert_eq!(bytes[14], 3);

    // Ensure standard PackBits without 0x80 white-EOL (compatible with HP DeskJet firmware)
    let p1_stream = &bytes[12 + 32..];
    // First 10 lines (y=0..10) of synthetic_rgb_page are pure white: repeat-line 9 (=10 lines) + 0x7F (128 white px), NOT 0x80
    assert_eq!(p1_stream[0], 9);
    assert_eq!(p1_stream[1], 0x7F);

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

    // Verify exact PWG 5102.4 Table 5 offsets (424..451 zeroed reserved floats,
    // cupsInteger[0..15] starting at 452).
    let hdr = &bytes[4..4 + PWG_PAGE_HEADER_BYTES];
    assert!(
        hdr[424..452].iter().all(|&b| b == 0),
        "PWG bytes 424..451 must be zeroed reserved block"
    );
    assert_eq!(u32::from_be_bytes([hdr[452], hdr[453], hdr[454], hdr[455]]), 0); // TotalPageCount
    assert_eq!(u32::from_be_bytes([hdr[456], hdr[457], hdr[458], hdr[459]]), 1); // CrossFeedTransform
    assert_eq!(u32::from_be_bytes([hdr[460], hdr[461], hdr[462], hdr[463]]), 1); // FeedTransform
    assert_eq!(
        u32::from_be_bytes([hdr[480], hdr[481], hdr[482], hdr[483]]),
        0x00FF_FFFF
    ); // AlternatePrimary
    assert_eq!(u32::from_be_bytes([hdr[484], hdr[485], hdr[486], hdr[487]]), 4); // PrintQuality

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

#[test]
fn packbits_scanline_encoding_is_linear_and_decoders_reject_oom_headers() {
    // 600 DPI A4 width = 4960 pixels with alternating RGB literals (worst-case for naive O(W^2))
    let width = 4960usize;
    let mut row = Vec::with_capacity(width * 3);
    for x in 0..width {
        row.push((x & 0xFF) as u8);
        row.push(((x * 3) & 0xFF) as u8);
        row.push(((x * 7) & 0xFF) as u8);
    }
    let start = std::time::Instant::now();
    let mut out = Vec::new();
    for _ in 0..20 {
        out.clear();
        encode_scanline(&row, 3, true, &mut out);
    }
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "O(W) scanline encoding took too long: {:?}",
        start.elapsed()
    );

    // Reject absurd URF page_count without allocating gigabytes
    let mut bad_urf = Vec::new();
    bad_urf.extend_from_slice(URF_MAGIC);
    bad_urf.extend_from_slice(&0xFFFF_FFFFu32.to_be_bytes());
    assert!(decode_urf_pages(&bad_urf).is_err());

    // Reject absurd PWG page dimensions without allocating gigabytes
    let mut bad_pwg = Vec::from(&PWG_SYNC[..]);
    let mut hdr = [0u8; PWG_PAGE_HEADER_BYTES];
    hdr[372..376].copy_from_slice(&99_999u32.to_be_bytes());
    hdr[376..380].copy_from_slice(&99_999u32.to_be_bytes());
    hdr[388..392].copy_from_slice(&24u32.to_be_bytes());
    bad_pwg.extend_from_slice(&hdr);
    assert!(decode_pwg_pages(&bad_pwg).is_err());

    // Reject truncated JPEG pixel buffer
    let spec = PageSpec {
        width_px: 100,
        height_px: 100,
        dpi: 300,
        color_mode: ColorMode::Color,
        duplex: DuplexMode::OneSided,
    };
    assert!(encode_jpeg_page(spec, &[0u8; 10], 90).is_err());
}

use std::time::Duration;
