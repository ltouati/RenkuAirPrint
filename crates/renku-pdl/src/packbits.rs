// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::{
    MAX_DECODE_HEIGHT_PX, MAX_DECODE_PAGE_BYTES, MAX_DECODE_WIDTH_PX,
};
use std::io::Write;

/// Encode a single scanline using Apple URF / PWG 5102.4 PackBits RLE in O(width).
/// - `0x00..=0x7F` (0..=127): repeat the following pixel `code + 1` times (1..=128).
/// - `0x80` (128, URF only when `allow_urf_white_eol`): fill remaining pixels with white (`0xFF`).
/// - `0x81..=0xFF` (129..=255): copy `257 - code` (2..=128) literal pixels.
pub fn encode_scanline(pixels: &[u8], bpp: usize, allow_urf_white_eol: bool, out: &mut Vec<u8>) {
    assert!(bpp == 1 || bpp == 3, "PackBits bpp must be 1 or 3");
    assert!(
        pixels.len().is_multiple_of(bpp),
        "scanline length must be a multiple of bpp"
    );
    let width = pixels.len() / bpp;

    // Precompute the earliest x where all remaining pixels [x..width] are pure white (0xFF) in O(W).
    let white_tail_x = if allow_urf_white_eol {
        let mut wt = width;
        while wt > 0 {
            let px = &pixels[(wt - 1) * bpp..wt * bpp];
            if px.iter().all(|&b| b == 0xFF) {
                wt -= 1;
            } else {
                break;
            }
        }
        wt
    } else {
        usize::MAX
    };

    let mut x = 0usize;
    while x < width {
        if allow_urf_white_eol && x >= white_tail_x {
            out.push(0x80);
            return;
        }

        let px = &pixels[x * bpp..(x + 1) * bpp];
        let mut run = 1usize;
        while x + run < width && run < 128 {
            let next_px = &pixels[(x + run) * bpp..(x + run + 1) * bpp];
            if next_px == px {
                run += 1;
            } else {
                break;
            }
        }

        if run >= 2 || x + 1 == width {
            out.push((run - 1) as u8);
            out.extend_from_slice(px);
            x += run;
            continue;
        }

        // Literal run of >= 2 distinct pixels (up to 128)
        let lit_start = x;
        let mut lit_count = 1usize;
        while x + lit_count < width && lit_count < 128 {
            if allow_urf_white_eol && x + lit_count >= white_tail_x {
                break;
            }
            if x + lit_count + 1 < width {
                let a = &pixels[(x + lit_count) * bpp..(x + lit_count + 1) * bpp];
                let b = &pixels[(x + lit_count + 1) * bpp..(x + lit_count + 2) * bpp];
                if a == b {
                    break;
                }
            }
            lit_count += 1;
        }

        if lit_count == 1 {
            out.push(0);
            out.extend_from_slice(px);
            x += 1;
        } else {
            out.push((257 - lit_count) as u8);
            out.extend_from_slice(&pixels[lit_start * bpp..(lit_start + lit_count) * bpp]);
            x += lit_count;
        }
    }
}

/// Write a full page of scanlines with repeat-line grouping (`repeat: u8` = count - 1).
pub fn write_compressed_raster_lines<W: Write>(
    writer: &mut W,
    pixels: &[u8],
    width_px: usize,
    height_px: usize,
    bpp: usize,
    allow_urf_white_eol: bool,
) -> Result<(), String> {
    if bpp != 1 && bpp != 3 {
        return Err(format!("unsupported raster bpp: {bpp}"));
    }
    if width_px == 0 || height_px == 0 {
        return Err("raster dimensions must be non-zero".into());
    }
    let stride = width_px
        .checked_mul(bpp)
        .ok_or_else(|| "raster stride overflow".to_string())?;
    let expected = stride
        .checked_mul(height_px)
        .ok_or_else(|| "raster pixel buffer overflow".to_string())?;
    if pixels.len() != expected {
        return Err(format!(
            "pixel buffer length mismatch: expected {expected}, got {}",
            pixels.len()
        ));
    }

    let mut line_buf = Vec::with_capacity(stride + 16);
    let mut y = 0usize;
    while y < height_px {
        let row = &pixels[y * stride..(y + 1) * stride];
        let mut repeat = 1usize;
        while y + repeat < height_px && repeat < 256 {
            let next_row = &pixels[(y + repeat) * stride..(y + repeat + 1) * stride];
            if next_row == row {
                repeat += 1;
            } else {
                break;
            }
        }
        line_buf.clear();
        line_buf.push((repeat - 1) as u8);
        encode_scanline(row, bpp, allow_urf_white_eol, &mut line_buf);
        writer
            .write_all(&line_buf)
            .map_err(|e| format!("failed writing raster scanline: {e}"))?;
        y += repeat;
    }
    Ok(())
}

