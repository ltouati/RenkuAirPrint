#!/bin/bash
# Copyright 2026, RenkuOS Contributors.
# SPDX-License-Identifier: MIT
#
# Deep QEMU E2E test suite for RenkuAirPrint with per-case ✓/✗ reporting.

set -euo pipefail

IPP_PORT="${RENKU_MOCK_IPP_PORT:?RENKU_MOCK_IPP_PORT not set}"
IPPS_PORT="${RENKU_MOCK_IPPS_PORT:?RENKU_MOCK_IPPS_PORT not set}"
IPPS_FP="${RENKU_MOCK_IPPS_FP:?RENKU_MOCK_IPPS_FP not set}"
REPORT_URL="${RENKU_MOCK_IPP_REPORT_URL:?RENKU_MOCK_IPP_REPORT_URL not set}"
MOCK_BASE="http://10.0.2.2:${IPP_PORT}"
AP_DIR="/boot/home/config/var/run/renku/e2e-ap"
mkdir -p "$AP_DIR"
AP_SOCK="$AP_DIR/renku-airprintd-e2e.sock"
AP_STATE="$AP_DIR/state"
export RENKU_AIRPRINTD_SOCKET="$AP_SOCK"

MDNS_PID=""
if [ -x /boot/system/bin/renku-mdnsd ] && [ -n "${RENKU_MOCK_MDNS_PORT:-}" ]; then
  if /boot/system/bin/renku-mdnsd --help 2>&1 | grep -q -- "--target"; then
    /boot/system/bin/renku-mdnsd --target "10.0.2.2:${RENKU_MOCK_MDNS_PORT}" < /dev/null > /tmp/ap_mdns.log 2>&1 &
    MDNS_PID=$!
    sleep 1
  fi
fi

case_binaries_addon_and_probe() {
  test -x /boot/system/apps/AirPrint
  test -x /boot/system/bin/renku-airprintd
  test -f /boot/system/add-ons/Print/AirPrint
  /boot/system/apps/AirPrint --help

  PROBE_OUT="$(/boot/system/apps/AirPrint --probe-ipp "10.0.2.2:${IPP_PORT}")"
  echo "$PROBE_OUT" | grep -q "Mock AirPrint Laser"
  echo "$PROBE_OUT" | grep -q "application/pdf"
}

case_daemon_ping_discover_spool_and_restart() {
  rm -rf "$AP_SOCK" "$AP_STATE" && mkdir -p "$AP_STATE"
  /boot/system/bin/renku-airprintd --socket "$AP_SOCK" --state-dir "$AP_STATE" \
    < /dev/null > /tmp/airprintd_e2e.log 2>&1 &
  DPID=$!
  echo "$DPID" > /tmp/airprintd_e2e.pid
  for _ in $(seq 1 30); do
    [ -S "$AP_SOCK" ] && break
    sleep 0.2
  done
  test -S "$AP_SOCK"
  test "$(/boot/system/apps/AirPrint --ipc-ping)" = "pong"

  if [ -n "$MDNS_PID" ]; then
    /boot/system/apps/AirPrint --ipc-discover | grep -q "Mock AirPrint Laser"
  fi

  ADD_OUT="$(/boot/system/apps/AirPrint --ipc-add-printer "10.0.2.2:${IPP_PORT}" --register-spool)"
  PRINTER_ID="$(echo "$ADD_OUT" | sed -n 's/.*id=\([^ ]*\).*/\1/p')"
  test -n "$PRINTER_ID"
  echo "$PRINTER_ID" > /tmp/airprint_e2e_id.txt
  /boot/system/apps/AirPrint --ipc-list-printers | grep -q "id=${PRINTER_ID}"

  SPOOL_DIR="/boot/home/config/settings/printers/Mock AirPrint Laser"
  test -d "$SPOOL_DIR"
  listattr "$SPOOL_DIR" | grep -q "Driver Name"
  catattr "Driver Name" "$SPOOL_DIR" | grep -q "AirPrint"

  # Restart daemon and assert printers.json persistence
  kill -TERM "$DPID" 2>/dev/null || true
  wait "$DPID" 2>/dev/null || true
  rm -f "$AP_SOCK"
  /boot/system/bin/renku-airprintd --socket "$AP_SOCK" --state-dir "$AP_STATE" \
    < /dev/null > /tmp/airprintd_e2e_2.log 2>&1 &
  echo "$!" > /tmp/airprintd_e2e.pid
  for _ in $(seq 1 30); do
    [ -S "$AP_SOCK" ] && break
    sleep 0.2
  done
  /boot/system/apps/AirPrint --ipc-list-printers | grep -q "id=${PRINTER_ID}"
}

