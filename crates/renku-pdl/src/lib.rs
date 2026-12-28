// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

pub mod negotiate;
pub mod packbits;
pub mod pdf;
pub mod pwg;
pub mod urf;

use renku_ipp::model::{ColorMode, DuplexMode};

pub const MAX_DECODE_PAGES: usize = 1_000;
pub const MAX_DECODE_WIDTH_PX: u32 = 12_000;
pub const MAX_DECODE_HEIGHT_PX: u32 = 18_000;
pub const MAX_DECODE_PAGE_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageSpec {
    pub width_px: u32,
    pub height_px: u32,
    pub dpi: u32,
    pub color_mode: ColorMode,
    pub duplex: DuplexMode,
}

impl PageSpec {
    pub fn bytes_per_pixel(self) -> usize {
        match self.color_mode {
            ColorMode::Monochrome => 1,
            ColorMode::Color => 3,
        }
    }

    pub fn bytes_per_line(self) -> Result<usize, String> {
        usize::try_from(self.width_px)
            .ok()
            .and_then(|w| w.checked_mul(self.bytes_per_pixel()))
            .ok_or_else(|| "scanline byte length overflow".to_string())
    }
}
