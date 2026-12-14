#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT_DIR"

PYTHON_BIN=""
if [[ -x "$ROOT_DIR/.venv/bin/python" ]]; then
  PYTHON_BIN="$ROOT_DIR/.venv/bin/python"
elif [[ -x "$ROOT_DIR/.venv/Scripts/python.exe" ]]; then
  PYTHON_BIN="$ROOT_DIR/.venv/Scripts/python.exe"
elif command -v python3 >/dev/null 2>&1; then
  PYTHON_BIN="python3"
elif command -v python >/dev/null 2>&1; then
  PYTHON_BIN="python"
else
  echo "[ERROR] Python is required to run status scan." >&2
  exit 1
fi

check_proc() {
  local name="$1"
  local pid_file="$2"
  local pid=""
  if [[ -f "$pid_file" ]]; then
    pid="$(cat "$pid_file" 2>/dev/null || true)"
  fi
  if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
    echo "${name}=RUNNING(PID:${pid})"
  elif command -v pgrep >/dev/null 2>&1 && pgrep -f "$name" >/dev/null 2>&1; then
    echo "${name}=RUNNING"
  elif command -v tasklist.exe >/dev/null 2>&1 && MSYS_NO_PATHCONV=1 tasklist.exe /FI "IMAGENAME eq ${name}.exe" 2>/dev/null | grep -qi "${name}.exe"; then
    echo "${name}=RUNNING"
  else
    echo "${name}=STOPPED"
  fi
}

RUST_STAT="$(check_proc "delta-trading-bot" "$ROOT_DIR/data/rust_engine.pid")"
PY_STAT="$(check_proc "python-engine" "$ROOT_DIR/data/python_engine.pid")"
if [[ "$PY_STAT" == "python-engine=STOPPED" && -f "$ROOT_DIR/data/python_engine.pid" ]] && command -v tasklist.exe >/dev/null 2>&1; then
  py_win_pid="$(tr -d '\r\n ' < "$ROOT_DIR/data/python_engine.pid" 2>/dev/null || true)"
  if [[ -n "$py_win_pid" ]] && MSYS_NO_PATHCONV=1 tasklist.exe /FI "PID eq $py_win_pid" 2>/dev/null | grep -q "$py_win_pid"; then
    PY_STAT="python-engine=RUNNING(PID:${py_win_pid})"
  fi
fi
export BOT_PROCESS_STATUS="$RUST_STAT | $PY_STAT"

"$PYTHON_BIN" "scripts/status_report.py"
