// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::{
    MAX_DECODE_HEIGHT_PX, MAX_DECODE_PAGES, MAX_DECODE_WIDTH_PX, PageSpec,
};
use crate::packbits::{decode_compressed_raster_lines, write_compressed_raster_lines};
use renku_ipp::model::{ColorMode, DuplexMode};
use std::io::Write;

pub const PWG_SYNC: &[u8; 4] = b"RaS2";
pub const PWG_PAGE_HEADER_BYTES: usize = 1796;

fn put_u32(hdr: &mut [u8; PWG_PAGE_HEADER_BYTES], offset: usize, val: u32) {
    hdr[offset..offset + 4].copy_from_slice(&val.to_be_bytes());
}

fn get_u32(hdr: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        hdr[offset],
        hdr[offset + 1],
        hdr[offset + 2],
        hdr[offset + 3],
    ])
}

pub struct PwgRasterEncoder<W: Write> {
    writer: W,
}

impl<W: Write> PwgRasterEncoder<W> {
    pub fn new(mut writer: W) -> Result<Self, String> {
        writer
            .write_all(PWG_SYNC)
            .map_err(|e| format!("failed writing PWG Raster sync: {e}"))?;
        Ok(Self { writer })
    }

    pub fn write_page(&mut self, spec: PageSpec, pixels: &[u8]) -> Result<(), String> {
        let bpp_bytes = spec.bytes_per_pixel() as u32;
        let bpp_bits = bpp_bytes * 8;
        let bytes_per_line = spec
            .width_px
            .checked_mul(bpp_bytes)
            .ok_or_else(|| "PWG BytesPerLine overflow".to_string())?;
        let (colorspace, num_colors) = match spec.color_mode {
            ColorMode::Monochrome => (18u32, 1u32), // sGray
            ColorMode::Color => (19u32, 3u32),      // sRGB
        };
        let (duplex, tumble) = match spec.duplex {
            DuplexMode::OneSided => (0u32, 0u32),
            DuplexMode::TwoSidedLongEdge => (1u32, 0u32),
            DuplexMode::TwoSidedShortEdge => (1u32, 1u32),
        };
        let dpi = spec.dpi.max(72);
        let page_w_pt = ((u64::from(spec.width_px) * 72 + u64::from(dpi) / 2) / u64::from(dpi)) as u32;
        let page_h_pt = ((u64::from(spec.height_px) * 72 + u64::from(dpi) / 2) / u64::from(dpi)) as u32;

        let mut hdr = [0u8; PWG_PAGE_HEADER_BYTES];
        hdr[0..10].copy_from_slice(b"PwgRaster\0");
        put_u32(&mut hdr, 272, duplex);
        put_u32(&mut hdr, 276, dpi);
        put_u32(&mut hdr, 280, dpi);
        put_u32(&mut hdr, 340, 1); // NumCopies
        put_u32(&mut hdr, 352, page_w_pt);
        put_u32(&mut hdr, 356, page_h_pt);
        put_u32(&mut hdr, 368, tumble);
        put_u32(&mut hdr, 372, spec.width_px);
        put_u32(&mut hdr, 376, spec.height_px);
        put_u32(&mut hdr, 384, 8); // BitsPerColor
        put_u32(&mut hdr, 388, bpp_bits);
        put_u32(&mut hdr, 392, bytes_per_line);
        put_u32(&mut hdr, 396, 0); // ColorOrder = chunky
        put_u32(&mut hdr, 400, colorspace);
        put_u32(&mut hdr, 420, num_colors);
        // PWG 5102.4 Table 5: bytes 424..451 are reserved float block (zeroed);
        // cupsInteger[0..15] begins at offset 452:
        //   452 = TotalPageCount (0 = unknown), 456 = CrossFeedTransform,
        //   460 = FeedTransform, 480 = AlternatePrimary, 484 = PrintQuality
        put_u32(&mut hdr, 452, 0); // TotalPageCount (0 = streaming/unknown)
        put_u32(&mut hdr, 456, 1); // CrossFeedTransform
        put_u32(&mut hdr, 460, 1); // FeedTransform
        put_u32(&mut hdr, 480, 0x00FF_FFFF); // AlternatePrimary (white)
        put_u32(&mut hdr, 484, 4); // PrintQuality = Normal

        self.writer
            .write_all(&hdr)
            .map_err(|e| format!("failed writing PWG page header: {e}"))?;
        write_compressed_raster_lines(
            &mut self.writer,
            pixels,
            spec.width_px as usize,
            spec.height_px as usize,
            spec.bytes_per_pixel(),
            false,
        )?;
        Ok(())
    }

    pub fn finish(mut self) -> Result<W, String> {
        self.writer
            .flush()
            .map_err(|e| format!("failed flushing PWG Raster output: {e}"))?;
        Ok(self.writer)
    }
}

pub fn decode_pwg_pages(data: &[u8]) -> Result<Vec<(PageSpec, Vec<u8>)>, String> {
    if data.len() < 4 || &data[0..4] != PWG_SYNC {
        return Err("invalid PWG Raster sync header".into());
    }
    let mut pos = 4usize;
    let mut pages = Vec::new();
    while pos < data.len() {
        if pages.len() >= MAX_DECODE_PAGES {
            return Err("PWG Raster exceeds MAX_DECODE_PAGES".into());
        }
        if pos + PWG_PAGE_HEADER_BYTES > data.len() {
            return Err("truncated PWG Raster page header".into());
        }
        let hdr = &data[pos..pos + PWG_PAGE_HEADER_BYTES];
        pos += PWG_PAGE_HEADER_BYTES;

        let duplex_flag = get_u32(hdr, 272);
        let dpi = get_u32(hdr, 276);
        let tumble = get_u32(hdr, 368);
        let width_px = get_u32(hdr, 372);
        let height_px = get_u32(hdr, 376);
        if width_px == 0
            || height_px == 0
            || width_px > MAX_DECODE_WIDTH_PX
            || height_px > MAX_DECODE_HEIGHT_PX
        {
            return Err(format!("invalid PWG page dimensions: {width_px}x{height_px}"));
        }
        let bpp_bits = get_u32(hdr, 388);
        let duplex = match (duplex_flag, tumble) {
            (0, _) => DuplexMode::OneSided,
            (_, 0) => DuplexMode::TwoSidedLongEdge,
            (_, _) => DuplexMode::TwoSidedShortEdge,
        };
        let color_mode = match bpp_bits {
            8 => ColorMode::Monochrome,
            24 => ColorMode::Color,
            other => return Err(format!("unsupported PWG bpp: {other}")),
        };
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
            false,
        )?;
        pos += consumed;
        pages.push((spec, pixels));
    }
    Ok(pages)
}
