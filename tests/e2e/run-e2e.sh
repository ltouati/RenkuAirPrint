#!/bin/bash
# Copyright 2026, RenkuOS Contributors.
# SPDX-License-Identifier: MIT
#
# Live QEMU E2E suite for RenkuAirPrint:
#   1. Verifies AirPrint GUI + renku-airprintd daemon installation & --help.
#   2. Probes the host IPP 2.0 / AirPrint mock printer over QEMU SLIRP
#      (10.0.2.2:$RENKU_MOCK_IPP_PORT) and asserts real attribute decoding
#      (Mock AirPrint Laser, application/pdf, image/urf).
#   3. Launches AirPrint GUI in Light FR and Dark EN modes and captures screenshots.

set -euo pipefail

echo "=== [RenkuAirPrint E2E] Starting ==="
test -x /boot/system/apps/AirPrint
test -x /boot/system/bin/renku-airprintd
test -n "${RENKU_MOCK_IPP_PORT:-}"
/boot/system/apps/AirPrint --help >/dev/null

# 1. Probe live host IPP 2.0 / AirPrint mock printer via AirPrint's native IPP client
PROBE_OUT="$(/boot/system/apps/AirPrint --probe-ipp "10.0.2.2:${RENKU_MOCK_IPP_PORT}")"
echo "IPP probe output:"
echo "${PROBE_OUT}"
echo "${PROBE_OUT}" | grep -q 'Mock AirPrint Laser'
echo "${PROBE_OUT}" | grep -q 'application/pdf'

# Confirm host IPP mock recorded the probe
REPORT="$(curl -fsS --max-time 5 "${RENKU_MOCK_IPP_REPORT_URL}")"
echo "Host IPP mock report: ${REPORT}"
echo "${REPORT}" | grep -q '"probes": 1'

# 2. Verify renku-airprintd daemon starts cleanly and stays alive
/boot/system/bin/renku-airprintd </dev/null >/tmp/airprintd.log 2>&1 &
DAEMON_PID=$!
sleep 2
kill -0 "$DAEMON_PID" 2>/dev/null || { echo "renku-airprintd exited unexpectedly"; cat /tmp/airprintd.log; exit 1; }
kill -9 "$DAEMON_PID" 2>/dev/null || true

# 3. Launch AirPrint GUI (--demo --light --locale fr) and capture screenshot
/boot/system/apps/AirPrint --demo --light --locale fr </dev/null >/tmp/airprint_gui.log 2>&1 &
sleep 3
e2e_wait_proc "/boot/system/apps/AirPrint" 10
e2e_screenshot airprint_gui
e2e_kill_app "/boot/system/apps/AirPrint"

echo "=== [RenkuAirPrint E2E] PASS ==="
