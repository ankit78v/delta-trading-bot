#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT_DIR"

log_info()  { echo "[INFO] $*"; }
log_ok()    { echo "[OK]   $*"; }
log_warn()  { echo "[WARN] $*"; }
log_err()   { echo "[ERROR] $*" >&2; }

echo "========================================================================"
echo "  DELTA TRADING BOT - ONE-STEP INSTALL, UPDATE & TEST (UNIX)"
echo "========================================================================"

SUDO=""
if [[ "${EUID:-$(id -u)}" -ne 0 ]] && command -v sudo >/dev/null 2>&1; then
  SUDO="sudo"
fi

# 1. Auto-install / update OS build & runtime dependencies (C compiler, curl, OpenSSL, Protobuf, Python)
install_or_update_os_deps() {
  if command -v apt-get >/dev/null 2>&1; then
    log_info "Updating apt package index and installing/upgrading system dependencies..."
    $SUDO apt-get update -y
    $SUDO apt-get install -y --only-upgrade build-essential pkg-config libssl-dev protobuf-compiler curl git python3 python3-venv python3-pip 2>/dev/null || true
    $SUDO apt-get install -y build-essential pkg-config libssl-dev protobuf-compiler curl git python3 python3-venv python3-pip
  elif command -v dnf >/dev/null 2>&1; then
    log_info "Installing/upgrading system dependencies via dnf..."
    $SUDO dnf install -y gcc gcc-c++ make pkgconfig openssl-devel protobuf-compiler curl git python3 python3-pip
    $SUDO dnf upgrade -y gcc gcc-c++ make pkgconfig openssl-devel protobuf-compiler curl python3 python3-pip || true
  elif command -v yum >/dev/null 2>&1; then
    log_info "Installing/upgrading system dependencies via yum..."
    $SUDO yum install -y gcc gcc-c++ make pkgconfig openssl-devel protobuf-compiler curl git python3 python3-pip
  elif command -v pacman >/dev/null 2>&1; then
    log_info "Installing/upgrading system dependencies via pacman..."
    $SUDO pacman -Syu --noconfirm --needed base-devel pkgconf openssl protobuf curl git python python-pip
  elif command -v apk >/dev/null 2>&1; then
    log_info "Installing/upgrading system dependencies via apk..."
    $SUDO apk update
    $SUDO apk add --upgrade build-base pkgconf openssl-dev protobuf curl git python3 py3-pip
  elif command -v brew >/dev/null 2>&1; then
    log_info "Installing/upgrading system dependencies via Homebrew..."
    brew update || true
    brew install pkg-config openssl protobuf python@3.12 || true
    brew upgrade pkg-config openssl protobuf python@3.12 || true
  else
    log_warn "No supported package manager detected; assuming system C/Python/OpenSSL dependencies are installed."
  fi
}

install_or_update_os_deps

# 2. Auto-install / update Rust toolchain
if [[ -f "$HOME/.cargo/env" ]]; then
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
fi

if ! command -v rustc >/dev/null 2>&1 || ! command -v cargo >/dev/null 2>&1; then
  if command -v rustup >/dev/null 2>&1; then
    log_info "Installing stable Rust toolchain via rustup..."
    rustup toolchain install stable
    rustup default stable
  elif command -v curl >/dev/null 2>&1; then
    log_info "Installing Rust toolchain via rustup.rs..."
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
    # shellcheck disable=SC1091
    source "$HOME/.cargo/env"
  else
    log_err "Rust ('rustc'/'cargo') not found and 'curl' is unavailable. Install Rust from https://rustup.rs and retry."
    exit 1
  fi
elif command -v rustup >/dev/null 2>&1; then
  log_info "Updating Rust toolchain via rustup..."
  rustup update stable || log_warn "rustup update failed; continuing with installed toolchain."
fi

log_ok "Rust toolchain: $(rustc --version)"
log_ok "Cargo: $(cargo --version)"

if [[ "$(uname -s)" == "Linux" ]] && ! command -v cc >/dev/null 2>&1 && ! command -v gcc >/dev/null 2>&1; then
  log_err "C compiler/linker ('cc' or 'gcc') not found even after OS dependency check."
  exit 1
fi

