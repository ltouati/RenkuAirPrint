#!/bin/bash
# Copyright 2026, RenkuOS Contributors.
# SPDX-License-Identifier: MIT
#
# Deep QEMU E2E test for RenkuAirPrint:
#   1. Verify binaries & Haiku C++ print_server add-on (/boot/system/add-ons/Print/AirPrint)
#   2. Direct IPP --probe-ipp against host mock_ipp_printer.py
#   3. Live renku-mdnsd + renku-airprintd Unix IPC:
#      - ping, mDNS discover, save printer + Haiku BFS spool registration (listattr/catattr)
#      - Persistence across renku-airprintd restart (printers.json)
#      - Multi-PDL test-page printing: application/pdf (%PDF-), image/urf (UNIRAST), image/pwg-raster (RaS2) + mono
#      - Live job holding + list_jobs polling + IPP Cancel-Job + clear_completed_jobs
#      - IPPS TLS TOFU pinning (untrusted fail -> trust-tofu -> strict pass -> cert-rotation mismatch fail!)
#      - remove_printer + spool cleanup
#   4. GUI screenshots across Printers (Light FR), Queue (Dark EN), TOFU dialog (Dark DE), Empty (Light JA)

set -euo pipefail

echo "=== [RenkuAirPrint E2E] Starting ==="
test -x /boot/system/apps/AirPrint
test -x /boot/system/bin/renku-airprintd
test -f /boot/system/add-ons/Print/AirPrint
/boot/system/apps/AirPrint --help

IPP_PORT="${RENKU_MOCK_IPP_PORT:?RENKU_MOCK_IPP_PORT not set}"
IPPS_PORT="${RENKU_MOCK_IPPS_PORT:?RENKU_MOCK_IPPS_PORT not set}"
IPPS_FP="${RENKU_MOCK_IPPS_FP:?RENKU_MOCK_IPPS_FP not set}"
REPORT_URL="${RENKU_MOCK_IPP_REPORT_URL:?RENKU_MOCK_IPP_REPORT_URL not set}"
MOCK_BASE="http://10.0.2.2:${IPP_PORT}"

# 1. Direct IPP 2.0 capability probe
PROBE_OUT="$(/boot/system/apps/AirPrint --probe-ipp "10.0.2.2:${IPP_PORT}")"
echo "$PROBE_OUT"
echo "$PROBE_OUT" | grep -q "Mock AirPrint Laser"
echo "$PROBE_OUT" | grep -q "application/pdf"

# 2. Start renku-mdnsd pointed at host mock_mdns_peer.py
MDNS_PID=""
if [ -x /boot/system/bin/renku-mdnsd ] && [ -n "${RENKU_MOCK_MDNS_PORT:-}" ]; then
  if /boot/system/bin/renku-mdnsd --help 2>&1 | grep -q -- "--target"; then
    /boot/system/bin/renku-mdnsd --target "10.0.2.2:${RENKU_MOCK_MDNS_PORT}" < /dev/null > /tmp/ap_mdns.log 2>&1 &
    MDNS_PID=$!
    sleep 1
  fi
fi

# 3. Start renku-airprintd with isolated state dir & socket
AP_SOCK="/tmp/renku-airprintd-e2e.sock"
AP_STATE="/tmp/renku-airprintd-e2e-state"
rm -rf "$AP_SOCK" "$AP_STATE"
mkdir -p "$AP_STATE"
export RENKU_AIRPRINTD_SOCKET="$AP_SOCK"

/boot/system/bin/renku-airprintd --socket "$AP_SOCK" --state-dir "$AP_STATE" \
  < /dev/null > /tmp/airprintd_e2e.log 2>&1 &
DAEMON_PID=$!
for _ in $(seq 1 30); do
  [ -S "$AP_SOCK" ] && break
  sleep 0.2
done
test -S "$AP_SOCK"

test "$(/boot/system/apps/AirPrint --ipc-ping)" = "pong"

# 3a. Live mDNS discovery via renku-mdnsd
if [ -n "$MDNS_PID" ]; then
  DISC_OUT="$(/boot/system/apps/AirPrint --ipc-discover)"
  echo "$DISC_OUT"
  echo "$DISC_OUT" | grep -q "Mock AirPrint Laser"
fi

# 3b. Save printer + Haiku BFS spool registration (verify xattrs via listattr/catattr)
ADD_OUT="$(/boot/system/apps/AirPrint --ipc-add-printer "10.0.2.2:${IPP_PORT}" --register-spool)"
echo "$ADD_OUT"
PRINTER_ID="$(echo "$ADD_OUT" | sed -n 's/.*id=\([^ ]*\).*/\1/p')"
test -n "$PRINTER_ID"
/boot/system/apps/AirPrint --ipc-list-printers | grep -q "id=${PRINTER_ID}"

SPOOL_DIR="/boot/home/config/settings/printers/Mock AirPrint Laser"
test -d "$SPOOL_DIR"
listattr "$SPOOL_DIR" | grep -q "Driver Name"
catattr "Driver Name" "$SPOOL_DIR" | grep -q "AirPrint"
echo "Haiku BFS printer spool xattrs verified"

# 3c. Restart renku-airprintd and verify printers.json persistence
kill -TERM "$DAEMON_PID" 2>/dev/null || true
wait "$DAEMON_PID" 2>/dev/null || true
rm -f "$AP_SOCK"

/boot/system/bin/renku-airprintd --socket "$AP_SOCK" --state-dir "$AP_STATE" \
  < /dev/null > /tmp/airprintd_e2e_2.log 2>&1 &
