param(
    [string]$LockFile = (Join-Path (Split-Path -Parent $PSScriptRoot) "mpv.lock.json"),
    [string]$CacheRoot = (Join-Path (Split-Path -Parent $PSScriptRoot) "target\.mpv-cache")
)

$ErrorActionPreference = "Stop"

function Get-Sha256Hex {
    param([string]$Path)
    return (Get-FileHash -Algorithm SHA256 -Path $Path).Hash.ToLowerInvariant()
}

function Assert-Sha256 {
    param([string]$Path, [string]$Expected, [string]$Label)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Missing $Label at $Path"
    }
    $actual = Get-Sha256Hex -Path $Path
    if ($actual -ne $Expected.ToLowerInvariant()) {
        throw "SHA-256 mismatch for $Label ($Path): expected $Expected, got $actual"
    }
}

$lock = Get-Content -LiteralPath $LockFile -Raw | ConvertFrom-Json
$dist = $lock.distribution
$art = $lock.artifacts."windows-x86_64-v3-dynamic"

if (-not $dist.url.StartsWith("https://github.com/")) {
    throw "Refusing non-GitHub HTTPS URL in mpv.lock.json: $($dist.url)"
}

$cacheDir = Join-Path $CacheRoot ($dist.sha256.Substring(0, 16))
$cachedRuntime = Join-Path $cacheDir ($art.runtimeLibrary.file -replace '/', '\')
$cachedImport = Join-Path $cacheDir ($art.importLibrary.file -replace '/', '\')

if ((Test-Path -LiteralPath $cachedRuntime) -and (Test-Path -LiteralPath $cachedImport)) {
    if ((Get-Sha256Hex $cachedRuntime) -eq $art.runtimeLibrary.sha256.ToLowerInvariant() -and
        (Get-Sha256Hex $cachedImport) -eq $art.importLibrary.sha256.ToLowerInvariant()) {
        Write-Host "Pinned libmpv SDK already cached and verified: $cacheDir"
        exit 0
    }
}

New-Item -ItemType Directory -Force -Path $cacheDir | Out-Null
$archivePath = Join-Path $cacheDir $dist.asset

$needDownload = $true
if (Test-Path -LiteralPath $archivePath) {
    if ((Get-Sha256Hex $archivePath) -eq $dist.sha256.ToLowerInvariant()) {
        $needDownload = $false
    } else {
        Remove-Item -LiteralPath $archivePath -Force
    }
}

if ($needDownload) {
    $tmpPath = "$archivePath.tmp"
    $downloaded = $false
    for ($attempt = 1; $attempt -le 5; $attempt++) {
        try {
            Remove-Item -LiteralPath $tmpPath -Force -ErrorAction SilentlyContinue
            Write-Host "Downloading pinned libmpv archive (attempt $attempt/5): $($dist.url)"
            Invoke-WebRequest -Uri $dist.url -OutFile $tmpPath -UseBasicParsing -UserAgent "rustystreams-build"
            Assert-Sha256 -Path $tmpPath -Expected $dist.sha256 -Label $dist.asset
            Move-Item -LiteralPath $tmpPath -Destination $archivePath -Force
            $downloaded = $true
            break
        } catch {
            Remove-Item -LiteralPath $tmpPath -Force -ErrorAction SilentlyContinue
            Write-Host "Download attempt $attempt failed: $_"
            if ($attempt -lt 5) { Start-Sleep -Seconds ([math]::Pow(2, $attempt)) }
        }
    }
    if (-not $downloaded) {
        throw "Failed to download and verify $($dist.asset) after 5 attempts"
    }
}

$sevenZip = @(
    (Get-Command 7z -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source),
    "C:\Program Files\7-Zip\7z.exe",
    "C:\Program Files (x86)\7-Zip\7z.exe"
) | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1

if (-not $sevenZip) {
    throw "7-Zip (7z.exe) is required to extract $($dist.asset)"
}

$extractDir = Join-Path $cacheDir ".extract-$PID"
Remove-Item -LiteralPath $extractDir -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $extractDir | Out-Null

try {
    & $sevenZip e "-o$extractDir" $archivePath "libmpv-2.dll" "libmpv.dll.a" -y | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "7z extraction failed with exit code $LASTEXITCODE"
    }
    $srcRuntime = Join-Path $extractDir "libmpv-2.dll"
    $srcImport = Join-Path $extractDir "libmpv.dll.a"
    Assert-Sha256 -Path $srcRuntime -Expected $art.runtimeLibrary.sha256 -Label "libmpv-2.dll"
    Assert-Sha256 -Path $srcImport -Expected $art.importLibrary.sha256 -Label "libmpv.dll.a"

    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $cachedRuntime) | Out-Null
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $cachedImport) | Out-Null
    Copy-Item -LiteralPath $srcRuntime -Destination $cachedRuntime -Force
    Copy-Item -LiteralPath $srcImport -Destination $cachedImport -Force
} finally {
    Remove-Item -LiteralPath $extractDir -Recurse -Force -ErrorAction SilentlyContinue
}

Assert-Sha256 -Path $cachedRuntime -Expected $art.runtimeLibrary.sha256 -Label "cached libmpv-2.dll"
Assert-Sha256 -Path $cachedImport -Expected $art.importLibrary.sha256 -Label "cached mpv.lib"
Write-Host "Verified pinned libmpv SDK ready at: $cacheDir"
