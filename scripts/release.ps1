<#
.SYNOPSIS
    Starts a release from an up-to-date main branch: sets the version in
    Cargo.toml (commit "chore: release X.Y.Z") when it differs, tags vX.Y.Z
    and pushes main and the tag together.

.DESCRIPTION
    The tag starts the Package workflow, which builds Windows, Linux and
    macOS and creates a draft GitHub release (docs/RELEASING.md). Same steps
    as release.sh. Shows the plan and asks for confirmation before changing
    anything.

.PARAMETER Version
    Semantic version without "v": 1.2.0, 1.2.0-rc.1.

.PARAMETER Retag
    The tag already exists (for example a failed release run): delete it
    locally and on origin, then tag the current main again. Never use it for
    a published release.

.PARAMETER DryRun
    Check everything and show the plan; change nothing.

.PARAMETER Yes
    Do not ask for confirmation.

.EXAMPLE
    .\scripts\release.ps1 1.1.0

.EXAMPLE
    .\scripts\release.ps1 1.0.0 -Retag
#>
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$Version,
    [switch]$Retag,
    [switch]$DryRun,
    [switch]$Yes
)

# Native tools (git, cargo) write progress to stderr, which Windows
# PowerShell 5.1 can turn into errors; exit codes decide instead.
$ErrorActionPreference = 'Continue'
$repo = Split-Path -Parent $PSScriptRoot
$branch = 'main'
$remote = 'origin'

function Stop-Release([string]$Message) {
    Write-Host "error: $Message" -ForegroundColor Red
    exit 1
}

# Runs a native command and stops on a non-zero exit code.
function Invoke-Checked([string]$Exe, [string[]]$Arguments) {
    & $Exe @Arguments
    if ($LASTEXITCODE -ne 0) {
        Stop-Release "$Exe $($Arguments -join ' ') failed ($LASTEXITCODE)."
    }
}

# Reads the [workspace.package] version of the root Cargo.toml.
function Get-WorkspaceVersion([string]$Manifest) {
    $match = [regex]::Match($Manifest, '(?m)^\[workspace\.package\][ \t]*\r?\n(?:(?!\[)[^\n]*\n)*?version[ \t]*=[ \t]*"([^"]+)"')
    if (-not $match.Success) {
        Stop-Release 'cannot read the version from [workspace.package] in Cargo.toml.'
    }
    return $match.Groups[1].Value
}

