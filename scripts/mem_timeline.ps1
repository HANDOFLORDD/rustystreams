param([string]$Exe, [string]$LogPath, [int]$SampleMs = 3000)
$env:RUSTYSTREAMS_MEM_TRACE = '1'
$samples = New-Object System.Collections.Generic.List[string]
$sw = [System.Diagnostics.Stopwatch]::StartNew()
$p = Start-Process -FilePath $Exe -PassThru
while ($sw.ElapsedMilliseconds -lt $SampleMs) {
    $pr = Get-Process -Id $p.Id -ErrorAction SilentlyContinue
    if ($pr) {
        $samples.Add(("{0,5} ms  WS={1,5} MB  Priv={2,5} MB" -f $sw.ElapsedMilliseconds, [math]::Round($pr.WorkingSet64 / 1MB), [math]::Round($pr.PrivateMemorySize64 / 1MB)))
    }
    Start-Sleep -Milliseconds 20
}
$pr = Get-Process -Id $p.Id -ErrorAction SilentlyContinue
if ($pr) { $null = $pr.CloseMainWindow(); Start-Sleep -Seconds 2 }
if (Get-Process -Id $p.Id -ErrorAction SilentlyContinue) { Stop-Process -Id $p.Id -Force }
$env:RUSTYSTREAMS_MEM_TRACE = $null
Write-Output '--- SAMPLES (only rows where private changes by >= 4 MB, plus first 15) ---'
$prev = -1
$printed = 0
$i = 0
foreach ($s in $samples) {
    if ($s -match 'Priv=\s*(\d+)') { $val = [int]$Matches[1] } else { $val = 0 }
    if ($i -lt 15 -or [math]::Abs($val - $prev) -ge 4) {
        Write-Output $s
        $prev = $val
        $printed++
        if ($printed -gt 70) { break }
    }
    $i++
}
Write-Output '--- LOG (first 30 lines) ---'
Get-Content $LogPath | Select-Object -First 30 | ForEach-Object { if ($_.Length -gt 190) { $_.Substring(0, 190) } else { $_ } }
