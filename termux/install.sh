#!/data/data/com.termux/files/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

log_info()  { echo "[INFO] $*"; }
log_ok()    { echo "[OK]   $*"; }
log_warn()  { echo "[WARN] $*"; }
log_err()   { echo "[ERROR] $*" >&2; }

echo "========================================================================"
echo "  DELTA TRADING BOT - TERMUX (ANDROID) INSTALL, UPDATE & TEST"
echo "========================================================================"

if [[ -z "${PREFIX:-}" || "$PREFIX" != *"com.termux"* ]]; then
  log_warn "PREFIX does not look like Termux ($PREFIX). Continuing anyway..."
fi

# 1. Install and upgrade Termux system packages (Rust, C/C++ toolchain, OpenSSL, Protobuf, Python)
if command -v pkg >/dev/null 2>&1; then
  log_info "Updating and upgrading Termux packages..."
  pkg update -y
  pkg upgrade -y -o Dpkg::Options::="--force-confnew" || pkg upgrade -y || log_warn "pkg upgrade hit a prompt/warning; continuing..."
  pkg install -y rust clang make cmake pkg-config openssl protobuf python binutils libexpat

  # Install/upgrade prebuilt Termux Python scientific/gRPC & wake-lock packages when available
  for opt_pkg in python-numpy python-pandas python-grpcio termux-api; do
    if pkg show "$opt_pkg" >/dev/null 2>&1; then
      pkg install -y "$opt_pkg" || log_warn "Could not install optional $opt_pkg via pkg; continuing."
    fi
  done
else
  log_warn "'pkg' command not found; assuming dependencies are already installed."
fi

for cmd in rustc cargo clang; do
  if ! command -v "$cmd" >/dev/null 2>&1; then
    log_err "'$cmd' not found in PATH. Run: pkg install -y rust clang"
    exit 1
  fi
done
log_ok "Rust toolchain: $(rustc --version)"
log_ok "Cargo: $(cargo --version)"

# 2. Check Python 3.12+
PYTHON_BIN=""
for cand in python3 python; do
  if command -v "$cand" >/dev/null 2>&1; then
    if "$cand" -c "import sys; raise SystemExit(0 if sys.version_info >= (3, 12) else 1)" >/dev/null 2>&1; then
      PYTHON_BIN="$cand"
      break
    fi
  fi
done

if [[ -z "$PYTHON_BIN" ]]; then
  log_err "Python 3.12+ is required in Termux. Run: pkg install -y python"
  exit 1
fi
log_ok "Python: $($PYTHON_BIN --version)"

# 3. Ensure runtime directories & .env template
mkdir -p "$ROOT_DIR/data" "$ROOT_DIR/logs"
if [[ ! -f "$ROOT_DIR/.env" && -f "$ROOT_DIR/.env.example" ]]; then
  cp "$ROOT_DIR/.env.example" "$ROOT_DIR/.env"
  log_warn "Created .env from .env.example. Fill DELTA_API_KEY and DELTA_API_SECRET in .env before starting LIVE/PAPER mode."
elif [[ -f "$ROOT_DIR/.env" ]]; then
  log_ok "Existing .env preserved."
fi

# 4. Create/update Python virtual environment (reuse Termux system-site-packages when present)
VENV_DIR="$ROOT_DIR/.venv"
if [[ ! -d "$VENV_DIR" ]]; then
  log_info "Creating Python virtual environment in .venv (--system-site-packages)..."
  "$PYTHON_BIN" -m venv --system-site-packages "$VENV_DIR"
fi

VENV_PY="$VENV_DIR/bin/python"
if [[ ! -x "$VENV_PY" ]]; then
  log_err "Virtualenv python not found at $VENV_PY"
  exit 1
fi

log_info "Installing/updating Python engine and dev/test dependencies (.[dev])..."
"$VENV_PY" -m pip install --upgrade pip setuptools wheel
"$VENV_PY" -m pip install --upgrade -e "$ROOT_DIR[dev]"

# 5. Generate Python gRPC protobuf stubs & verify imports
log_info "Generating/verifying Python protobuf gRPC stubs..."
PYTHONPATH="$ROOT_DIR/python-engine" "$VENV_PY" -c "from communication.proto_gen import ensure_proto_compiled; ensure_proto_compiled()"
PYTHONPATH="$ROOT_DIR/python-engine" "$VENV_PY" -c "import numpy, pandas, grpc, pydantic, google.protobuf; from communication import trading_engine_pb2, trading_engine_pb2_grpc; print('Python imports OK')"
log_ok "Python environment and protobuf stubs verified."

# 6. Mark Termux helper scripts executable
chmod +x "$ROOT_DIR/termux/install.sh" "$ROOT_DIR/termux/run.sh" "$ROOT_DIR/termux/status.sh" "$ROOT_DIR/termux/stop.sh" 2>/dev/null || true

# 7. Build Rust release binary (cap parallel jobs on mobile to avoid OOM)
if [[ -z "${CARGO_BUILD_JOBS:-}" ]]; then
  CPU_COUNT="$(nproc 2>/dev/null || echo 2)"
  if [[ "$CPU_COUNT" -gt 4 ]]; then
    export CARGO_BUILD_JOBS=4
  else
    export CARGO_BUILD_JOBS="$CPU_COUNT"
  fi
fi
log_info "Building Rust Execution Engine (--release, jobs=$CARGO_BUILD_JOBS)..."
cargo build --release --bin delta-trading-bot
log_ok "Rust release binary built successfully."

# 8. Run all Python and Rust tests
log_info "Running Python test suite (pytest)..."
"$VENV_PY" -m pytest -v
log_ok "All Python tests passed."

log_info "Running Rust unit & integration tests (cargo test)..."
cargo test
log_ok "All Rust tests passed."

echo ""
echo "========================================================================"
echo "  TERMUX SETUP, UPDATE & ALL TESTS COMPLETED SUCCESSFULLY!"
echo "========================================================================"
echo "Next steps:"
echo "  1. Check/update API keys & settings in .env"
echo "  2. Disable Android battery optimization for Termux (unrestricted)"
echo "  3. Start bot  : ./termux/run.sh"
echo "  4. Check live : ./termux/status.sh"
echo "  5. Stop bot   : ./termux/stop.sh"
echo "========================================================================"
