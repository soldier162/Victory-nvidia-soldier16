# Fetches Microsoft's DirectX Shader Compiler (dxcompiler.dll and the dxil.dll that signs its output, from
# Microsoft's own NuGet package Microsoft.Direct3D.DXC, about 46 MB to download) beside victory.exe: by default the
# one in target\release. The layer's own programs (the ones that stand in for the title's, behind VICTORY_OURS=1)
# are compiled at run time as shader model 6.6 by DXC, which is looked for at VICTORY_DXC, beside the SDK's dxil.dll,
# beside victory.exe and in System32 (hlsl.rs, dxc_library). Without it no program of ours is compiled and the
# title's own run as before. It is Microsoft's, under Microsoft's licences (saved beside it: read them); this
# repository does not carry it. The package and both DLLs are checked against the SHA-256 of the copies this fork was
# tested with, and the DLLs against Microsoft's signature. Run it after get-d3d12.ps1.
param(
    [string]$To = ''
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$dir = if ($To) { $To } else { Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path 'target\release' }
# The one version this script fetches: the hashes below are of its package and DLLs.
$Version = '1.8.2505.32'
# The SHA-256 of the copies tested (1.8.2505.32, x64): the compiler first, then the signer.
$files = [ordered]@{
    'dxcompiler.dll' = '5888D3E590F5BFD8743484E7F31313996734ADEC5741506271A5C6368CBE8BA9'
    'dxil.dll'       = '0CF5FA4B90F74550166108B3870C883F4A85243976B246B1DA3EA90AD5B92015'
}
# The package they come in, Microsoft.Direct3D.DXC 1.8.2505.32.
$package = 'C6E82B70C14552F1DD58E4A79C93EEAB1567EEB0A9EE63A51564C410429BCE3E'
$url = "https://api.nuget.org/v3-flatcontainer/microsoft.direct3d.dxc/$Version/microsoft.direct3d.dxc.$Version.nupkg"

$there = $true
foreach ($name in $files.Keys) {
    $path = Join-Path $dir $name
    if (-not ((Test-Path $path) -and (Get-FileHash $path -Algorithm SHA256).Hash -eq $files[$name])) { $there = $false }
}
if ($there) {
    Write-Host "Microsoft's DirectX Shader Compiler $Version is already in $dir"
    exit 0
}
Write-Host "Microsoft's DirectX Shader Compiler $Version, from nuget.org (about 46 MB):"
New-Item -ItemType Directory -Force $dir | Out-Null
$part = Join-Path $dir "microsoft.direct3d.dxc.$Version.nupkg.part"
try {
    if (Get-Command curl.exe -ErrorAction SilentlyContinue) {
        & curl.exe --location --fail --silent --show-error --progress-bar --output $part $url
        if ($LASTEXITCODE -ne 0) { throw "could not get $url" }
    } else {
        Invoke-WebRequest -Uri $url -OutFile $part -UseBasicParsing
    }
    $hash = (Get-FileHash $part -Algorithm SHA256).Hash
    if ($hash -ne $package) { throw "the package is not the one this build was tested with (SHA-256 $hash); not kept" }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($part)
    $made = @()
    try {
        # Both are extracted and checked before either is put in place, so a bad pair never replaces a good one.
        foreach ($name in $files.Keys) {
            $entry = $zip.Entries | Where-Object FullName -eq "build/native/bin/x64/$name"
            if (-not $entry) { throw "the package has no build/native/bin/x64/$name" }
            $dll = Join-Path $dir "$name.part"
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $dll, $true)
            $made += $dll
            $hash = (Get-FileHash $dll -Algorithm SHA256).Hash
            if ($hash -ne $files[$name]) { throw "$name is not the file this build was tested with (SHA-256 $hash); not kept" }
            $sig = Get-AuthenticodeSignature $dll
            if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notlike 'CN=Microsoft Corporation,*') {
                throw "$name is not validly signed by Microsoft ($($sig.Status)); not kept"
            }
        }
        $licences = @{ 'LICENSE-MS.txt' = 'microsoft-dxc-license.txt'; 'LICENSE-LLVM.txt' = 'microsoft-dxc-llvm-license.txt' }
        foreach ($name in $licences.Keys) {
            $lic = $zip.Entries | Where-Object FullName -eq $name
            if ($lic) { [IO.Compression.ZipFileExtensions]::ExtractToFile($lic, (Join-Path $dir $licences[$name]), $true) }
        }
    } catch {
        foreach ($dll in $made) { Remove-Item $dll -Force -ErrorAction SilentlyContinue }
        throw
    } finally { $zip.Dispose() }
    foreach ($name in $files.Keys) { Move-Item (Join-Path $dir "$name.part") (Join-Path $dir $name) -Force }
} finally {
    Remove-Item $part -Force -ErrorAction SilentlyContinue
}
foreach ($name in $files.Keys) {
    Write-Host ('  {0}  {1:N1} MB, signed by Microsoft' -f $name, ((Get-Item (Join-Path $dir $name)).Length / 1MB))
}
Write-Host "  in $dir (licences: microsoft-dxc-license.txt and microsoft-dxc-llvm-license.txt beside them)"