# Semantic version, optionally with a pre-release suffix (no build metadata),
# as checked by check-release-version.sh in the workflow.
$semver = '^(\d+)\.(\d+)\.(\d+)(-[0-9A-Za-z.-]+)?$'
$Version = $Version -replace '^v', ''
$newMatch = [regex]::Match($Version, $semver)
if (-not $newMatch.Success) {
    Stop-Release "`"$Version`" is not a semantic version (expected for example 1.2.0 or 1.2.0-rc.1)."
}
$tag = "v$Version"

foreach ($tool in @('git', 'cargo')) {
    if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) {
        Stop-Release "$tool not found on PATH."
    }
}

Push-Location $repo
try {
    $currentBranch = git symbolic-ref --quiet --short HEAD
    if ($currentBranch -ne $branch) {
        Stop-Release "check out $branch first (current: $currentBranch)."
    }
    if (git status --porcelain) {
        Stop-Release 'the working tree has uncommitted changes; commit or stash them first.'
    }

    Write-Host "Fetching $remote..."
    Invoke-Checked git @('fetch', '--quiet', $remote, $branch)
    $upstream = "$remote/$branch"
    $behind = [int](git rev-list --count "HEAD..$upstream")
    if ($behind -gt 0) {
        Stop-Release "$branch is $behind commit(s) behind $upstream; run git pull first."
    }
    $ahead = [int](git rev-list --count "$upstream..HEAD")

    git rev-parse --quiet --verify "refs/tags/$tag" | Out-Null
    $localTag = ($LASTEXITCODE -eq 0)
    $remoteTag = [bool](git ls-remote --tags $remote "refs/tags/$tag")
    if (($localTag -or $remoteTag) -and -not $Retag) {
        Stop-Release "tag $tag already exists. Choose a new version, or pass -Retag to move it (only if its release is not published)."
    }

    $manifestPath = Join-Path $repo 'Cargo.toml'
    $manifest = [IO.File]::ReadAllText($manifestPath)
    $current = Get-WorkspaceVersion $manifest

    $bump = ($current -ne $Version)
    if ($bump) {
        if ($Retag) {
            Stop-Release "-Retag keeps the version; Cargo.toml has $current, not $Version."
        }
        # Refuse to go back: compare MAJOR.MINOR.PATCH (pre-release suffixes
        # of the same core version are allowed in either direction).
        $oldMatch = [regex]::Match($current, $semver)
        if (-not $oldMatch.Success) {
            Stop-Release "Cargo.toml version `"$current`" is not a semantic version."
        }
        foreach ($i in 1..3) {
            $new = [int]$newMatch.Groups[$i].Value
            $old = [int]$oldMatch.Groups[$i].Value
            if ($new -gt $old) { break }
            if ($new -lt $old) { Stop-Release "$Version is lower than the current version $current." }
        }
    }

    $remoteUrl = git remote get-url $remote
    $repoPath = $remoteUrl -replace '^(https://|git@|ssh://git@)github\.com[:/]', '' -replace '\.git$', ''
    $actionsUrl = ''
    if ($remoteUrl -match 'github\.com[:/]') {
        $actionsUrl = "https://github.com/$repoPath/actions/workflows/package.yml"
    }

    Write-Host ''
    Write-Host "Release $tag"
    if ($bump) {
        Write-Host "  - set the version in Cargo.toml and Cargo.lock: $current -> $Version"
        Write-Host "  - commit `"chore: release $Version`" on $branch"
    } else {
        Write-Host "  - Cargo.toml already has version ${Version}: no commit"
    }
    if ($ahead -gt 0) {
        Write-Host "  - push $ahead local commit(s) of $branch not yet on $remote"
    }
    if ($Retag -and ($localTag -or $remoteTag)) {
        Write-Host "  - delete the existing tag $tag (local and $remote); if its release is"
        Write-Host '    already published, the workflow refuses to replace its files'
    }
    Write-Host "  - tag $tag on $branch and push $branch and $tag to $remote"
    Write-Host '  - GitHub then builds Windows, Linux and macOS and creates a draft release'
    Write-Host ''

    if ($DryRun) {
        Write-Host 'Dry run: nothing changed.'
        exit 0
    }
    if (-not $Yes) {
        $answer = Read-Host 'Continue? [y/N]'
        if ($answer -notmatch '^(y|yes)$') {
            Write-Host 'Cancelled; nothing changed.'
            exit 1
        }
    }

    if ($bump) {
        # Only the version line of [workspace.package]; line endings and the
        # absence of a BOM are kept.
        $pattern = '(?m)(^\[workspace\.package\][ \t]*\r?\n(?:(?!\[)[^\n]*\n)*?version[ \t]*=[ \t]*")[^"]+(")'
        $updated = [regex]::Replace($manifest, $pattern, "`${1}$Version`${2}", 1)
        [IO.File]::WriteAllText($manifestPath, $updated, (New-Object Text.UTF8Encoding($false)))
        if ((Get-WorkspaceVersion $updated) -ne $Version) {
            Stop-Release 'the version in Cargo.toml was not updated.'
        }
        # Writes the new workspace versions into Cargo.lock; other packages
        # keep their locked versions.
        cargo update --workspace --quiet
        if ($LASTEXITCODE -ne 0) { Stop-Release 'cargo update failed; Cargo.toml was changed but not committed.' }
        Invoke-Checked git @('add', 'Cargo.toml', 'Cargo.lock')
        Invoke-Checked git @('commit', '--quiet', '-m', "chore: release $Version")
        Write-Host "Committed: chore: release $Version"
    }

    if ($Retag) {
        if ($remoteTag) {
            Invoke-Checked git @('push', '--quiet', $remote, ":refs/tags/$tag")
            Write-Host "Deleted the tag $tag on $remote."
        }
        if ($localTag) {
            Invoke-Checked git @('tag', '-d', $tag)
        }
    }

    Invoke-Checked git @('tag', $tag)
    # One atomic push: either main and the tag both arrive, or neither does.
    Invoke-Checked git @('push', '--atomic', $remote, "refs/heads/$branch", "refs/tags/$tag")

    Write-Host ''
    if ($actionsUrl) {
        Write-Host "Pushed $tag. Follow the build: $actionsUrl"
    } else {
        Write-Host "Pushed $tag."
    }
    Write-Host 'When the run is green, review the draft on the Releases page and publish it.'
} finally {
    Pop-Location
}