DAEMON_PID=$!
for _ in $(seq 1 30); do
  [ -S "$AP_SOCK" ] && break
  sleep 0.2
done
/boot/system/apps/AirPrint --ipc-list-printers | grep -q "id=${PRINTER_ID}"
echo "Saved printer persisted across daemon restart"

# 3d. Multi-PDL test-page printing (PDF, URF, PWG-Raster mono)
/boot/system/apps/AirPrint --ipc-print-test "$PRINTER_ID" --format application/pdf
/boot/system/apps/AirPrint --ipc-print-test "$PRINTER_ID" --format image/urf
/boot/system/apps/AirPrint --ipc-print-test "$PRINTER_ID" --format image/pwg-raster --mono

REP="$(curl -fsS "$REPORT_URL")"
echo "$REP" | grep -q '"format": "application/pdf"'
echo "$REP" | grep -q '"format": "image/urf"'
echo "$REP" | grep -q '"format": "image/pwg-raster"'
echo "All 3 PDL formats (PDF, URF, PWG-Raster) verified on host mock printer"

# 3e. Live job holding + list_jobs + Cancel-Job + clear_completed_jobs
curl -fsS -X POST -H "Content-Type: application/json" -d '{"hold_jobs":true}' "$MOCK_BASE/_mock/config" >/dev/null
JOB_OUT="$(/boot/system/apps/AirPrint --ipc-print-test "$PRINTER_ID" --format application/pdf)"
echo "$JOB_OUT"
LOCAL_JOB_ID="$(echo "$JOB_OUT" | sed -n 's/.*local_id=\([0-9]*\).*/\1/p')"
test -n "$LOCAL_JOB_ID"
/boot/system/apps/AirPrint --ipc-jobs | grep -q "local_id=${LOCAL_JOB_ID}.*state=processing"
/boot/system/apps/AirPrint --ipc-cancel-job "$LOCAL_JOB_ID"
curl -fsS "$REPORT_URL" | grep -q '"cancellations": 1'
/boot/system/apps/AirPrint --ipc-clear-jobs
curl -fsS -X POST -H "Content-Type: application/json" -d '{"hold_jobs":false}' "$MOCK_BASE/_mock/config" >/dev/null
echo "Hold -> poll -> IPP Cancel-Job -> clear_completed_jobs verified"

# 3f. IPPS TLS TOFU pinning + strict pin check + cert-rotation mismatch rejection
# First probe without --allow-first-use MUST fail (untrusted cert)
if /boot/system/apps/AirPrint --ipc-probe "10.0.2.2:${IPPS_PORT}" --tls --uuid e2e-ipps-1 > /tmp/ap_tofu_fail.log 2>&1; then
  echo "ERROR: untrusted IPPS probe unexpectedly succeeded!" >&2
  exit 1
fi
# Pin via --trust-tofu
IPPS_ADD="$(/boot/system/apps/AirPrint --ipc-add-printer "10.0.2.2:${IPPS_PORT}" --tls --trust-tofu --uuid e2e-ipps-1)"
echo "$IPPS_ADD"
echo "$IPPS_ADD" | grep -qi "$IPPS_FP"
# Strict pinned probe now succeeds
/boot/system/apps/AirPrint --ipc-probe "10.0.2.2:${IPPS_PORT}" --tls --uuid e2e-ipps-1 | grep -q "pinned=true"
# Rotate server TLS certificate -> strict pinned probe MUST fail with cert mismatch!
curl -fsS -X POST "$MOCK_BASE/_mock/rotate-cert" >/dev/null
if /boot/system/apps/AirPrint --ipc-probe "10.0.2.2:${IPPS_PORT}" --tls --uuid e2e-ipps-1 > /tmp/ap_rot_fail.log 2>&1; then
  echo "ERROR: rotated IPPS cert unexpectedly passed strict TOFU pin!" >&2
  exit 1
fi
echo "IPPS TLS TOFU pinning & cert-rotation mismatch rejection verified"

# 3g. Remove printer & spool folder cleanly
/boot/system/apps/AirPrint --ipc-remove-printer "$PRINTER_ID" --register-spool
test ! -d "$SPOOL_DIR"

kill -TERM "$DAEMON_PID" 2>/dev/null || true
wait "$DAEMON_PID" 2>/dev/null || true
[ -n "$MDNS_PID" ] && kill -TERM "$MDNS_PID" 2>/dev/null || true
unset RENKU_AIRPRINTD_SOCKET

# 4. GUI screenshots across all 4 modes / tabs / themes / locales
for spec in \
  "airprint_printers_light_fr:--demo --light --locale fr --tab printers" \
  "airprint_queue_dark_en:--demo --dark --locale en --tab queue" \
  "airprint_tofu_dark_de:--demo-tofu --dark --locale de" \
  "airprint_empty_light_ja:--empty --light --locale ja"; do
  SHOT="${spec%%:*}"
  FLAGS="${spec#*:}"
  # shellcheck disable=SC2086
  /boot/system/apps/AirPrint $FLAGS < /dev/null > "/tmp/${SHOT}.log" 2>&1 &
  PID=$!
  e2e_wait_proc "apps/AirPrint" 15
  sleep 2
  e2e_screenshot "$SHOT"
  kill -0 "$PID"
  e2e_kill_app "apps/AirPrint"
  wait "$PID" 2>/dev/null || true
done

echo "=== [RenkuAirPrint E2E] PASS ==="
