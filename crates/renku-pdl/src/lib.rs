// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

pub mod negotiate;
pub mod packbits;
pub mod pdf;
pub mod pwg;
pub mod urf;

use renku_ipp::model::{ColorMode, DuplexMode};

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