# 3. Check Python 3.12+ (auto-install via uv/pyenv/brew if needed)
find_python312() {
  for cand in python3.13 python3.12 python3 python /opt/homebrew/opt/python@3.12/bin/python3.12 /usr/local/bin/python3.12; do
    if command -v "$cand" >/dev/null 2>&1; then
      if "$cand" -c "import sys; raise SystemExit(0 if sys.version_info >= (3, 12) else 1)" >/dev/null 2>&1; then
        echo "$cand"
        return 0
      fi
    fi
  done
  return 1
}

PYTHON_BIN="$(find_python312 || true)"
if [[ -z "$PYTHON_BIN" ]]; then
  log_warn "Python 3.12+ not found in PATH; attempting automatic install via uv..."
  if ! command -v uv >/dev/null 2>&1 && command -v curl >/dev/null 2>&1; then
    curl -LsSf https://astral.sh/uv/install.sh | sh
    export PATH="$HOME/.local/bin:$HOME/.cargo/bin:$PATH"
  fi
  if command -v uv >/dev/null 2>&1; then
    uv python install 3.12
    PYTHON_BIN="$(uv python find 3.12 || true)"
  fi
fi

if [[ -z "$PYTHON_BIN" ]]; then
  log_err "Python 3.12+ is required. Install Python 3.12+ (with venv & pip) and retry."
  exit 1
fi
log_ok "Python: $($PYTHON_BIN --version)"

# 4. Ensure runtime directories & .env template
mkdir -p "$ROOT_DIR/data" "$ROOT_DIR/logs"
if [[ ! -f "$ROOT_DIR/.env" && -f "$ROOT_DIR/.env.example" ]]; then
  cp "$ROOT_DIR/.env.example" "$ROOT_DIR/.env"
  log_warn "Created .env from .env.example. Fill DELTA_API_KEY and DELTA_API_SECRET in .env before starting LIVE/PAPER mode."
elif [[ -f "$ROOT_DIR/.env" ]]; then
  log_ok "Existing .env preserved."
fi

# 5. Create/update Python virtual environment & install/upgrade runtime + test deps
VENV_DIR="$ROOT_DIR/.venv"
if [[ ! -d "$VENV_DIR" ]]; then
  log_info "Creating Python virtual environment in .venv..."
  "$PYTHON_BIN" -m venv "$VENV_DIR"
fi

if [[ -x "$VENV_DIR/bin/python" ]]; then
  VENV_PY="$VENV_DIR/bin/python"
else
  VENV_PY="$VENV_DIR/Scripts/python.exe"
fi

log_info "Installing/updating Python engine and dev/test dependencies (.[dev])..."
"$VENV_PY" -m pip install --upgrade pip setuptools wheel
"$VENV_PY" -m pip install --upgrade -e "$ROOT_DIR[dev]"

# 6. Generate Python gRPC protobuf stubs & verify imports
log_info "Generating/verifying Python protobuf gRPC stubs..."
PYTHONPATH="$ROOT_DIR/python-engine" "$VENV_PY" -c "from communication.proto_gen import ensure_proto_compiled; ensure_proto_compiled()"
PYTHONPATH="$ROOT_DIR/python-engine" "$VENV_PY" -c "import numpy, pandas, grpc, pydantic, google.protobuf; from communication import trading_engine_pb2, trading_engine_pb2_grpc; print('Python imports OK')"
log_ok "Python environment and protobuf stubs verified."

# 7. Ensure Unix helper scripts are executable
chmod +x "$ROOT_DIR/install.sh" "$ROOT_DIR/run.sh" "$ROOT_DIR/status.sh" "$ROOT_DIR/stop.sh" 2>/dev/null || true

# 8. Build Rust release binary
log_info "Building Rust Execution Engine (--release)..."
cargo build --release --bin delta-trading-bot
log_ok "Rust release binary built successfully."

# 9. Run all Python and Rust tests
log_info "Running Python test suite (pytest)..."
"$VENV_PY" -m pytest -v
log_ok "All Python tests passed."

log_info "Running Rust unit & integration tests (cargo test)..."
cargo test
log_ok "All Rust tests passed."

echo ""
echo "========================================================================"
echo "  SETUP, UPDATE & ALL TESTS COMPLETED SUCCESSFULLY!"
echo "========================================================================"
echo "Next steps:"
echo "  1. Check/update API keys & settings in .env"
echo "  2. Start bot  : ./run.sh"
echo "  3. Check live : ./status.sh"
echo "  4. Stop bot   : ./stop.sh"
echo "========================================================================"
