#!/data/data/com.termux/files/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DATA_DIR="$ROOT_DIR/data"

echo "[INFO] Stopping Delta Trading Bot gracefully (preserving open positions and exchange protective orders)..."

stop_pid_file() {
  local pid_file="$1"
  local name="$2"
  if [[ -f "$pid_file" ]]; then
    local pid
    pid="$(tr -d '\r\n ' < "$pid_file" 2>/dev/null || true)"
    if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
      echo "[INFO] Sending SIGTERM to $name (PID $pid)"
      kill -TERM "$pid" 2>/dev/null || true
      for _ in $(seq 1 20); do
        if ! kill -0 "$pid" 2>/dev/null; then
          break
        fi
        sleep 0.5
      done
      if kill -0 "$pid" 2>/dev/null; then
        echo "[WARN] $name did not exit within 10s, sending SIGKILL"
        kill -KILL "$pid" 2>/dev/null || true
      fi
    fi
    rm -f "$pid_file"
  fi
}

# Stop Rust first so it gracefully closes WebSockets & persists state, then supervisor, then Python
stop_pid_file "$DATA_DIR/rust_engine.pid" "Rust Execution Engine"
stop_pid_file "$DATA_DIR/supervisor.pid" "Process Supervisor"
stop_pid_file "$DATA_DIR/python_engine.pid" "Python Strategy Engine"

if command -v termux-wake-unlock >/dev/null 2>&1; then
  termux-wake-unlock || true
fi

echo "[INFO] Delta Trading Bot stopped safely."
