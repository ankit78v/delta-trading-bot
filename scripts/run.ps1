$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
Set-Location $RootDir

if (-not (Test-Path ".env")) {
    Write-Error "Missing .env file. Copy .env.example to .env and configure your Delta Exchange API keys."
    exit 1
}

Get-Content ".env" | ForEach-Object {
    if ($_ -match '^\s*([^#][^=]*)\s*=\s*(.*)\s*$') {
        [Environment]::SetEnvironmentVariable($matches[1].Trim(), $matches[2].Trim(), "Process")
    }
}

New-Item -ItemType Directory -Force -Path "data", "logs" | Out-Null

if (-not (Test-Path ".venv")) {
    Write-Host "[INFO] Creating Python virtual environment..."
    py -m venv .venv
}

$VenvPy = Join-Path $RootDir ".venv\Scripts\python.exe"
& $VenvPy -c "import numpy, pandas, grpc, google.protobuf" 2>$null
if ($LASTEXITCODE -ne 0) {
    Write-Host "[INFO] Installing Python dependencies..."
    & $VenvPy -m pip install --upgrade pip
    & $VenvPy -m pip install -e $RootDir
}

Write-Host "[INFO] Building Rust Execution Engine..."
cargo build --release --bin delta-trading-bot
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

# Ensure no stale orphaned python-engine process is holding gRPC port 50051
$stalePy = Get-CimInstance Win32_Process -Filter "Name='python.exe'" -ErrorAction SilentlyContinue |
    Where-Object { $_.CommandLine -match 'python-engine' }
foreach ($sp in $stalePy) {
    Stop-Process -Id ([int]$sp.ProcessId) -Force -ErrorAction SilentlyContinue
}

Write-Host "[INFO] Starting Python Strategy Engine..."
$PyProc = Start-Process -FilePath $VenvPy -ArgumentList "python-engine\main.py" -RedirectStandardOutput "logs\python-engine.log" -RedirectStandardError "logs\python-engine-err.log" -PassThru -NoNewWindow
$PyProc.Id | Out-File -Encoding ascii "data\python_engine.pid"

Start-Sleep -Seconds 2

try {
    & (Join-Path $RootDir "target\release\delta-trading-bot.exe")
} finally {
    if ($PyProc -and $PyProc.Id) {
        $children = Get-CimInstance Win32_Process -Filter "ParentProcessId=$($PyProc.Id)" -ErrorAction SilentlyContinue
        foreach ($ch in $children) {
            Stop-Process -Id ([int]$ch.ProcessId) -Force -ErrorAction SilentlyContinue
        }
        Stop-Process -Id $PyProc.Id -Force -ErrorAction SilentlyContinue
    }
    Remove-Item "data\python_engine.pid" -ErrorAction SilentlyContinue
}
