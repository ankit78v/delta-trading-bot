#!/data/data/com.termux/files/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

PYTHON_BIN=""
if [[ -x "$ROOT_DIR/.venv/bin/python" ]]; then
  PYTHON_BIN="$ROOT_DIR/.venv/bin/python"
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
    pid="$(tr -d '\r\n ' < "$pid_file" 2>/dev/null || true)"
  fi
  if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
    echo "${name}=RUNNING(PID:${pid})"
  elif command -v pgrep >/dev/null 2>&1 && pgrep -f "$name" >/dev/null 2>&1; then
    echo "${name}=RUNNING"
  else
    echo "${name}=STOPPED"
  fi
}

RUST_STAT="$(check_proc "delta-trading-bot" "$ROOT_DIR/data/rust_engine.pid")"
PY_STAT="$(check_proc "python-engine" "$ROOT_DIR/data/python_engine.pid")"
SUP_STAT="$(check_proc "supervisor" "$ROOT_DIR/data/supervisor.pid")"
export BOT_PROCESS_STATUS="$RUST_STAT | $PY_STAT | $SUP_STAT"

"$PYTHON_BIN" "$ROOT_DIR/scripts/status_report.py"
