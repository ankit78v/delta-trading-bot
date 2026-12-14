$ErrorActionPreference = "SilentlyContinue"

$RootDir = Split-Path -Parent $PSScriptRoot
Set-Location $RootDir

$VenvPy = Join-Path $RootDir ".venv\Scripts\python.exe"
if (Test-Path $VenvPy) {
    $PythonBin = $VenvPy
} elseif (Get-Command py -ErrorAction SilentlyContinue) {
    $PythonBin = "py"
} elseif (Get-Command python -ErrorAction SilentlyContinue) {
    $PythonBin = "python"
} else {
    Write-Error "[ERROR] Python is required to run status scan."
    exit 1
}

$RustProc = Get-Process -Name "delta-trading-bot" -ErrorAction SilentlyContinue | Select-Object -First 1
$PyPidFile = Join-Path $RootDir "data\python_engine.pid"
$PyProc = $null
if (Test-Path $PyPidFile) {
    $pyPid = (Get-Content $PyPidFile | Select-Object -First 1).Trim()
    if ($pyPid) {
        $PyProc = Get-Process -Id ([int]$pyPid) -ErrorAction SilentlyContinue
    }
}
if (-not $PyProc) {
    $PyProc = Get-CimInstance Win32_Process -Filter "Name='python.exe'" -ErrorAction SilentlyContinue |
        Where-Object { $_.CommandLine -match 'python-engine' } |
        Select-Object -First 1
}

$rustStatus = if ($RustProc) { "delta-trading-bot=RUNNING(PID:$($RustProc.Id),CPU:$([math]::Round($RustProc.CPU,2))s)" } else { "delta-trading-bot=STOPPED" }
$pyPidOut = if ($PyProc.Id) { $PyProc.Id } elseif ($PyProc.ProcessId) { $PyProc.ProcessId } else { $null }
$pyStatus = if ($pyPidOut) { "python-engine=RUNNING(PID:$pyPidOut)" } else { "python-engine=STOPPED" }

$env:BOT_PROCESS_STATUS = "$rustStatus | $pyStatus"
& $PythonBin (Join-Path $RootDir "scripts\status_report.py")
Remove-Item Env:BOT_PROCESS_STATUS -ErrorAction SilentlyContinue