/// Decode a single compressed scanline (without the leading line-repeat byte).
pub fn decode_scanline(
    encoded: &[u8],
    width_px: usize,
    bpp: usize,
    allow_urf_white_eol: bool,
) -> Result<(Vec<u8>, usize), String> {
    if bpp != 1 && bpp != 3 {
        return Err(format!("unsupported raster bpp: {bpp}"));
    }
    if width_px == 0 || width_px > MAX_DECODE_WIDTH_PX as usize {
        return Err(format!("invalid raster scanline width: {width_px}"));
    }
    let line_bytes = width_px
        .checked_mul(bpp)
        .ok_or_else(|| "scanline byte length overflow".to_string())?;
    let mut out = Vec::with_capacity(line_bytes);
    let mut pos = 0usize;
    let mut pixels_written = 0usize;

    while pixels_written < width_px {
        if pos >= encoded.len() {
            return Err("truncated PackBits scanline".into());
        }
        let code = encoded[pos];
        pos += 1;
        if code == 0x80 {
            if !allow_urf_white_eol {
                return Err("unexpected 0x80 code in PWG Raster scanline".into());
            }
            let remaining = width_px - pixels_written;
            out.resize(out.len() + remaining * bpp, 0xFF);
            pixels_written = width_px;
        } else if code <= 0x7F {
            let count = usize::from(code) + 1;
            if pos + bpp > encoded.len() {
                return Err("truncated PackBits repeat pixel".into());
            }
            if pixels_written + count > width_px {
                return Err("PackBits repeat overflows scanline width".into());
            }
            let px = &encoded[pos..pos + bpp];
            pos += bpp;
            for _ in 0..count {
                out.extend_from_slice(px);
            }
            pixels_written += count;
        } else {
            let count = 257 - usize::from(code);
            let nbytes = count * bpp;
            if pos + nbytes > encoded.len() {
                return Err("truncated PackBits literal run".into());
            }
            if pixels_written + count > width_px {
                return Err("PackBits literal overflows scanline width".into());
            }
            out.extend_from_slice(&encoded[pos..pos + nbytes]);
            pos += nbytes;
            pixels_written += count;
        }
    }

    Ok((out, pos))
}

pub fn decode_compressed_raster_lines(
    data: &[u8],
    width_px: usize,
    height_px: usize,
    bpp: usize,
    allow_urf_white_eol: bool,
) -> Result<(Vec<u8>, usize), String> {
    if bpp != 1 && bpp != 3 {
        return Err(format!("unsupported raster bpp: {bpp}"));
    }
    if width_px == 0
        || height_px == 0
        || width_px > MAX_DECODE_WIDTH_PX as usize
        || height_px > MAX_DECODE_HEIGHT_PX as usize
    {
        return Err(format!(
            "invalid raster page dimensions: {width_px}x{height_px}"
        ));
    }
    let stride = width_px
        .checked_mul(bpp)
        .ok_or_else(|| "raster stride overflow".to_string())?;
    let total_bytes = stride
        .checked_mul(height_px)
        .ok_or_else(|| "raster page size overflow".to_string())?;
    if total_bytes > MAX_DECODE_PAGE_BYTES {
        return Err(format!(
            "raster page exceeds MAX_DECODE_PAGE_BYTES ({total_bytes} bytes)"
        ));
    }
    let mut pixels = Vec::with_capacity(total_bytes);
    let mut pos = 0usize;
    let mut y = 0usize;

    while y < height_px {
        if pos >= data.len() {
            return Err("truncated raster line repeat byte".into());
        }
        let repeat = usize::from(data[pos]) + 1;
        pos += 1;
        if y + repeat > height_px {
            return Err("raster repeat exceeds page height".into());
        }
        let (row, consumed) = decode_scanline(&data[pos..], width_px, bpp, allow_urf_white_eol)?;
        pos += consumed;
        for _ in 0..repeat {
            pixels.extend_from_slice(&row);
        }
        y += repeat;
    }

    Ok((pixels, pos))
}
