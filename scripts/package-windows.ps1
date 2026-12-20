<#
.SYNOPSIS
    Builds the portable Windows version: a folder and a zip with
    pearl-solutions-remote-client.exe, the FreeRDP, WinPR and OpenSSL DLLs from vcpkg, and
    their licence notices.

.DESCRIPTION
    Not an installer: no signing, no MSI, no Start menu entry (see PLAN.md
    section 12). Requires the toolchain described in docs/BUILDING.md.
    Output: <OutDir>\pearl-solutions-remote-client-<version>-windows-<arch>\ and the same
    name with .zip.

.PARAMETER VcpkgInstalled
    vcpkg "installed" triplet directory, for example
    C:\dev\vcpkg\installed\x64-windows-release. Defaults to the parent of
    PKG_CONFIG_PATH (lib\pkgconfig).

.PARAMETER OutDir
    Output directory. Defaults to dist in the repository.

.EXAMPLE
    .\scripts\package-windows.ps1
#>
param(
    [string]$VcpkgInstalled,
    [string]$OutDir
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot

if (-not $VcpkgInstalled) {
    if (-not $env:PKG_CONFIG_PATH) {
        throw 'Set PKG_CONFIG_PATH (see docs/BUILDING.md) or pass -VcpkgInstalled.'
    }
    $VcpkgInstalled = Split-Path -Parent (Split-Path -Parent ($env:PKG_CONFIG_PATH -split ';')[0])
}
$bin = Join-Path $VcpkgInstalled 'bin'
if (-not (Test-Path (Join-Path $bin 'freerdp3.dll'))) {
    throw "FreeRDP DLLs not found in $bin."
}
if (-not $OutDir) {
    $OutDir = Join-Path $repo 'dist'
}

# Version from [workspace.package] in the root Cargo.toml.
$manifest = Get-Content (Join-Path $repo 'Cargo.toml') -Raw
$match = [regex]::Match($manifest, '(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"')
if (-not $match.Success) {
    throw 'Cannot read the version from [workspace.package] in Cargo.toml.'
}
$version = $match.Groups[1].Value
# Architecture of the binary cargo builds (the rustc host), not of the
# shell: an emulated x64 shell on ARM64 must not mislabel the archive, since
# the updater picks archives by name.
$rustcHost = rustc -vV | Select-String '^host: (\S+)' | ForEach-Object { $_.Matches[0].Groups[1].Value }
$arch = switch -Wildcard ($rustcHost) {
    'x86_64-*' { 'x86_64' }
    'aarch64-*' { 'aarch64' }
    default { throw "Unsupported rustc host '$rustcHost'." }
}
$name = "pearl-solutions-remote-client-$version-windows-$arch"
$stage = Join-Path $OutDir $name
$zip = "$stage.zip"

Push-Location $repo
# Windows PowerShell 5.1 turns cargo's stderr output (progress, warnings)
# into errors under 'Stop'; the exit code decides instead.
$ErrorActionPreference = 'Continue'
try {
    cargo build --release -p pearl-solutions-remote-client
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)." }
} finally {
    Pop-Location
    $ErrorActionPreference = 'Stop'
}

# A running copy locks its exe and DLLs: refuse before deleting anything.
$running = Get-Process pearl-solutions-remote-client -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -and $_.Path.StartsWith($stage, [StringComparison]::OrdinalIgnoreCase) }
if ($running) {
    throw "Pearl Solutions Remote Client is running from $stage; close it and run the script again."
}
foreach ($old in @($stage, $zip)) {
    if (Test-Path $old) { Remove-Item -Recurse -Force $old }
}
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item (Join-Path $repo 'target\release\pearl-solutions-remote-client.exe') $stage
# Runtime DLLs of FreeRDP and its dependencies. pkgconf is a build tool that
# may share the vcpkg triplet; it is not needed at run time.
Get-ChildItem (Join-Path $bin '*.dll') |
    Where-Object { $_.Name -notlike 'pkgconf*' } |
    Copy-Item -Destination $stage

# Licence notices of the bundled native libraries (vcpkg "copyright" files)
# and of the application.
$licences = New-Item -ItemType Directory -Force (Join-Path $stage 'licenses')
Get-ChildItem (Join-Path $VcpkgInstalled 'share') -Directory |
    Where-Object { $_.Name -notlike 'vcpkg-*' -and $_.Name -ne 'pkgconf' } |
    ForEach-Object {
        $notice = Join-Path $_.FullName 'copyright'
        if (Test-Path $notice) {
            Copy-Item $notice (Join-Path $licences "$($_.Name).txt")
        }
    }
Copy-Item (Join-Path $repo 'LICENSE') (Join-Path $licences 'pearl-solutions-remote-client.txt')

Compress-Archive -Path $stage -DestinationPath $zip -CompressionLevel Optimal -ErrorAction Stop

Write-Host "Portable folder: $stage"
Write-Host "Archive:         $zip"
Get-ChildItem $stage -File | Select-Object Name, Length | Format-Table -AutoSize
