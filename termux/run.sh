#!/data/data/com.termux/files/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

DATA_DIR="$ROOT_DIR/data"
LOG_DIR="$ROOT_DIR/logs"
PY_PID_FILE="$DATA_DIR/python_engine.pid"
RUST_PID_FILE="$DATA_DIR/rust_engine.pid"
SUPERVISOR_PID_FILE="$DATA_DIR/supervisor.pid"

mkdir -p "$DATA_DIR" "$LOG_DIR"

log_info() { echo "[INFO] $*"; }
log_warn() { echo "[WARN] $*"; }
log_err()  { echo "[ERROR] $*" >&2; }

FOREGROUND=0
REBUILD=0
for arg in "$@"; do
  case "$arg" in
    --fg|--foreground) FOREGROUND=1 ;;
    --rebuild) REBUILD=1 ;;
    --supervisor-internal) FOREGROUND=2 ;;
    *)
      log_err "Unknown option: $arg (supported: --fg, --rebuild)"
      exit 1
      ;;
  esac
done

# 1. Prevent duplicate supervisor/bot instances
if [[ "$FOREGROUND" -ne 2 ]]; then
  for pf in "$RUST_PID_FILE" "$SUPERVISOR_PID_FILE"; do
    if [[ -f "$pf" ]]; then
      old_pid="$(cat "$pf" 2>/dev/null || true)"
      if [[ -n "$old_pid" ]] && kill -0 "$old_pid" 2>/dev/null; then
        log_err "Bot is already running (PID $old_pid). Run ./termux/status.sh or ./termux/stop.sh first."
        exit 1
      fi
      rm -f "$pf"
    fi
  done
fi

# 2. Validate .env and trading safety flags
if [[ ! -f "$ROOT_DIR/.env" ]]; then
  log_err "Missing .env file. Copy .env.example to .env and configure your Delta Exchange API keys."
  exit 1
fi

set -a
# shellcheck disable=SC1091
source "$ROOT_DIR/.env"
set +a

ALGO_LC="$(echo "${ALGO_MODE:-medium}" | tr '[:upper:]' '[:lower:]')"
if [[ "$ALGO_LC" != "low" && "$ALGO_LC" != "medium" && "$ALGO_LC" != "high" && "$ALGO_LC" != "max_high" && "$ALGO_LC" != "ultra_high" && "$ALGO_LC" != "auto_select" ]]; then
  log_err "Invalid ALGO_MODE='${ALGO_MODE:-}'. Allowed values: low, medium, high, max_high, ultra_high, auto_select."
  exit 1
fi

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

# 3. Validate Python venv & Rust release binary
VENV_PY="$ROOT_DIR/.venv/bin/python"
if [[ ! -x "$VENV_PY" ]]; then
  log_err "Python venv missing at $VENV_PY. Run ./termux/install.sh first."
  exit 1
fi

RUST_BIN="$ROOT_DIR/target/release/delta-trading-bot"
if [[ "$REBUILD" -eq 1 || ! -x "$RUST_BIN" ]]; then
  log_info "Building Rust Execution Engine (--release)..."
  cargo build --release --bin delta-trading-bot
fi

# 4. In default Termux mode, launch supervisor in background so single-tab workflow works
if [[ "$FOREGROUND" -eq 0 && "$MODE_LC" != "backtest" ]]; then
  log_info "Delta Trading Bot Starting in Termux background mode (TRADING_MODE=$MODE_LC, ALGO_MODE=$ALGO_LC)..."
  if command -v termux-wake-lock >/dev/null 2>&1; then
    termux-wake-lock || true
    log_info "Termux wake lock acquired."
  else
    log_warn "termux-wake-lock not found; keep Termux active or install Termux:API to prevent Android sleep."
  fi

  nohup "$ROOT_DIR/termux/run.sh" --supervisor-internal >> "$LOG_DIR/supervisor.log" 2>&1 &
  sup_pid=$!
  echo "$sup_pid" > "$SUPERVISOR_PID_FILE"
  sleep 3

  if kill -0 "$sup_pid" 2>/dev/null; then
    log_ok_msg="Bot started in background (Supervisor PID $sup_pid)."
    echo "[OK]   $log_ok_msg"
    echo "[INFO] Check live status : ./termux/status.sh"
    echo "[INFO] Watch logs        : tail -f logs/delta-bot.log.$(date +%Y-%m-%d)"
    echo "[INFO] Stop gracefully   : ./termux/stop.sh"
    exit 0
  else
    log_err "Bot supervisor exited immediately. Check logs/supervisor.log and logs/python-engine.log."
    exit 1
  fi
fi

# 5. Supervisor execution (foreground or internal background child)
echo $$ > "$SUPERVISOR_PID_FILE"
SHUTTING_DOWN=0

if [[ "$FOREGROUND" -eq 1 ]] && command -v termux-wake-lock >/dev/null 2>&1; then
  termux-wake-lock || true
fi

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
  if command -v termux-wake-unlock >/dev/null 2>&1; then
    termux-wake-unlock || true
  fi
}

trap cleanup INT TERM

start_python() {
  log_info "Starting Python Strategy Engine..."
  "$VENV_PY" "$ROOT_DIR/python-engine/main.py" >> "$LOG_DIR/python-engine.log" 2>&1 &
  echo $! > "$PY_PID_FILE"
}

start_python
sleep 2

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
    ppid="$(cat "$PY_PID_FILE" 2>/dev/null || true)"
    if [[ -n "$ppid" ]] && ! kill -0 "$ppid" 2>/dev/null; then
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
