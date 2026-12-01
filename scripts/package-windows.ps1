<#
.SYNOPSIS
    Builds a portable Windows folder: remote-manager.exe, the FreeRDP,
    WinPR and OpenSSL DLLs from vcpkg, and their licence notices.

.DESCRIPTION
    Not an installer: no signing, no MSI, no Start menu entry (see PLAN.md
    section 12). Requires the toolchain described in docs/BUILDING.md.

.PARAMETER VcpkgInstalled
    vcpkg "installed" triplet directory, for example
    C:\dev\vcpkg\installed\x64-windows-release. Defaults to the parent of
    PKG_CONFIG_PATH (lib\pkgconfig).

.PARAMETER OutDir
    Output directory. Defaults to dist\RemoteManager in the repository.
    Its previous content is replaced.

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
    $OutDir = Join-Path $repo 'dist\RemoteManager'
}

Push-Location $repo
# Windows PowerShell 5.1 turns cargo's stderr output (progress, warnings)
# into errors under 'Stop'; the exit code decides instead.
$ErrorActionPreference = 'Continue'
try {
    cargo build --release -p remote-manager
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)." }
} finally {
    Pop-Location
    $ErrorActionPreference = 'Stop'
}

if (Test-Path $OutDir) {
    Remove-Item -Recurse -Force $OutDir
}
New-Item -ItemType Directory -Force $OutDir | Out-Null
Copy-Item (Join-Path $repo 'target\release\remote-manager.exe') $OutDir
Copy-Item (Join-Path $bin '*.dll') $OutDir

# Licence notices of the bundled native libraries (vcpkg "copyright" files)
# and of the application.
$licences = New-Item -ItemType Directory -Force (Join-Path $OutDir 'licenses')
Get-ChildItem (Join-Path $VcpkgInstalled 'share') -Directory | ForEach-Object {
    $notice = Join-Path $_.FullName 'copyright'
    if (Test-Path $notice) {
        Copy-Item $notice (Join-Path $licences "$($_.Name).txt")
    }
}
Copy-Item (Join-Path $repo 'LICENSE') (Join-Path $licences 'remote-manager.txt')

Write-Host "Portable build ready: $OutDir"
Get-ChildItem $OutDir -File | Select-Object Name, Length | Format-Table -AutoSize
