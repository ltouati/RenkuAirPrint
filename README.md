# RenkuAirPrint

[![CI](https://github.com/ltouati/RenkuAirPrint/actions/workflows/ci.yml/badge.svg)](https://github.com/ltouati/RenkuAirPrint/actions/workflows/ci.yml)

Driverless network printing for RenkuOS—discover AirPrint and IPP Everywhere printers on your Wi-Fi and print from any app without installing vendor drivers.

![RenkuAirPrint Printers (Light)](docs/screenshots/light-printers.png)

| Printers (French) | Print Queue (Dark) |
| :---: | :---: |
| ![RenkuAirPrint Printers French](docs/screenshots/printers-fr.png) | ![RenkuAirPrint Queue Dark](docs/screenshots/dark-queue.png) |

![RenkuAirPrint TLS Certificate Verification (Dark)](docs/screenshots/dark-tofu.png)

## What It Does

- **One-click discovery & manual `Add by IP…`:** Automatically finds nearby AirPrint and IPP Everywhere printers via mDNS, or lets you add a printer directly by IP address (with a native blinking text caret).
- **Print from any RenkuOS app:** Registers each saved printer with RenkuOS's print system so standard apps (`BPrintJob`) stream pages directly as Apple Raster, PWG Raster, PDF, or JPEG.
- **Ink levels, test pages & live queue:** Inspect marker levels, send a localized test page, monitor active jobs, cancel in-flight jobs, or **Clear Completed** with immediate status confirmation.
- **Safe 2-step removal:** Removing a saved printer opens a clear confirmation dialog and cleans up its system spool folder only after you confirm.
- **Certificate verification for LAN printers:** Prompts you to verify and pin self-signed printer TLS certificates (SHA-256 TOFU) before trusting them.
- **Native look, 5 languages & 0 Hz idle efficiency:** Follows your RenkuOS Light/Dark theme, HiDPI font scaling, and language automatically (**English, French, German, Spanish, Japanese**), and sleeps at **0 Hz** whenever no scan or print job is active.

## Quick Start

Download the latest `.hpkg` from [GitHub Releases](https://github.com/ltouati/RenkuAirPrint/releases) and install it on RenkuOS (`x86_64`):

```bash
pkgman install -y renku_airprint-<version>-1-x86_64.hpkg
```

Open **AirPrint** from Deskbar **Preferences → AirPrint** (or run `renku-airprint` in Terminal). The background daemon (`renku-airprintd`) starts automatically on login.

## Keyboard Shortcuts

All `Alt+` shortcuts also accept `Ctrl` or `Cmd`.

| Shortcut | Action |
| :--- | :--- |
| `Alt+1` / `Alt+2` | Switch between **Printers** and **Queue** tabs |
| `F5` or `Alt+R` | Rescan network printers & refresh queue |
| `PageUp` / `PageDown` | Scroll printer or job list |
| `Enter` | Submit **Add by IP…** dialog |
| `Esc` | Dismiss active dialog or certificate prompt |
| `Alt+Q` | Quit AirPrint |

---

<details>
<summary><strong>Command-Line Options</strong></summary>

```bash
# Inspect & manage printers via renku-airprintd IPC
renku-airprint --ipc-ping
renku-airprint --ipc-discover
renku-airprint --ipc-probe <ip[:port]> [--tls] [--allow-first-use]
renku-airprint --ipc-add-printer <ip[:port]> [--tls] [--trust-tofu] [--register-spool]
renku-airprint --ipc-list-printers
renku-airprint --ipc-remove-printer <id> [--register-spool]
renku-airprint --ipc-print-test <id> [--format <mime>] [--mono]
renku-airprint --ipc-jobs
renku-airprint --ipc-cancel-job <local_id>
renku-airprint --ipc-clear-jobs

# Direct IPP probe & GUI launch flags
renku-airprint --probe-ipp <ip[:port]>
renku-airprint --tab <printers|queue> --dark|--light --locale <en|fr|de|es|ja>
renku-airprint --demo | --demo-tofu | --empty
```

</details>

<details>
<summary><strong>Building from Source</strong></summary>

```bash
# Host unit tests, live CUPS ippeveprinter E2E tests, and Clippy
cargo test --workspace --target x86_64-unknown-linux-gnu
cargo clippy --workspace --target x86_64-unknown-linux-gnu --all-targets -- -D warnings

# C++ print add-on core unit tests
(cd bridge/airprint-addon && g++ -std=c++17 -Wall -Wextra -Werror -I. AirPrintBridgeCore.cpp tests/test_bridge_core.cpp -o /tmp/test_bridge_core && /tmp/test_bridge_core && rm -f /tmp/test_bridge_core)

# Cross-compile & package .hpkg for RenkuOS x86_64
cargo build --workspace -Z build-std=std,panic_unwind --release --target x86_64-unknown-haiku
./bridge/airprint-addon/build-addon.sh
./scripts/build-hpkg.sh
```

</details>

<details>
<summary><strong>Architecture &amp; Privacy/Security</strong></summary>

```text
Any RenkuOS App (BPrintJob)
  -> print_server / PrintAddOnServer
    -> add-ons/Print/AirPrint (Thin C++ Shim)
      -> renku-airprintd (Rust Daemon, Unix Socket IPC)
        ├── renku-mdnsd (Shared mDNS/DNS-SD via RenkuMdns)
        ├── renku-ipp (RFC 8010/8011 IPP 2.0 + HTTP/1.1 + rustls TOFU TLS)
        └── renku-pdl (Streaming Apple Raster URF / PWG Raster / PDF / JPEG)
```

- **Memory Safety:** Pure-Rust (`#![forbid(unsafe_code)]`) across the UI, daemon, IPP 2.0 codec, and PDL encoders; only the thin C++ `PrintAddOnServer` driver shim touches Haiku's C++ print API.
- **TLS & Local-Only Operation:** Uses pure-Rust `rustls` (`rustls-rustcrypto`) with explicit user-approved SHA-256 certificate pinning (TOFU). No cloud services or telemetry—all traffic stays on your LAN.
- **Friendly Error Mapping:** Translates raw IPC, TLS, and OS errors into plain localized messages instead of leaking internal diagnostics.

</details>

## License

MIT — see [LICENSE](LICENSE).
