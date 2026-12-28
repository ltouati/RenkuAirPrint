// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use renku_airprintd::daemon::spawn_airprintd;
use renku_airprintd::ipc::{default_socket_path, default_state_dir};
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

    let handle = match spawn_airprintd(socket_path.clone(), state_dir) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("renku-airprintd: {e}");
            std::process::exit(1);
        }
    };

    eprintln!("renku-airprintd listening on {}", socket_path.display());
    loop {
        std::thread::sleep(Duration::from_secs(60));
        if handle.stop_flag.load(Ordering::SeqCst) {
            break;
        }
    }
}
