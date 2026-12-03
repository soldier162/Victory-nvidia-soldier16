# Builds the release exe with profile-guided optimisation: the compiler is told which code ran, and how often,
# in a run of yours, and lays out and inlines the program by that. No source differs. Three steps:
#
#   .\scripts\pgo.ps1 instrument
#       builds target\release\victory.exe so that it counts what runs (it is much slower while it counts).
#   then play or bench that exe with VICTORY_EXIT_AFTER_WORLD_S=<seconds> set, once or several times
#   (scripts\play-nvidia.ps1 starts it with -Build release; without that it starts the fast build):
#       the profile is written when the program ends by that switch, and only then (closing the window
#       writes none). Every run adds to the same profile, so a second scene widens it.
#   .\scripts\pgo.ps1 use
#       merges the profile and builds target\release\victory.exe with it. This build's last step works on one
#       core for 45 to 70 minutes (the plain release build takes about six). If it is done in minutes, the
#       profile did not apply.
#
# The exe built with the profile is likewise the one -Build release starts.
# A later plain `cargo build --release --locked -p victory` gives the plain exe back. The profile stays usable
# after small source changes (a function that changed loses its counts, with a warning), not after large ones.
#
#   -Data <folder>        where the profile is kept (default target\pgo-data; no spaces in the path)
#   -TargetDir <folder>   cargo's target folder, to keep target\release\victory.exe as it is
#
# Merging needs llvm-profdata: `rustup component add llvm-tools` puts the toolchain's own beside rustc; one on
# the PATH or in Program Files\LLVM is taken otherwise.
param(
    [Parameter(Mandatory = $true, Position = 0)][ValidateSet('instrument', 'use')][string]$Step,
    [string]$Data = '',
    [string]$TargetDir = ''
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (-not $Data) { $Data = Join-Path $root 'target\pgo-data' }
if ($Data -match '\s') { throw "the profile folder's path has a space in it ($Data): pass -Data <folder>" }
if (Get-Process victory -ErrorAction SilentlyContinue) { throw 'the title is running: close it first' }
New-Item -ItemType Directory -Force $Data | Out-Null
$build = @('build', '--release', '--locked', '-p', 'victory')
if ($TargetDir) { $build += @('--target-dir', $TargetDir) }
$exe = Join-Path $(if ($TargetDir) { $TargetDir } else { Join-Path $root 'target' }) 'release\victory.exe'
$flagsBefore = $env:RUSTFLAGS
Push-Location $root
try {
    if ($Step -eq 'instrument') {
        Get-ChildItem $Data -Filter '*.profraw' | Remove-Item -Force
        Remove-Item (Join-Path $Data 'merged.profdata') -Force -ErrorAction SilentlyContinue
        # (victory_pgo_gen: the bench exit writes the profile. A cfg, not a cargo feature: a feature changes
        # the crates' symbol names, and the profile would not match the build that uses it.)
        $env:RUSTFLAGS = "-Cprofile-generate=$Data --cfg victory_pgo_gen"
        & cargo @build
        if ($LASTEXITCODE -ne 0) { throw "the instrumented build failed ($LASTEXITCODE)" }
        # (The build's own tools were instrumented too and wrote profiles of themselves.)
        Get-ChildItem $Data -Filter '*.profraw' | Remove-Item -Force
        "instrumented: $exe"
        'now run it (play-nvidia.ps1 -Build release) with VICTORY_EXIT_AFTER_WORLD_S=<seconds> set, then: .\scripts\pgo.ps1 use'
    }
    else {
        $raw = @(Get-ChildItem $Data -Filter '*.profraw')
        if (-not $raw) { throw "no profile in $Data yet: run the instrumented exe with VICTORY_EXIT_AFTER_WORLD_S=<seconds> set" }
        $profdata = $null
        $sysroot = (& rustc --print sysroot).Trim()
        $own = Get-ChildItem (Join-Path $sysroot 'lib\rustlib\*\bin\llvm-profdata.exe') -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($own) { $profdata = $own.FullName }
        if (-not $profdata) {
            $onPath = Get-Command llvm-profdata -ErrorAction SilentlyContinue
            if ($onPath) { $profdata = $onPath.Source }
        }
        if (-not $profdata) {
            $installed = Join-Path $env:ProgramFiles 'LLVM\bin\llvm-profdata.exe'
            if (Test-Path $installed) { $profdata = $installed }
        }
        if (-not $profdata) { throw 'no llvm-profdata: rustup component add llvm-tools' }
        $merged = Join-Path $Data 'merged.profdata'
        & $profdata merge -o $merged @($raw.FullName)
        if ($LASTEXITCODE -ne 0) { throw "merging the profile failed ($LASTEXITCODE), with $profdata" }
        "merged $($raw.Count) profile file(s) with $profdata"
        $env:RUSTFLAGS = "-Cprofile-use=$merged"
        & cargo @build
        if ($LASTEXITCODE -ne 0) { throw "the build with the profile failed ($LASTEXITCODE)" }
        "built with the profile: $exe"
    }
}
finally {
    $env:RUSTFLAGS = $flagsBefore
    Pop-Location
}
