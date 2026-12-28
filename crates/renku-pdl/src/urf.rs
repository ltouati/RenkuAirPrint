// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::{
    MAX_DECODE_HEIGHT_PX, MAX_DECODE_PAGES, MAX_DECODE_WIDTH_PX, PageSpec,
};
use crate::packbits::{decode_compressed_raster_lines, write_compressed_raster_lines};
use renku_ipp::model::{ColorMode, DuplexMode};
use std::io::Write;

pub const URF_MAGIC: &[u8; 8] = b"UNIRAST\0";
pub const URF_PAGE_HEADER_BYTES: usize = 32;

pub struct UrfEncoder<W: Write> {
    writer: W,
    expected_pages: u32,
    written_pages: u32,
}

impl<W: Write> UrfEncoder<W> {
    pub fn new(mut writer: W, page_count: u32) -> Result<Self, String> {
        if page_count == 0 {
            return Err("URF page_count must be >= 1".into());
        }
        writer
            .write_all(URF_MAGIC)
            .map_err(|e| format!("failed writing URF magic: {e}"))?;
        writer
            .write_all(&page_count.to_be_bytes())
            .map_err(|e| format!("failed writing URF page count: {e}"))?;
        Ok(Self {
            writer,
            expected_pages: page_count,
            written_pages: 0,
        })
    }

    pub fn write_page(&mut self, spec: PageSpec, pixels: &[u8]) -> Result<(), String> {
        if self.written_pages >= self.expected_pages {
            return Err("exceeded declared URF page_count".into());
        }
        let (bpp_bits, colorspace): (u8, u8) = match spec.color_mode {
            ColorMode::Monochrome => (8, 0), // W8 sGray
            ColorMode::Color => (24, 1),     // SRGB24
        };
        // Apple URF (UNIRAST) duplex values verified against CUPS rastertopwg:
        //   1 = no duplex (one-sided), 2 = short-edge, 3 = long-edge.
        let duplex: u8 = match spec.duplex {
            DuplexMode::OneSided => 1,
            DuplexMode::TwoSidedShortEdge => 2,
            DuplexMode::TwoSidedLongEdge => 3,
        };
        let mut hdr = [0u8; URF_PAGE_HEADER_BYTES];
        hdr[0] = bpp_bits;
        hdr[1] = colorspace;
        hdr[2] = duplex;
        hdr[3] = 4; // Normal print quality
        hdr[12..16].copy_from_slice(&spec.width_px.to_be_bytes());
        hdr[16..20].copy_from_slice(&spec.height_px.to_be_bytes());
        hdr[20..24].copy_from_slice(&spec.dpi.to_be_bytes());

        self.writer
            .write_all(&hdr)
            .map_err(|e| format!("failed writing URF page header: {e}"))?;
        // Use standard PackBits without 0x80 white-EOL (matching CUPS rastertopwg),
        // since HP DeskJet/OfficeJet AirPrint firmware rejects or drops 0x80 opcodes.
        write_compressed_raster_lines(
            &mut self.writer,
            pixels,
            spec.width_px as usize,
            spec.height_px as usize,
            spec.bytes_per_pixel(),
            false,
        )?;
        self.written_pages += 1;
        Ok(())
    }

    pub fn finish(mut self) -> Result<W, String> {
        if self.written_pages != self.expected_pages {
            return Err(format!(
                "URF page count mismatch: declared {}, wrote {}",
                self.expected_pages, self.written_pages
            ));
        }
        self.writer
            .flush()
            .map_err(|e| format!("failed flushing URF output: {e}"))?;
        Ok(self.writer)
    }
}

pub fn decode_urf_pages(data: &[u8]) -> Result<Vec<(PageSpec, Vec<u8>)>, String> {
    if data.len() < 12 || &data[0..8] != URF_MAGIC {
        return Err("invalid URF magic header".into());
    }
    let page_count = u32::from_be_bytes([data[8], data[9], data[10], data[11]]) as usize;
    if page_count == 0 || page_count > MAX_DECODE_PAGES {
        return Err(format!("invalid URF page_count: {page_count}"));
    }
    let mut pos = 12usize;
    let mut pages = Vec::with_capacity(page_count.min(64));

    for _ in 0..page_count {
        if pos + URF_PAGE_HEADER_BYTES > data.len() {
            return Err("truncated URF page header".into());
        }
        let hdr = &data[pos..pos + URF_PAGE_HEADER_BYTES];
        pos += URF_PAGE_HEADER_BYTES;
        let bpp_bits = hdr[0];
        let duplex = match hdr[2] {
            2 => DuplexMode::TwoSidedShortEdge,
            3 => DuplexMode::TwoSidedLongEdge,
            _ => DuplexMode::OneSided,
        };
        let color_mode = match bpp_bits {
            8 => ColorMode::Monochrome,
            24 => ColorMode::Color,
            other => return Err(format!("unsupported URF bpp: {other}")),
        };
        let width_px = u32::from_be_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);
        let height_px = u32::from_be_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]);
        let dpi = u32::from_be_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
        if width_px == 0
            || height_px == 0
            || width_px > MAX_DECODE_WIDTH_PX
            || height_px > MAX_DECODE_HEIGHT_PX
        {
            return Err(format!("invalid URF page dimensions: {width_px}x{height_px}"));
        }
        let spec = PageSpec {
            width_px,
            height_px,
            dpi,
            color_mode,
            duplex,
        };
        let (pixels, consumed) = decode_compressed_raster_lines(
            &data[pos..],
            width_px as usize,
            height_px as usize,
            spec.bytes_per_pixel(),
            true,
        )?;
        pos += consumed;
        pages.push((spec, pixels));
    }

    Ok(pages)
}
