#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT_DIR"

DATA_DIR="$ROOT_DIR/data"
LOG_DIR="$ROOT_DIR/logs"
PY_PID_FILE="$DATA_DIR/python_engine.pid"
RUST_PID_FILE="$DATA_DIR/rust_engine.pid"
SUPERVISOR_PID_FILE="$DATA_DIR/supervisor.pid"

mkdir -p "$DATA_DIR" "$LOG_DIR"

log_info() {
  echo "[INFO] $*"
}

log_err() {
  echo "[ERROR] $*" >&2
}

# 1. Validate OS dependencies
for cmd in cargo rustc; do
  if ! command -v "$cmd" >/dev/null 2>&1; then
    log_err "Required dependency '$cmd' not found in PATH."
    exit 1
  fi
done

PYTHON_BIN=""
if command -v python3 >/dev/null 2>&1; then
  PYTHON_BIN="python3"
elif command -v python >/dev/null 2>&1; then
  PYTHON_BIN="python"
else
  log_err "Python 3.12+ (python3 or python) is required."
  exit 1
fi

log_info "Delta Trading Bot Starting"

# 2. Load and validate .env
if [[ ! -f "$ROOT_DIR/.env" ]]; then
  log_err "Missing .env file. Copy .env.example to .env and configure your Delta Exchange API keys."
  exit 1
fi

set -a
# shellcheck disable=SC1091
source "$ROOT_DIR/.env"
set +a
log_info "Environment Loaded (TRADING_MODE=${TRADING_MODE:-paper}, ALGO_MODE=${ALGO_MODE:-medium})"

ALGO_LC="$(echo "${ALGO_MODE:-medium}" | tr '[:upper:]' '[:lower:]')"
if [[ "$ALGO_LC" != "low" && "$ALGO_LC" != "medium" && "$ALGO_LC" != "high" && "$ALGO_LC" != "max_high" && "$ALGO_LC" != "ultra_high" && "$ALGO_LC" != "auto_select" ]]; then
  log_err "Invalid ALGO_MODE='${ALGO_MODE:-}'. Allowed values: low, medium, high, max_high, ultra_high, auto_select."
  exit 1
fi

# 3. Validate credentials & safety flags early
MODE_LC="$(echo "${TRADING_MODE:-paper}" | tr '[:upper:]' '[:lower:]')"
if [[ "$MODE_LC" != "backtest" ]]; then
  if [[ -z "${DELTA_API_KEY:-}" || -z "${DELTA_API_SECRET:-}" ]]; then
    log_err "DELTA_API_KEY and DELTA_API_SECRET must be set in .env for $MODE_LC mode."
    exit 1
  fi
fi

if [[ "$MODE_LC" == "live" && "${ENABLE_LIVE_TRADING:-false}" != "true" ]]; then
  log_err "TRADING_MODE=live requires ENABLE_LIVE_TRADING=true in .env."
  exit 1
fi

# 4. Prepare Python virtual environment & protobuf stubs
VENV_DIR="$ROOT_DIR/.venv"
if [[ ! -d "$VENV_DIR" ]]; then
  log_info "Creating Python virtual environment in .venv"
  "$PYTHON_BIN" -m venv "$VENV_DIR"
fi

if [[ -x "$VENV_DIR/bin/python" ]]; then
  VENV_PY="$VENV_DIR/bin/python"
else
  VENV_PY="$VENV_DIR/Scripts/python.exe"
fi

if ! "$VENV_PY" -c "import numpy, pandas, grpc, google.protobuf" >/dev/null 2>&1; then
  log_info "Installing Python dependencies..."
  "$VENV_PY" -m pip install --upgrade pip >/dev/null
  "$VENV_PY" -m pip install -e "$ROOT_DIR" >/dev/null
fi

# 5. Build Rust backend (release if available, fast incremental otherwise)
log_info "Building Rust Execution Engine..."
cargo build --release --bin delta-trading-bot
RUST_BIN="$ROOT_DIR/target/release/delta-trading-bot"
if [[ ! -x "$RUST_BIN" && -x "${RUST_BIN}.exe" ]]; then
  RUST_BIN="${RUST_BIN}.exe"
fi

# 6. Process supervisor & graceful cleanup
echo $$ > "$SUPERVISOR_PID_FILE"
SHUTTING_DOWN=0

cleanup() {
  SHUTTING_DOWN=1
  log_info "Initiating graceful shutdown..."
  if [[ -f "$RUST_PID_FILE" ]]; then
    local rpid
    rpid="$(cat "$RUST_PID_FILE" 2>/dev/null || true)"
    if [[ -n "$rpid" ]] && kill -0 "$rpid" 2>/dev/null; then
      kill -TERM "$rpid" 2>/dev/null || true
      wait "$rpid" 2>/dev/null || true
    fi
    rm -f "$RUST_PID_FILE"
  fi
  if [[ -f "$PY_PID_FILE" ]]; then
    local ppid
    ppid="$(cat "$PY_PID_FILE" 2>/dev/null || true)"
    if [[ -n "$ppid" ]] && kill -0 "$ppid" 2>/dev/null; then
      kill -TERM "$ppid" 2>/dev/null || true
      wait "$ppid" 2>/dev/null || true
    fi
    rm -f "$PY_PID_FILE"
  fi
  rm -f "$SUPERVISOR_PID_FILE"
}

trap cleanup INT TERM

start_python() {
  log_info "Starting Python Strategy Engine..."
  "$VENV_PY" "$ROOT_DIR/python-engine/main.py" >> "$LOG_DIR/python-engine.log" 2>&1 &
  echo $! > "$PY_PID_FILE"
}

start_python
sleep 2

# 7. Run Rust Engine (in backtest mode it exits on completion; in paper/live it supervises & recovers)
if [[ "$MODE_LC" == "backtest" ]]; then
  "$RUST_BIN"
  rc=$?
  cleanup
  exit "$rc"
fi

RESTART_COUNT=0
MAX_RESTARTS=5
while [[ "$SHUTTING_DOWN" -eq 0 ]]; do
  if [[ -f "$PY_PID_FILE" ]]; then
    ppid="$(cat "$PY_PID_FILE")"
    if ! kill -0 "$ppid" 2>/dev/null; then
      log_info "Python Strategy Engine stopped unexpectedly; restarting..."
      start_python
      sleep 2
    fi
  fi

  "$RUST_BIN" &
  rpid=$!
  echo "$rpid" > "$RUST_PID_FILE"

  set +e
  wait "$rpid"
  rc=$?
  set -e
  rm -f "$RUST_PID_FILE"

  if [[ "$SHUTTING_DOWN" -eq 1 || "$rc" -eq 0 ]]; then
    break
  fi

  # Exit code 2 = invalid configuration/safety violation -> do not loop
  if [[ "$rc" -eq 2 ]]; then
    log_err "Configuration or safety check failed (exit code 2). Aborting."
    cleanup
    exit 2
  fi

  RESTART_COUNT=$((RESTART_COUNT + 1))
  if [[ "$RESTART_COUNT" -gt "$MAX_RESTARTS" ]]; then
    log_err "Exceeded max restarts ($MAX_RESTARTS). Stopping safely."
    cleanup
    exit "$rc"
  fi

  log_info "Rust Execution Engine exited with code $rc; recovering in 5s (attempt $RESTART_COUNT/$MAX_RESTARTS)..."
  sleep 5
done

cleanup
