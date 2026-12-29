// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use renku_airprintd::daemon::spawn_airprintd;
use renku_airprintd::ipc::{default_socket_path, default_state_dir};
use renku_airprintd::log::{default_log_path, log_error, log_info};
use std::path::PathBuf;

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
    // Under `#![forbid(unsafe_code)]` with `--locked` offline builds (no signal crate
    // is vendored in Cargo.lock), POSIX SIGTERM/SIGINT use the OS default immediate
    // termination disposition. All persistent state (`printers.json`, `trust.json`) is
    // written atomically via temp-file + fsync + rename, and `spawn_airprintd` safely
    // detects and unlinks any leftover socket file on restart. Blocking directly on the
    // accept thread keeps the main thread at 0 Hz idle and cleans up the socket whenever
    // the listener loop terminates.
    handle.wait();
    log_info("airprintd", "renku-airprintd stopped cleanly");
}
