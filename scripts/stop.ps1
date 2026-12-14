$ErrorActionPreference = "SilentlyContinue"

$RootDir = Split-Path -Parent $PSScriptRoot
$PyPidFile = Join-Path $RootDir "data\python_engine.pid"
$RustPidFile = Join-Path $RootDir "data\rust_engine.pid"

function Stop-ProcessTree {
    param([int]$TargetPid)
    if ($TargetPid -le 0 -or $TargetPid -eq $PID) { return }
    $children = Get-CimInstance Win32_Process -Filter "ParentProcessId=$TargetPid"
    foreach ($child in $children) {
        if ($child.ProcessId) {
            Stop-ProcessTree -TargetPid ([int]$child.ProcessId)
        }
    }
    Stop-Process -Id $TargetPid -Force -ErrorAction SilentlyContinue
}

function Get-BotRemainingProcesses {
    $remaining = @()
    foreach ($rp in (Get-Process -Name "delta-trading-bot" -ErrorAction SilentlyContinue)) {
        $remaining += "delta-trading-bot(PID:$($rp.Id))"
    }
    $pyProcs = Get-CimInstance Win32_Process -Filter "Name='python.exe'" |
        Where-Object { $_.CommandLine -match 'python-engine' }
    foreach ($pp in $pyProcs) {
        $remaining += "python-engine(PID:$($pp.ProcessId))"
    }
    return $remaining
}

$foundAny = $false
$stoppedList = @()

# 1. Stop any active run.ps1 launcher (e.g. if cargo build or supervisor loop is running)
$launchers = Get-CimInstance Win32_Process |
    Where-Object {
        $_.ProcessId -ne $PID -and
        $_.Name -match '^powershell(\.exe)?$|^pwsh(\.exe)?$' -and
        $_.CommandLine -match 'scripts[\\/]run\.ps1' -and
        $_.CommandLine -notmatch 'stop\.ps1'
    }
foreach ($ln in $launchers) {
    $foundAny = $true
    $stoppedList += "run.ps1(PID:$($ln.ProcessId))"
    Stop-ProcessTree -TargetPid ([int]$ln.ProcessId)
}

# 2. Force-stop Rust execution engine
foreach ($rustProc in (Get-Process -Name "delta-trading-bot" -ErrorAction SilentlyContinue)) {
    $foundAny = $true
    $stoppedList += "delta-trading-bot(PID:$($rustProc.Id))"
    Stop-ProcessTree -TargetPid ([int]$rustProc.Id)
}

# 3. Force-stop Python engine PID file (including venv launcher + child python.exe)
if (Test-Path $PyPidFile) {
    $pidRaw = (Get-Content $PyPidFile | Select-Object -First 1)
    if ($pidRaw) {
        $pidVal = 0
        if ([int]::TryParse($pidRaw.Trim(), [ref]$pidVal) -and $pidVal -gt 0) {
            if (Get-Process -Id $pidVal -ErrorAction SilentlyContinue) {
                $foundAny = $true
                $stoppedList += "python-pid(PID:$pidVal)"
            }
            Stop-ProcessTree -TargetPid $pidVal
        }
    }
    Remove-Item $PyPidFile -Force -ErrorAction SilentlyContinue
}
Remove-Item $RustPidFile -Force -ErrorAction SilentlyContinue

# 4. Sweep any orphaned python-engine processes (Windows venv spawns a real child python.exe)
$pyOrphans = Get-CimInstance Win32_Process -Filter "Name='python.exe'" |
    Where-Object { $_.CommandLine -match 'python-engine' }
foreach ($orphan in $pyOrphans) {
    $foundAny = $true
    $stoppedList += "python-engine(PID:$($orphan.ProcessId))"
    Stop-ProcessTree -TargetPid ([int]$orphan.ProcessId)
}

if (-not $foundAny) {
    Write-Host "[INFO] Delta Trading Bot is not running (no active bot processes found)."
    exit 0
}

# 5. Wait up to 4s and verify all bot processes have actually terminated
$deadline = (Get-Date).AddSeconds(4)
$leftover = Get-BotRemainingProcesses
while ($leftover.Count -gt 0 -and (Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 250
    $leftover = Get-BotRemainingProcesses
}

if ($leftover.Count -gt 0) {
    Write-Error ("[ERROR] Failed to stop process(es): " + ($leftover -join ", "))
    exit 1
}

Write-Host ("[INFO] Stopped: " + (($stoppedList | Select-Object -Unique) -join ", "))
Write-Host "[INFO] Delta Trading Bot stopped safely."
exit 0
