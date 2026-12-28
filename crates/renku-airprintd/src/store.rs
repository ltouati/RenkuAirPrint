// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::ipc::SavedPrinter;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub const MAX_SAVED_PRINTERS: usize = 64;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrinterStore {
    pub printers: BTreeMap<String, SavedPrinter>,
}

impl PrinterStore {
    pub fn load(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let bytes =
            std::fs::read(path).map_err(|e| format!("failed reading printer store: {e}"))?;
        serde_json::from_slice(&bytes).map_err(|e| format!("invalid printer store JSON: {e}"))
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed creating printer store dir: {e}"))?;
        }
        let json = serde_json::to_vec_pretty(self)
            .map_err(|e| format!("failed serializing printer store: {e}"))?;
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        std::fs::write(&tmp, &json)
            .map_err(|e| format!("failed writing temp printer store: {e}"))?;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        std::fs::rename(&tmp, path)
            .map_err(|e| format!("failed atomically replacing printer store: {e}"))?;
        Ok(())
    }
}

pub fn valid_printer_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
