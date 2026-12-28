// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::PageSpec;
use flate2::Compression;
use flate2::write::ZlibEncoder;
use jpeg_encoder::{ColorType, Encoder as JpegEncoder};
use renku_ipp::model::ColorMode;
use std::io::Write;

/// Encode a single raster page to JPEG (`image/jpeg`) for photo-only printers.
pub fn encode_jpeg_page(spec: PageSpec, pixels: &[u8], quality: u8) -> Result<Vec<u8>, String> {
    if spec.width_px == 0 || spec.height_px == 0 {
        return Err("JPEG dimensions must be non-zero".into());
    }
    let expected = spec
        .bytes_per_line()?
        .checked_mul(spec.height_px as usize)
        .ok_or_else(|| "JPEG pixel buffer size overflow".to_string())?;
    if pixels.len() != expected {
        return Err(format!(
            "JPEG pixel buffer size mismatch: expected {expected}, got {}",
            pixels.len()
        ));
    }
    let w = u16::try_from(spec.width_px).map_err(|_| "JPEG width exceeds u16::MAX".to_string())?;
    let h = u16::try_from(spec.height_px).map_err(|_| "JPEG height exceeds u16::MAX".to_string())?;
    let color = match spec.color_mode {
        ColorMode::Monochrome => ColorType::Luma,
        ColorMode::Color => ColorType::Rgb,
    };
    let mut out = Vec::new();
    let enc = JpegEncoder::new(&mut out, quality.clamp(50, 100));
    enc.encode(pixels, w, h, color)
        .map_err(|e| format!("JPEG encode failed: {e}"))?;
    Ok(out)
}

/// Encode 1 or more raster pages into a valid PDF 1.4 (`application/pdf`) document
/// with FlateDecode image XObjects and exact xref table offsets.
pub fn encode_pdf_document(pages: &[(PageSpec, &[u8])]) -> Result<Vec<u8>, String> {
    if pages.is_empty() {
        return Err("PDF requires at least one page".into());
    }

    // Object numbering:
    // 1: Catalog
    // 2: Pages
    // For page index i (0..N):
    //   page_obj    = 3 + i*3
    //   content_obj = 4 + i*3
    //   image_obj   = 5 + i*3
    let total_objs = 2 + pages.len() * 3;
    let mut out = Vec::with_capacity(4096);
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    let mut offsets: Vec<usize> = vec![0; total_objs + 1];

    // 1: Catalog
    offsets[1] = out.len();
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // 2: Pages
    offsets[2] = out.len();
    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", 3 + i * 3))
        .collect();
    let pages_dict = format!(
        "2 0 obj\n<< /Type /Pages /Kids [{}] /Count {} >>\nendobj\n",
        kids.join(" "),
        pages.len()
    );
    out.extend_from_slice(pages_dict.as_bytes());

    for (i, (spec, pixels)) in pages.iter().enumerate() {
        if spec.width_px == 0 || spec.height_px == 0 {
            return Err("PDF page dimensions must be non-zero".into());
        }
        let expected = spec
            .bytes_per_line()?
            .checked_mul(spec.height_px as usize)
            .ok_or_else(|| "PDF pixel buffer size overflow".to_string())?;
        if pixels.len() != expected {
            return Err("PDF page pixel buffer size mismatch".into());
        }
        let dpi = f64::from(spec.dpi.max(72));
        let w_pt = f64::from(spec.width_px) * 72.0 / dpi;
        let h_pt = f64::from(spec.height_px) * 72.0 / dpi;

        let page_id = 3 + i * 3;
        let content_id = 4 + i * 3;
        let img_id = 5 + i * 3;

        // Page object
        offsets[page_id] = out.len();
        let page_obj = format!(
            "{page_id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w_pt:.2} {h_pt:.2}] /Resources << /XObject << /Im0 {img_id} 0 R >> >> /Contents {content_id} 0 R >>\nendobj\n"
        );
        out.extend_from_slice(page_obj.as_bytes());

        // Content stream
        let content_stream = format!("q\n{w_pt:.2} 0 0 {h_pt:.2} 0 0 cm\n/Im0 Do\nQ\n");
        offsets[content_id] = out.len();
        let content_hdr = format!(
            "{content_id} 0 obj\n<< /Length {} >>\nstream\n",
            content_stream.len()
        );
        out.extend_from_slice(content_hdr.as_bytes());
        out.extend_from_slice(content_stream.as_bytes());
        out.extend_from_slice(b"endstream\nendobj\n");

        // Compressed Image XObject
        let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
        z.write_all(pixels)
            .map_err(|e| format!("PDF Flate compression error: {e}"))?;
        let compressed = z
            .finish()
            .map_err(|e| format!("PDF Flate finish error: {e}"))?;

        let color_space = match spec.color_mode {
            ColorMode::Monochrome => "/DeviceGray",
            ColorMode::Color => "/DeviceRGB",
        };
        offsets[img_id] = out.len();
        let img_hdr = format!(
            "{img_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace {color_space} /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
            spec.width_px,
            spec.height_px,
            compressed.len()
        );
        out.extend_from_slice(img_hdr.as_bytes());
        out.extend_from_slice(&compressed);
        out.extend_from_slice(b"\nendstream\nendobj\n");
    }

    let xref_offset = out.len();
    let xref_hdr = format!("xref\n0 {}\n0000000000 65535 f \n", total_objs + 1);
    out.extend_from_slice(xref_hdr.as_bytes());
    for off in offsets.iter().skip(1) {
        let line = format!("{off:010} 00000 n \n");
        out.extend_from_slice(line.as_bytes());
    }
    let trailer = format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
        total_objs + 1
    );
    out.extend_from_slice(trailer.as_bytes());
    Ok(out)
}
