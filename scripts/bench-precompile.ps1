<#
.SYNOPSIS
Times the precompile's shader step with `victory bench`: shaders a second,
CPU used, and a record per shader, for judging a change to the translator,
the heap or the file layer.

.DESCRIPTION
Each run is `victory bench <mode> --jobs N --out <records>` in a scratch
folder of its own, with VICTORY_CACHE_DIR pointing at a fresh cache inside it,
so the player's cache and book are never read or written. The scratch folder
holds no victory.toml. The title is only read, never started.

Modes: `translate` opens no cache and keeps nothing (the translator alone);
`shaders` translates into the scratch cache (the file layer included).
With several modes, jobs or rounds the runs alternate (round, then jobs, then
mode), so a slow minute on the PC does not fall on one side of a comparison.
Run it on an idle PC, one run at a time: it uses every core it is given.

Per run it prints wall seconds and the process's user and kernel CPU (the whole
process, so for `shaders` runs they include the benchmark's read-back of the
entries; the bench's own "CPU of the whole process" line in out.txt stops at the
end of translating); the
summary of the step (shaders a second, per-shader thread cycles p50, p99 and
maximum, repeated outputs) is in out.txt of the run's folder, and the records
(tab separated) in records.tsv beside it.

.PARAMETER Title
The folder of the title's files (the shaders are found under it).

.PARAMETER Mode
translate, shaders, or both (default both).

.PARAMETER Jobs
Worker counts to try (default 32).

.PARAMETER Rounds
How many times to go over the modes and counts (default 1).

.PARAMETER Exe
victory.exe to run (default: target\release\victory.exe of this repository).

.PARAMETER Work
Folder the runs' folders go in (default C:\vbench). Must be outside the repository.

.EXAMPLE
.\scripts\bench-precompile.ps1 -Title 'D:\title' -Mode shaders -Jobs 1,8,16,24,32 -Rounds 3
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Title,
    [ValidateSet('translate', 'shaders')][string[]]$Mode = @('translate', 'shaders'),
    [ValidateRange(1, 1024)][int[]]$Jobs = @(32),
    [ValidateRange(1, 100)][int]$Rounds = 1,
    [string]$Exe = '',
    [string]$Work = 'C:\vbench'
)

$ErrorActionPreference = 'Stop'

$repo = Split-Path -Parent $PSScriptRoot
if ($Exe -eq '') { $Exe = Join-Path $repo 'target\release\victory.exe' }

# Inputs checked before anything is made.
if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { throw "victory.exe not found: $Exe" }
if (-not (Test-Path -LiteralPath $Title -PathType Container)) { throw "the title folder does not exist: $Title" }
$Exe = (Resolve-Path -LiteralPath $Exe).Path
$Title = (Resolve-Path -LiteralPath $Title).Path

# The runs' folders (and so the scratch caches and records) stay out of the repository.
$workFull = [System.IO.Path]::GetFullPath($Work).TrimEnd('\')
$repoFull = [System.IO.Path]::GetFullPath($repo).TrimEnd('\')
if ($workFull -eq $repoFull -or $workFull.StartsWith($repoFull + '\', [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "-Work is inside the repository: $Work"
}

# One command-line argument, quoted for the exe's argv rules: a run of
# backslashes before the closing quote is doubled, so that a folder that ends in
# one (V:\ or a tab-completed path) does not escape the quote.
function Quote-Arg([string]$s) { '"' + ($s -replace '(\\+)$', '$1$1') + '"' }

# The caller's own cache setting, put back when the script is done.
$prevCache = $env:VICTORY_CACHE_DIR

$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$results = @()
for ($round = 1; $round -le $Rounds; $round++) {
    foreach ($n in $Jobs) {
        foreach ($m in $Mode) {
            $run = Join-Path $workFull "$stamp-r$round-$m-j$n"
            $cache = Join-Path $run 'cache'
            New-Item -ItemType Directory -Force $cache | Out-Null
            $records = Join-Path $run 'records.tsv'
            # A cache of the run's own; the process reads no other.
            $env:VICTORY_CACHE_DIR = $cache
            try {
                $p = Start-Process -FilePath $Exe -WorkingDirectory $run -NoNewWindow -PassThru `
                    -ArgumentList @('bench', $m, '--jobs', "$n", '--out', (Quote-Arg $records), (Quote-Arg $Title)) `
                    -RedirectStandardOutput (Join-Path $run 'out.txt') -RedirectStandardError (Join-Path $run 'err.txt')
                # (the handle is read once so that the times are there after the exit)
                $null = $p.Handle
                $p.WaitForExit()
            }
            finally {
                if ($null -eq $prevCache) { Remove-Item Env:\VICTORY_CACHE_DIR -ErrorAction SilentlyContinue }
                else { $env:VICTORY_CACHE_DIR = $prevCache }
            }
            $wall = ($p.ExitTime - $p.StartTime).TotalSeconds
            $line = '{0} round {1} jobs {2,3}: exit {3}, {4:n1} s wall, {5:n1} s user, {6:n1} s kernel' -f `
                $m, $round, $n, $p.ExitCode, $wall, $p.UserProcessorTime.TotalSeconds, $p.PrivilegedProcessorTime.TotalSeconds
            Write-Host $line
            $results += $line
            if ($p.ExitCode -ne 0) { Write-Warning "failed: see $run\err.txt and $run\out.txt" }
        }
    }
}
$results | Set-Content -Encoding ASCII (Join-Path $workFull "$stamp-summary.txt")
Write-Host "records and summaries are under $workFull (runs $stamp-*)"
