$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
Set-Location $RootDir

function Write-Step($msg) { Write-Host "[INFO] $msg" -ForegroundColor Cyan }
function Write-Ok($msg)   { Write-Host "[OK]   $msg" -ForegroundColor Green }
function Write-Warn($msg) { Write-Host "[WARN] $msg" -ForegroundColor Yellow }
function Write-Fail($msg) { Write-Host "[ERROR] $msg" -ForegroundColor Red }

function Refresh-SessionPath {
    $machinePath = [Environment]::GetEnvironmentVariable("Path", "Machine")
    $userPath    = [Environment]::GetEnvironmentVariable("Path", "User")
    $cargoBin    = Join-Path $env:USERPROFILE ".cargo\bin"
    $parts = @($machinePath, $userPath, $cargoBin) | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
    $env:Path = ($parts -join ";")
}

function Find-Python312 {
    if (Get-Command py -ErrorAction SilentlyContinue) {
        foreach ($verFlag in @("-3.13", "-3.12", "-3")) {
            try {
                $ok = & py $verFlag -c "import sys; print(1 if sys.version_info >= (3, 12) else 0)" 2>$null
                if ($LASTEXITCODE -eq 0 -and $ok.Trim() -eq "1") {
                    return @{ Bin = "py"; Args = @($verFlag) }
                }
            } catch {}
        }
    }
    if (Get-Command python -ErrorAction SilentlyContinue) {
        try {
            $ok = & python -c "import sys; print(1 if sys.version_info >= (3, 12) else 0)" 2>$null
            if ($LASTEXITCODE -eq 0 -and $ok.Trim() -eq "1") {
                return @{ Bin = "python"; Args = @() }
            }
        } catch {}
    }
    return $null
}

Write-Host "========================================================================" -ForegroundColor Cyan
Write-Host "  DELTA TRADING BOT - ONE-STEP INSTALL, UPDATE & TEST (WINDOWS)" -ForegroundColor Cyan
Write-Host "========================================================================" -ForegroundColor Cyan

# 1. Auto-install / update Rust toolchain (and MSVC Build Tools if missing)
$hasRust = (Get-Command rustc -ErrorAction SilentlyContinue) -and (Get-Command cargo -ErrorAction SilentlyContinue)
if (-not $hasRust) {
    Write-Warn "Rust toolchain not found. Attempting automatic installation..."
    if (Get-Command rustup -ErrorAction SilentlyContinue) {
        rustup toolchain install stable
        rustup default stable
    } elseif (Get-Command winget -ErrorAction SilentlyContinue) {
        Write-Step "Installing Rustup via winget..."
        winget install -e --id Rustlang.Rustup --accept-package-agreements --accept-source-agreements
        Refresh-SessionPath
        if (Get-Command rustup -ErrorAction SilentlyContinue) {
            rustup default stable
        }
    } else {
        $rustupExe = Join-Path $env:TEMP "rustup-init.exe"
        Write-Step "Downloading rustup-init.exe..."
        Invoke-WebRequest -Uri "https://win.rustup.rs/x86_64" -OutFile $rustupExe
        & $rustupExe -y
        Remove-Item $rustupExe -ErrorAction SilentlyContinue
        Refresh-SessionPath
    }
} elseif (Get-Command rustup -ErrorAction SilentlyContinue) {
    Write-Step "Updating Rust toolchain via rustup..."
    & rustup update stable
    if ($LASTEXITCODE -ne 0) {
        Write-Warn "rustup update returned exit code $LASTEXITCODE; continuing with installed Rust toolchain."
    }
}

foreach ($cmd in @("rustc", "cargo")) {
    if (-not (Get-Command $cmd -ErrorAction SilentlyContinue)) {
        Write-Fail "'$cmd' still not found in PATH. Install Rust (with MSVC C++ Build Tools) from https://rustup.rs and retry."
        exit 1
    }
}
Write-Ok "Rust toolchain: $(rustc --version)"
Write-Ok "Cargo: $(cargo --version)"

