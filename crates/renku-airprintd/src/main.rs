// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use renku_airprintd::daemon::spawn_airprintd;
use renku_airprintd::ipc::{default_socket_path, default_state_dir};
use renku_airprintd::log::{default_log_path, log_error, log_info};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

fn main() {
    let mut socket_path = default_socket_path();
    let mut state_dir = default_state_dir();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => {
                if let Some(v) = args.next() {
                    socket_path = PathBuf::from(v);
                }
            }
            "--state-dir" => {
                if let Some(v) = args.next() {
                    state_dir = PathBuf::from(v);
                }
            }
            "--help" | "-h" => {
                println!("Usage: renku-airprintd [--socket <path>] [--state-dir <dir>]");
                return;
            }
            other => {
                eprintln!("Unknown argument: {other}");
                std::process::exit(2);
            }
        }
    }

    log_info(
        "airprintd",
        &format!(
            "starting renku-airprintd (socket={}, state_dir={}, log={})",
            socket_path.display(),
            state_dir.display(),
            default_log_path().display()
        ),
    );

    let handle = match spawn_airprintd(socket_path.clone(), state_dir) {
        Ok(h) => h,
        Err(e) => {
            log_error("airprintd", &format!("startup failed: {e}"));
            std::process::exit(1);
        }
    };

    log_info(
        "airprintd",
        &format!("listening on {}", socket_path.display()),
    );
    loop {
        std::thread::sleep(Duration::from_secs(60));
        if handle.stop_flag.load(Ordering::SeqCst) {
            break;
        }
    }
}
