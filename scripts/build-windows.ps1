<#
.SYNOPSIS
    Builds pearl-solutions-remote-client.exe in release mode and puts it in
    the build folder of the repository with everything it needs to run: the
    FreeRDP, WinPR and OpenSSL DLLs from vcpkg and their licence notices.

.DESCRIPTION
    For running a local build; to make a release archive, use
    package-windows.ps1. The folder is updated in place: existing files are
    replaced, other files are kept. The folder is listed in .gitignore; the
    script adds it if the entry is missing. Requires the toolchain described
    in docs/BUILDING.md.

.PARAMETER VcpkgInstalled
    vcpkg "installed" triplet directory, for example
    C:\dev\vcpkg\installed\x64-windows-release. Defaults to the parent of
    PKG_CONFIG_PATH (lib\pkgconfig).

.PARAMETER OutDir
    Output folder. Defaults to build in the repository.

.EXAMPLE
    .\scripts\build-windows.ps1
#>
param(
    [string]$VcpkgInstalled,
    [string]$OutDir
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$exeName = 'pearl-solutions-remote-client.exe'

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
$defaultOut = -not $OutDir
if ($defaultOut) {
    $OutDir = Join-Path $repo 'build'
}

# Keep the default folder out of git: add "/build" to .gitignore, creating
# the file or appending to it, unless an equivalent entry is already there.
if ($defaultOut) {
    $gitignore = Join-Path $repo '.gitignore'
    $entries = @('/build', 'build', '/build/', 'build/')
    $lines = @()
    if (Test-Path $gitignore) {
        $lines = @(Get-Content $gitignore | ForEach-Object { $_.Trim() })
    }
    if (-not ($lines | Where-Object { $entries -contains $_ })) {
        $text = ''
        if (Test-Path $gitignore) {
            $existing = [IO.File]::ReadAllText($gitignore)
            if ($existing.Length -gt 0 -and -not $existing.EndsWith("`n")) {
                $text = "`n"
            }
        }
        $text += "/build`n"
        # UTF-8 without BOM, like the rest of the repository.
        [IO.File]::AppendAllText($gitignore, $text, (New-Object Text.UTF8Encoding($false)))
        Write-Host 'Added /build to .gitignore.'
    }
}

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

# A running copy locks its exe and DLLs: refuse before replacing anything.
$outFull = [IO.Path]::GetFullPath($OutDir).TrimEnd('\') + '\'
$running = Get-Process pearl-solutions-remote-client -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -and $_.Path.StartsWith($outFull, [StringComparison]::OrdinalIgnoreCase) }
if ($running) {
    throw "Pearl Solutions Remote Client is running from $OutDir; close it and run the script again."
}

New-Item -ItemType Directory -Force $OutDir | Out-Null
Copy-Item (Join-Path $repo "target\release\$exeName") $OutDir -Force
# Runtime DLLs of FreeRDP and its dependencies. pkgconf is a build tool that
# may share the vcpkg triplet; it is not needed at run time.
Get-ChildItem (Join-Path $bin '*.dll') |
    Where-Object { $_.Name -notlike 'pkgconf*' } |
    Copy-Item -Destination $OutDir -Force

# Licence notices of the bundled native libraries (vcpkg "copyright" files)
# and of the application.
$licences = New-Item -ItemType Directory -Force (Join-Path $OutDir 'licenses')
Get-ChildItem (Join-Path $VcpkgInstalled 'share') -Directory |
    Where-Object { $_.Name -notlike 'vcpkg-*' -and $_.Name -ne 'pkgconf' } |
    ForEach-Object {
        $notice = Join-Path $_.FullName 'copyright'
        if (Test-Path $notice) {
            Copy-Item $notice (Join-Path $licences "$($_.Name).txt") -Force
        }
    }
Copy-Item (Join-Path $repo 'LICENSE') (Join-Path $licences 'pearl-solutions-remote-client.txt') -Force

Write-Host "Application: $(Join-Path $OutDir $exeName)"
Get-ChildItem $OutDir -File | Select-Object Name, Length | Format-Table -AutoSize
