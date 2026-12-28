// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::ipc::SavedPrinter;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

pub const MAX_SAVED_PRINTERS: usize = 64;
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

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
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            if let Ok(meta) = std::fs::symlink_metadata(parent) {
                if meta.file_type().is_symlink() {
                    return Err("refusing to save printer store into symlink directory".into());
                }
            } else {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed creating printer store dir: {e}"))?;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let json = serde_json::to_vec_pretty(self)
            .map_err(|e| format!("failed serializing printer store: {e}"))?;
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
        let write_res: Result<(), String> = (|| {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(|e| format!("failed creating temp printer store: {e}"))?;
            f.write_all(&json)
                .map_err(|e| format!("failed writing temp printer store: {e}"))?;
            f.sync_all()
                .map_err(|e| format!("failed syncing temp printer store: {e}"))?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("failed atomically replacing printer store: {e}"));
        }
        Ok(())
    }
}

pub fn valid_printer_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('.')
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
