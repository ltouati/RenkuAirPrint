// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB

pub fn default_log_path() -> PathBuf {
    if let Ok(p) = std::env::var("RENKU_AIRPRINT_LOG")
        && !p.is_empty()
    {
        return PathBuf::from(p);
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        if PathBuf::from(&home).join("config/settings").exists() {
            return PathBuf::from(&home).join("config/var/log/renku-airprint.log");
        }
        return PathBuf::from(home).join(".cache/renku-log/renku-airprint.log");
    }
    PathBuf::from("/boot/home/config/var/log/renku-airprint.log")
}

pub fn append_log_to(path: &Path, level: &str, component: &str, msg: &str) {
    renku_mdns::log::append_log_to_with_limit(path, level, component, msg, MAX_LOG_BYTES);
}

pub fn log_info(component: &str, msg: &str) {
    append_log_to(&default_log_path(), "INFO", component, msg);
}

pub fn log_warn(component: &str, msg: &str) {
    append_log_to(&default_log_path(), "WARN", component, msg);
}

pub fn log_error(component: &str, msg: &str) {
    append_log_to(&default_log_path(), "ERROR", component, msg);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_timestamped_lines_and_refuses_symlinks() {
        let dir = std::env::temp_dir().join(format!(
            "renku-airprint-log-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let log_path = dir.join("airprint.log");
        append_log_to(&log_path, "INFO", "airprintd", "probing\r\nHP DeskJet");
        let content = std::fs::read_to_string(&log_path).expect("read log");
        assert!(content.contains("[INFO] [airprintd] probing  HP DeskJet\n"));

        let target = dir.join("keep.txt");
        std::fs::write(&target, "safe").unwrap();
        let link = dir.join("evil.log");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        append_log_to(&link, "ERROR", "airprintd", "clobber");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "safe");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
