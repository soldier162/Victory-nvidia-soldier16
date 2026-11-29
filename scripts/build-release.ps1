<#
.SYNOPSIS
  Builds the release victory.exe so that it carries no path of the machine it
  was built on, stages it, and fails if one is left in it.

.DESCRIPTION
  What put the builder's Windows user folder into shipped exes:
  - Cargo's registry sources live under the builder's cargo home, and panic
    locations and assertion messages of every dependency name that folder.
    --remap-path-prefix rewrites it to /cargo.
  - The linker records the PDB's full path. /PDBALTPATH keeps only a name,
    and /Brepro makes the time stamp and the PDB GUID a hash of the output.

  The flags go through CARGO_ENCODED_RUSTFLAGS (joined by 0x1f), so a cargo
  home with spaces in it needs no quoting. The environment variable is put
  back when the script ends.

  After the build the exe's bytes are searched for the cargo home and for the
  user profile folder (as written, with forward slashes, and as UTF-16). The
  script stops with an error if either is there and stages nothing.

  Staged into the output folder: victory.exe, victory-win10.exe (a copy of
  it: the D3D12 version is picked at run time) and PLAY.cmd. README.txt is not
  tracked in the repo: pass -Readme <path> to copy one in as well.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1 -Out dist
#>
param(
    # Where the exes and the launcher are copied (relative to the checkout, or absolute).
    [string]$Out = 'dist',
    # Optional README.txt (not tracked in the repo) copied in beside the exes.
    [string]$Readme = ''
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$outDir = if ([System.IO.Path]::IsPathRooted($Out)) { $Out } else { Join-Path $root $Out }

# The two folders that must not appear in the exe.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$cargoHome = $cargoHome.TrimEnd('\', '/')
$profileDir = $env:USERPROFILE.TrimEnd('\', '/')

# One flag per entry; cargo splits the encoded variable at 0x1f.
$flags = @(
    "--remap-path-prefix=$cargoHome=/cargo",
    '-Clink-arg=/Brepro',
    '-Clink-arg=/PDBALTPATH:victory.pdb'
) -join [char]0x1f

$saved = $env:CARGO_ENCODED_RUSTFLAGS
Push-Location $root
try {
    $env:CARGO_ENCODED_RUSTFLAGS = $flags
    cargo build --release --locked -p victory
    if ($LASTEXITCODE) { throw 'cargo build failed' }
} finally {
    Pop-Location
    $env:CARGO_ENCODED_RUSTFLAGS = $saved
}

# Cargo may be pointed at another target folder.
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
$built = Join-Path $targetDir 'release\victory.exe'
if (-not (Test-Path $built)) { throw "No $built after the build" }

# Search the bytes: a Latin-1 string maps one byte to one char, so IndexOf
# finds the ASCII forms; the UTF-16 forms are searched with the same trick.
$bytes = [System.IO.File]::ReadAllBytes($built)
$ascii = [System.Text.Encoding]::GetEncoding(28591).GetString($bytes)
$leaks = @()
foreach ($dir in @($cargoHome, $profileDir)) {
    $forms = @($dir, $dir.Replace('\', '/'))
    foreach ($form in $forms) {
        if ($ascii.IndexOf($form, [System.StringComparison]::OrdinalIgnoreCase) -ge 0) { $leaks += $form }
        $wide = [System.Text.Encoding]::GetEncoding(28591).GetString([System.Text.Encoding]::Unicode.GetBytes($form))
        if ($ascii.IndexOf($wide, [System.StringComparison]::OrdinalIgnoreCase) -ge 0) { $leaks += "$form (UTF-16)" }
    }
}
if ($leaks.Count -gt 0) {
    throw ("The exe still holds the builder's paths, nothing was staged: " + (($leaks | Select-Object -Unique) -join ', '))
}

# Stage.
New-Item -ItemType Directory -Force -Path $outDir | Out-Null
Copy-Item $built (Join-Path $outDir 'victory.exe') -Force
Copy-Item $built (Join-Path $outDir 'victory-win10.exe') -Force
Copy-Item (Join-Path $root 'PLAY.cmd') $outDir -Force
if ($Readme) {
    if (-not (Test-Path $Readme)) { throw "No readme at $Readme" }
    Copy-Item $Readme (Join-Path $outDir 'README.txt') -Force
}
$hash = (Get-FileHash (Join-Path $outDir 'victory.exe') -Algorithm SHA256).Hash
''
"commit  $(git -C $root rev-parse HEAD)"
"rustc   $(rustc -V)"
"SHA-256 $hash  ($outDir\victory.exe)"
'No cargo home or user folder in the exe.'
