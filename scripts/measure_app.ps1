param(
    [Parameter(Mandatory = $true)][string]$Exe,
    [Parameter(Mandatory = $true)][string]$LogPath,
    [Parameter(Mandatory = $true)][string]$OutFile,
    [int]$IdleSeconds = 12,
    [int]$StartupTimeoutSeconds = 60,
    [string]$StartPattern = 'Starting .* client',
    [string]$DonePattern = 'background application startup completed'
)

$ErrorActionPreference = 'Continue'

function Get-ProcessTree([int]$rootPid) {
    $all = @(Get-CimInstance Win32_Process)
    $result = New-Object System.Collections.Generic.List[int]
    $queue = New-Object System.Collections.Generic.Queue[int]
    $queue.Enqueue($rootPid)
    while ($queue.Count -gt 0) {
        $pidNow = $queue.Dequeue()
        if ($result.Contains($pidNow)) { continue }
        $result.Add($pidNow)
        foreach ($child in $all | Where-Object { $_.ParentProcessId -eq $pidNow }) {
            $queue.Enqueue([int]$child.ProcessId)
        }
    }
    return $result
}

function Measure-Tree([int]$rootPid) {
    $tree = Get-ProcessTree $rootPid
    $rows = @()
    foreach ($procId in $tree) {
        $proc = Get-Process -Id $procId -ErrorAction SilentlyContinue
        if (-not $proc) { continue }
        $rows += [pscustomobject]@{
            pid = $proc.Id
            name = $proc.ProcessName
            working_set_mb = [math]::Round($proc.WorkingSet64 / 1MB, 2)
            private_mb = [math]::Round($proc.PrivateMemorySize64 / 1MB, 2)
            cpu = [math]::Round($proc.CPU, 3)
        }
    }
    return $rows
}

# Trim old log so only this run is considered.
if (Test-Path $LogPath) { Remove-Item -Force $LogPath -ErrorAction SilentlyContinue }

$launchUtc = (Get-Date).ToUniversalTime()
$sw = [System.Diagnostics.Stopwatch]::StartNew()
$proc = Start-Process -FilePath $Exe -PassThru
$rootPid = $proc.Id
$startupLine = $null
$doneLine = $null
$windowSeenMs = $null
$deadline = (Get-Date).AddSeconds($StartupTimeoutSeconds)

while ((Get-Date) -lt $deadline) {
    if ($null -eq $windowSeenMs) {
        $live = Get-Process -Id $rootPid -ErrorAction SilentlyContinue
        if ($live -and $live.MainWindowHandle -ne 0) { $windowSeenMs = $sw.ElapsedMilliseconds }
    }
    if (Test-Path $LogPath) {
        try {
            $lines = Get-Content -Path $LogPath -ErrorAction SilentlyContinue
            foreach ($line in $lines) {
                if (-not $startLine -and $line -match $StartPattern) { $startLine = $line }
                if (-not $doneLine -and $line -match $DonePattern) { $doneLine = $line }
            }
        } catch {}
    }
    if ($doneLine -and $windowSeenMs) { break }
    Start-Sleep -Milliseconds 100
}
$startupWallMs = $sw.ElapsedMilliseconds

function Parse-LogTime([string]$line) {
    if (-not $line) { return $null }
    if ($line -match '^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2}))') {
        try {
            return [DateTimeOffset]::Parse($Matches[1]).UtcDateTime
        } catch { return $null }
    }
    return $null
}

$logStartupMs = $null
$t0 = Parse-LogTime $startLine
$t1 = Parse-LogTime $doneLine
if ($t0 -and $t1) { $logStartupMs = [math]::Round(($t1 - $t0).TotalMilliseconds, 1) }
$firstLogToLaunchMs = $null
if ($t0) { $firstLogToLaunchMs = [math]::Round(($t0 - $launchUtc).TotalMilliseconds, 1) }

Start-Sleep -Seconds $IdleSeconds
$afterIdle = Measure-Tree $rootPid
$workingSet = [math]::Round((($afterIdle | Measure-Object working_set_mb -Sum).Sum), 2)
$private = [math]::Round((($afterIdle | Measure-Object private_mb -Sum).Sum), 2)

# Graceful close through the window; fall back to CloseMainWindow on every top-level window of the root.
$closeSw = [System.Diagnostics.Stopwatch]::StartNew()
$liveRoot = Get-Process -Id $rootPid -ErrorAction SilentlyContinue
if ($liveRoot) { $null = $liveRoot.CloseMainWindow() }
$exited = $false
for ($i = 0; $i -lt 100; $i++) {
    if (-not (Get-Process -Id $rootPid -ErrorAction SilentlyContinue)) { $exited = $true; break }
    Start-Sleep -Milliseconds 100
}
$closeMs = $closeSw.ElapsedMilliseconds
Start-Sleep -Milliseconds 800
$leftover = @(Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.ProcessName -in @($afterIdle | ForEach-Object { $_.name } | Select-Object -Unique) -and $_.Id -ne $PID } | Select-Object Id, ProcessName)
$leftoverForExe = @(Get-Process -ErrorAction SilentlyContinue | Where-Object { $afterIdle.name -contains $_.ProcessName } | Select-Object Id, ProcessName)

$result = [pscustomobject]@{
    exe = $Exe
    pid = $rootPid
    startup_wall_ms = $startupWallMs
    window_seen_ms = $windowSeenMs
    log_startup_ms = $logStartupMs
    launch_to_first_log_ms = $firstLogToLaunchMs
    idle_seconds = $IdleSeconds
    working_set_mb = $workingSet
    private_mb = $private
    process_count = $afterIdle.Count
    processes = $afterIdle
    close_ms = $closeMs
    exit_after_close_main_window = $exited
    leftover_processes_of_app_names = $leftoverForExe
    start_line = $startLine
    done_line = $doneLine
    measured_at = (Get-Date).ToString('o')
}
$result | ConvertTo-Json -Depth 5 | Set-Content -Path $OutFile -Encoding UTF8
$result | ConvertTo-Json -Depth 5