case_multi_pdl_print_jobs() {
  PRINTER_ID="$(cat /tmp/airprint_e2e_id.txt)"
  /boot/system/apps/AirPrint --ipc-print-test "$PRINTER_ID" --format application/pdf
  /boot/system/apps/AirPrint --ipc-print-test "$PRINTER_ID" --format image/urf
  /boot/system/apps/AirPrint --ipc-print-test "$PRINTER_ID" --format image/pwg-raster --mono
  REP="$(curl -fsS "$REPORT_URL")"
  echo "$REP" | grep -q '"format": "application/pdf"'
  echo "$REP" | grep -q '"format": "image/urf"'
  echo "$REP" | grep -q '"format": "image/pwg-raster"'
}

case_job_hold_poll_cancel_and_clear() {
  PRINTER_ID="$(cat /tmp/airprint_e2e_id.txt)"
  curl -fsS -X POST -H "Content-Type: application/json" -d '{"hold_jobs":true}' "$MOCK_BASE/_mock/config" >/dev/null
  JOB_OUT="$(/boot/system/apps/AirPrint --ipc-print-test "$PRINTER_ID" --format application/pdf)"
  LOCAL_JOB_ID="$(echo "$JOB_OUT" | sed -n 's/.*local_id=\([0-9]*\).*/\1/p')"
  test -n "$LOCAL_JOB_ID"
  /boot/system/apps/AirPrint --ipc-jobs | grep -q "local_id=${LOCAL_JOB_ID}.*state=processing"
  /boot/system/apps/AirPrint --ipc-cancel-job "$LOCAL_JOB_ID"
  curl -fsS "$REPORT_URL" | grep -q '"cancellations": 1'
  /boot/system/apps/AirPrint --ipc-clear-jobs
  curl -fsS -X POST -H "Content-Type: application/json" -d '{"hold_jobs":false}' "$MOCK_BASE/_mock/config" >/dev/null
}

case_gui_live_daemon_printers_and_queue() {
  PRINTER_ID="$(cat /tmp/airprint_e2e_id.txt)"
  # Ensure live daemon is healthy and populate both a completed and an active job
  test -S "$AP_SOCK"
  test "$(/boot/system/apps/AirPrint --ipc-ping)" = "pong"
  /boot/system/apps/AirPrint --ipc-print-test "$PRINTER_ID" --format application/pdf >/dev/null
  curl -fsS -X POST -H "Content-Type: application/json" -d '{"hold_jobs":true}' "$MOCK_BASE/_mock/config" >/dev/null
  LIVE_JOB_OUT="$(/boot/system/apps/AirPrint --ipc-print-test "$PRINTER_ID" --format application/pdf)"
  LIVE_JOB_ID="$(echo "$LIVE_JOB_OUT" | sed -n 's/.*local_id=\([0-9]*\).*/\1/p')"
  test -n "$LIVE_JOB_ID"
  /boot/system/apps/AirPrint --ipc-jobs | grep -q "local_id=${LIVE_JOB_ID}.*state=processing"

  # Launch real AirPrint GUI connected to the live E2E daemon (NO --demo)
  for spec in \
    "airprint_live_printers:--light --locale en --tab printers" \
    "airprint_live_queue:--dark --locale en --tab queue"; do
    SHOT="${spec%%:*}"
    FLAGS="${spec#*:}"
    # shellcheck disable=SC2086
    RENKU_AIRPRINTD_SOCKET="$AP_SOCK" /boot/system/apps/AirPrint $FLAGS \
      < /dev/null > "/tmp/${SHOT}.log" 2>&1 &
    PID=$!
    e2e_wait_proc "apps/AirPrint" 15
    sleep 3
    e2e_screenshot "$SHOT"
    kill -0 "$PID"
    e2e_kill_app "apps/AirPrint"
    wait "$PID" 2>/dev/null || true
    ! grep -qi "panicked" "/tmp/${SHOT}.log"
  done

  # Verify daemon stayed healthy and clean up held job before TOFU tests
  test "$(/boot/system/apps/AirPrint --ipc-ping)" = "pong"
  /boot/system/apps/AirPrint --ipc-cancel-job "$LIVE_JOB_ID"
  /boot/system/apps/AirPrint --ipc-clear-jobs
  curl -fsS -X POST -H "Content-Type: application/json" -d '{"hold_jobs":false}' "$MOCK_BASE/_mock/config" >/dev/null
}