# 2. Auto-install / check Python 3.12+
$pyFound = Find-Python312
if (-not $pyFound -and (Get-Command winget -ErrorAction SilentlyContinue)) {
    Write-Warn "Python 3.12+ not found. Installing Python 3.12 via winget..."
    winget install -e --id Python.Python.3.12 --accept-package-agreements --accept-source-agreements
    Refresh-SessionPath
    $pyFound = Find-Python312
}

if (-not $pyFound) {
    Write-Fail "Python 3.12+ is required. Install Python 3.12+ from https://www.python.org/downloads/ and retry."
    exit 1
}
$SysPython = $pyFound.Bin
$SysPythonArgs = $pyFound.Args
$pyVer = & $SysPython @SysPythonArgs --version
Write-Ok "Python: $pyVer"

# 3. Ensure runtime directories & .env template
New-Item -ItemType Directory -Force -Path (Join-Path $RootDir "data"), (Join-Path $RootDir "logs") | Out-Null
$EnvFile = Join-Path $RootDir ".env"
$EnvExample = Join-Path $RootDir ".env.example"
if (-not (Test-Path $EnvFile) -and (Test-Path $EnvExample)) {
    Copy-Item $EnvExample $EnvFile
    Write-Warn "Created .env from .env.example. Fill DELTA_API_KEY and DELTA_API_SECRET in .env before starting LIVE/PAPER mode."
} elseif (Test-Path $EnvFile) {
    Write-Ok "Existing .env preserved."
}

# 4. Create/update Python virtual environment & install/upgrade runtime + dev/test deps
$VenvDir = Join-Path $RootDir ".venv"
$VenvPy  = Join-Path $VenvDir "Scripts\python.exe"

if (-not (Test-Path $VenvPy)) {
    Write-Step "Creating Python virtual environment in .venv..."
    & $SysPython @SysPythonArgs -m venv $VenvDir
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

Write-Step "Installing/updating Python engine and dev/test dependencies (.[dev])..."
& $VenvPy -m pip install --upgrade pip setuptools wheel
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

& $VenvPy -m pip install --upgrade -e "$RootDir[dev]"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

# 5. Generate Python gRPC protobuf stubs & verify imports
Write-Step "Generating/verifying Python protobuf gRPC stubs..."
$prevPyPath = $env:PYTHONPATH
$env:PYTHONPATH = Join-Path $RootDir "python-engine"
try {
    & $VenvPy -c "from communication.proto_gen import ensure_proto_compiled; ensure_proto_compiled()"
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    & $VenvPy -c "import numpy, pandas, grpc, pydantic, google.protobuf; from communication import trading_engine_pb2, trading_engine_pb2_grpc; print('Python imports OK')"
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
} finally {
    if ($null -eq $prevPyPath) {
        Remove-Item Env:PYTHONPATH -ErrorAction SilentlyContinue
    } else {
        $env:PYTHONPATH = $prevPyPath
    }
}
Write-Ok "Python environment and protobuf stubs verified."

# 6. Build Rust release binary (block cleanly if binary is currently running & locked)
if (Get-Process -Name "delta-trading-bot" -ErrorAction SilentlyContinue) {
    Write-Fail "delta-trading-bot is currently running (binary locked on Windows). Run .\scripts\stop.ps1 first, then re-run .\scripts\install.ps1."
    exit 1
}

Write-Step "Building Rust Execution Engine (--release)..."
cargo build --release --bin delta-trading-bot
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Write-Ok "Rust release binary built successfully."

# 7. Run all Python and Rust tests
Write-Step "Running Python test suite (pytest)..."
& $VenvPy -m pytest -v
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Write-Ok "All Python tests passed."

Write-Step "Running Rust unit & integration tests (cargo test)..."
cargo test
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Write-Ok "All Rust tests passed."

Write-Host ""
Write-Host "========================================================================" -ForegroundColor Green
Write-Host "  SETUP, UPDATE & ALL TESTS COMPLETED SUCCESSFULLY!" -ForegroundColor Green
Write-Host "========================================================================" -ForegroundColor Green
Write-Host "Next steps:"
Write-Host "  1. Check/update API keys & settings in .env"
Write-Host "  2. Start bot  : .\scripts\run.ps1"
Write-Host "  3. Check live : .\scripts\status.ps1"
Write-Host "  4. Stop bot   : .\scripts\stop.ps1"
Write-Host "========================================================================"
