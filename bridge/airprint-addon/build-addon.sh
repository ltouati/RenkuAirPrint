#!/usr/bin/env bash
# Copyright 2026, RenkuOS Contributors.
# SPDX-License-Identifier: MIT
#
# Cross-compile the thin C++ RenkuOS print driver add-on (add-ons/Print/AirPrint)
# strictly against public Haiku sysroot headers (works both locally and in CI).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
HAIKU_BUILD="${HAIKU_BUILD:-$SCRIPT_DIR/../../../haiku-nvmm/generated.x86_64}"
CXX="${CXX:-${CXX_x86_64_unknown_haiku:-$HAIKU_BUILD/cross-tools-x86_64/bin/x86_64-unknown-haiku-g++}}"
SYSROOT="${SYSROOT:-${HAIKU_SYSROOT:-$HAIKU_BUILD/cross-tools-x86_64/sysroot}}"
OUT_DIR="${OUT_DIR:-$SCRIPT_DIR/build}"

HDR_ROOT="${HAIKU_HEADERS_ROOT:-}"
if [[ -z "$HDR_ROOT" ]]; then
  if [[ -d "/system/develop/headers/os" ]]; then
    HDR_ROOT="/system/develop/headers"
  elif [[ -d "$SYSROOT/boot/system/develop/headers/os" ]]; then
    HDR_ROOT="$SYSROOT/boot/system/develop/headers"
  else
    HDR_ROOT="$SCRIPT_DIR/../../../haiku-nvmm/headers"
  fi
fi

LIB_FLAGS=()
if [[ -d "/system/develop/lib" ]]; then
  LIB_FLAGS+=("-L/system/develop/lib")
fi
if [[ -d "/system/lib" ]]; then
  LIB_FLAGS+=("-L/system/lib" "-Wl,-rpath-link,/system/lib")
fi
if [[ -d "$SYSROOT/boot/system/develop/lib" ]]; then
  LIB_FLAGS+=("-L$SYSROOT/boot/system/develop/lib")
fi

mkdir -p "$OUT_DIR"

"$CXX" -std=c++17 -O2 -fPIC -shared -Wall -Wextra \
  -Wl,--no-undefined \
  --sysroot="$SYSROOT" \
  -I"$SCRIPT_DIR" \
  -I"$HDR_ROOT/os" \
  -I"$HDR_ROOT/os/app" \
  -I"$HDR_ROOT/os/interface" \
  -I"$HDR_ROOT/os/storage" \
  -I"$HDR_ROOT/os/support" \
  "$SCRIPT_DIR/AirPrintBridgeCore.cpp" \
  "$SCRIPT_DIR/AirPrintAddOn.cpp" \
  "${LIB_FLAGS[@]}" \
  -lbe -lnetwork -lstdc++ -lgcc_s \
  -o "$OUT_DIR/AirPrint"

echo "[OK] Built Haiku Print Driver Add-on: $OUT_DIR/AirPrint"