case_ipps_tofu_pin_and_cert_rotation_rejection() {
  ! /boot/system/apps/AirPrint --ipc-probe "10.0.2.2:${IPPS_PORT}" --tls --uuid e2e-ipps-1 > /tmp/ap_tofu_fail.log 2>&1
  IPPS_ADD="$(/boot/system/apps/AirPrint --ipc-add-printer "10.0.2.2:${IPPS_PORT}" --tls --trust-tofu --uuid e2e-ipps-1)"
  echo "$IPPS_ADD" | grep -qi "$IPPS_FP"
  /boot/system/apps/AirPrint --ipc-probe "10.0.2.2:${IPPS_PORT}" --tls --uuid e2e-ipps-1 | grep -q "pinned=true"
  curl -fsS -X POST "$MOCK_BASE/_mock/rotate-cert" >/dev/null
  ! /boot/system/apps/AirPrint --ipc-probe "10.0.2.2:${IPPS_PORT}" --tls --uuid e2e-ipps-1 > /tmp/ap_rot_fail.log 2>&1

  PRINTER_ID="$(cat /tmp/airprint_e2e_id.txt)"
  /boot/system/apps/AirPrint --ipc-remove-printer "$PRINTER_ID" --register-spool
  test ! -d "/boot/home/config/settings/printers/Mock AirPrint Laser"
}

case_gui_all_four_modes() {
  DPID="$(cat /tmp/airprintd_e2e.pid 2>/dev/null || true)"
  [ -n "$DPID" ] && kill -TERM "$DPID" 2>/dev/null || true
  unset RENKU_AIRPRINTD_SOCKET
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
}

e2e_run "Binaries, C++ Print Add-On & direct IPP 2.0 --probe-ipp" case_binaries_addon_and_probe
e2e_run "Daemon IPC ping, mDNS discover, BFS spool xattrs & restart persistence" case_daemon_ping_discover_spool_and_restart
e2e_run "Multi-PDL test-page printing (PDF, URF, PWG-Raster mono)" case_multi_pdl_print_jobs
e2e_run "Live job hold -> poll -> IPP Cancel-Job -> clear_completed_jobs" case_job_hold_poll_cancel_and_clear
e2e_run "Live GUI connected to renku-airprintd (discovered/saved printers & live queue)" case_gui_live_daemon_printers_and_queue
e2e_run "IPPS TLS TOFU pinning, cert-rotation mismatch rejection & spool removal" case_ipps_tofu_pin_and_cert_rotation_rejection
e2e_run "GUI Printers (FR), Queue (EN), TOFU (DE) & Empty (JA) views" case_gui_all_four_modes

[ -n "$MDNS_PID" ] && kill -TERM "$MDNS_PID" 2>/dev/null || true
