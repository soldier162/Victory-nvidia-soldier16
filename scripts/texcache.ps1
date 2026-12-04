# Inspects, validates, and preloads the PC-native detiled texture cache
# (`<game_dir>\Cache\textures\textures-data.bin` + `textures-index.bin`)
# into Windows standby RAM before starting the title.
#
# Usage:
#   .\scripts\texcache.ps1                         # inspect + preload up to 16 GiB (auto-capped to free RAM - 6 GiB)
#   .\scripts\texcache.ps1 -Check                  # also validate every 48-byte record in textures-index.bin
#   .\scripts\texcache.ps1 -MaxGb 0 -Check         # inspect & validate only, no RAM preload
#   .\scripts\texcache.ps1 -GameDir D:\path\to\dir # explicit title folder (default: game_dir in victory.toml)
param(
    [string]$GameDir = '',
    [int]$MaxGb = 16,
    [switch]$Check
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

if (-not $GameDir) {
    $toml = Join-Path $root 'victory.toml'
    if (Test-Path $toml) {
        foreach ($line in Get-Content $toml) {
            if ($line -match '^\s*game_dir\s*=\s*["'']([^"'']+)["'']') {
                $GameDir = $Matches[1]
                break
            }
        }
    }
}
if (-not $GameDir) {
    throw 'no game_dir found: pass -GameDir <folder> or set game_dir in victory.toml'
}

$texDir = Join-Path $GameDir 'Cache\textures'
$indexPath = Join-Path $texDir 'textures-index.bin'
$dataPath = Join-Path $texDir 'textures-data.bin'

if (-not (Test-Path $texDir)) {
    throw "texture cache folder not found: $texDir"
}

$idxSize = if (Test-Path $indexPath) { (Get-Item $indexPath).Length } else { 0 }
$dataSize = if (Test-Path $dataPath) { (Get-Item $dataPath).Length } else { 0 }
$totalRecords = [int64]($idxSize / 48)
$tornBytes = $idxSize % 48

$os = Get-CimInstance Win32_OperatingSystem
$totalRamGb = [math]::Round($os.TotalVisibleMemorySize / 1MB, 2)
$freeRamBytes = [int64]$os.FreePhysicalMemory * 1024
$freeRamGb = [math]::Round($freeRamBytes / 1GB, 2)

Write-Host '=== Victory Texture Cache ==='
Write-Host ("Folder      : {0}" -f $texDir)
Write-Host ("Index file  : {0:N0} entries ({1:N2} MB, torn tail: {2} B)" -f $totalRecords, ($idxSize / 1MB), $tornBytes)
Write-Host ("Data file   : {0:N2} GB ({1:N0} bytes)" -f ($dataSize / 1GB), $dataSize)
Write-Host ("System RAM  : {0:N2} GB free / {1:N2} GB total" -f $freeRamGb, $totalRamGb)

if ($Check -and $totalRecords -gt 0) {
    $raw = [IO.File]::ReadAllBytes($indexPath)
    $magic = [uint32]0x54585332
    $version = [uint32]2
    $valid = 0
    $invalid = 0
    $maxEnd = [uint64]0
    $unique = New-Object 'System.Collections.Generic.HashSet[string]'
    for ($i = 0; $i -lt $totalRecords; $i++) {
        $off = $i * 48
        $m = [BitConverter]::ToUInt32($raw, $off)
        $v = [BitConverter]::ToUInt32($raw, $off + 4)
        $klo = [BitConverter]::ToUInt64($raw, $off + 8)
        $khi = [BitConverter]::ToUInt64($raw, $off + 16)
        $doff = [BitConverter]::ToUInt64($raw, $off + 24)
        $dsize = [BitConverter]::ToUInt32($raw, $off + 32)
        $end = $doff + [uint64]$dsize
        if ($m -eq $magic -and $v -eq $version -and $dsize -gt 0 -and (($doff -band 4095) -eq 0) -and $end -le [uint64]$dataSize) {
            $valid++
            $null = $unique.Add("${klo}:${khi}")
            if ($end -gt $maxEnd) { $maxEnd = $end }
        } else {
            $invalid++
        }
    }
    Write-Host ("Index check : {0:N0} valid ({1:N0} unique), {2:N0} invalid, active span {3:N2} GB" -f $valid, $unique.Count, $invalid, ($maxEnd / 1GB))
}

if ($MaxGb -le 0 -or $dataSize -eq 0) {
    return
}

$reserveBytes = [int64]6 * 1GB
$safeBudget = [math]::Max([int64]0, $freeRamBytes - $reserveBytes)
$requested = [int64]$MaxGb * 1GB
$limit = [math]::Min($dataSize, [math]::Min($requested, $safeBudget))

if ($limit -le 0) {
    Write-Host "Preload skipped: less than 6 GB free RAM ($freeRamGb GB free)."
    return
}

Write-Host ("Preloading  : {0:N2} GB into Windows standby RAM..." -f ($limit / 1GB))
$sw = [Diagnostics.Stopwatch]::StartNew()
$fs = New-Object IO.FileStream($dataPath, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite, 4194304, [IO.FileOptions]::SequentialScan)
try {
    $buf = New-Object byte[] 4194304
    $readTotal = [int64]0
    $lastReport = 0
    while ($readTotal -lt $limit) {
        $want = [int][math]::Min([int64]$buf.Length, $limit - $readTotal)
        $n = $fs.Read($buf, 0, $want)
        if ($n -le 0) { break }
        $readTotal += $n
        $elapsedMs = $sw.ElapsedMilliseconds
        if ($elapsedMs - $lastReport -ge 500 -or $readTotal -ge $limit) {
            $pct = [math]::Round(($readTotal * 100.0) / $limit, 1)
            $mbps = if ($elapsedMs -gt 0) { [math]::Round(($readTotal / 1MB) / ($elapsedMs / 1000.0), 0) } else { 0 }
            Write-Host ("`r  {0,5:N1}%  ({1:N2} / {2:N2} GB)  @ {3:N0} MB/s   " -f $pct, ($readTotal / 1GB), ($limit / 1GB), $mbps) -NoNewline
            $lastReport = $elapsedMs
        }
    }
    Write-Host ''
    $secs = [math]::Max(0.01, $sw.Elapsed.TotalSeconds)
    Write-Host ("Done        : {0:N2} GB warmed in {1:N2} s ({2:N0} MB/s)." -f ($readTotal / 1GB), $secs, (($readTotal / 1MB) / $secs))
}
finally {
    $fs.Dispose()
}
