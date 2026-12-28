# RenkuAirPrint

Pure-Rust (`#![forbid(unsafe_code)]`) **AirPrint & IPP Everywhere** driverless printing stack for **RenkuOS** (`x86_64`), packaged as a standalone `.hpkg` with zero kernel or OS-tree modifications.

## Screenshots

| Printers (Light) | Printers (Dark) |
|---|---|
| ![RenkuAirPrint Light](docs/screenshots/light-printers.png) | ![RenkuAirPrint Dark](docs/screenshots/dark-printers.png) |

| Print Queue (Light) | TLS Certificate Verification (Dark) |
|---|---|
| ![RenkuAirPrint Queue](docs/screenshots/light-queue.png) | ![RenkuAirPrint Certificate Verification](docs/screenshots/dark-tofu.png) |

## Architecture

```text
Any RenkuOS App (BPrintJob)
  -> print_server / PrintAddOnServer
    -> add-ons/Print/AirPrint (Thin C++ Shim)
      -> renku-airprintd (Rust Daemon, Unix Socket IPC)
        ├── renku-mdnsd (Shared mDNS/DNS-SD via RenkuMdns)
        ├── renku-ipp (RFC 8010/8011 IPP 2.0 + HTTP/1.1 + rustls TOFU TLS)
        └── renku-pdl (Streaming Apple Raster URF / PWG Raster / PDF / JPEG)
```

## Components

- **`crates/renku-ipp`** — RFC 8010/8011 IPP 2.0 binary codec (collections, `1setOf`, resolutions, ranges, `Get-Printer-Attributes`, `Create-Job`, `Send-Document`, `Print-Job`, `Cancel-Job`), blocking HTTP/1.1 chunked streaming client, and `rustls` (`rustls-rustcrypto`) **TOFU SHA-256 certificate pinning** for self-signed LAN printer certs.
- **`crates/renku-pdl`** — Streaming **Apple Raster (`image/urf`)**, **PWG Raster (`image/pwg-raster`)**, **PDF (`application/pdf`)**, and **JPEG (`image/jpeg`)** encoders plus automatic capability negotiation.
- **`crates/renku-airprintd`** — Background daemon (`data/user_launch/renku_airprintd`) handling printer discovery via [RenkuMdns](https://github.com/ltouati/RenkuMdns), persistent printer registry, TOFU trust store, and streaming job submission.
- **`bridge/airprint-addon`** — Thin C++ print driver add-on (`add-ons/Print/AirPrint`) built strictly against public Haiku sysroot headers; renders `BPicture` spool files via `BBitmap` and streams RGB24/Gray8 pages to `renku-airprintd`.
- **`src/` (`RenkuAirPrint`)** — Native RenkuOS GPUI app for one-click printer discovery, TLS certificate approval, ink/marker levels, test pages, and job queue monitoring (localized in EN/FR/DE/ES/JA).

## Build, Test & Package

```bash
# Host unit tests, live CUPS ippeveprinter E2E tests, & Clippy on Linux
cargo test --workspace --target x86_64-unknown-linux-gnu
cargo clippy --workspace --target x86_64-unknown-linux-gnu --all-targets -- -D warnings

# C++ bridge core unit tests
(cd bridge/airprint-addon && g++ -std=c++17 -Wall -Wextra -Werror -I. AirPrintBridgeCore.cpp tests/test_bridge_core.cpp -o /tmp/test_bridge_core && /tmp/test_bridge_core && rm -f /tmp/test_bridge_core)

# Cross-compile for RenkuOS (x86_64-unknown-haiku)
cargo build --workspace -Z build-std=std,panic_unwind --release --target x86_64-unknown-haiku
./bridge/airprint-addon/build-addon.sh

# Package standalone .hpkg
./scripts/build-hpkg.sh
```

## License

MIT License — see [LICENSE](LICENSE).
