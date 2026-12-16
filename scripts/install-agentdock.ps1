<#
.SYNOPSIS
Installs or updates AgentDock from a GitHub release (per-user, no admin rights).

.DESCRIPTION
Resolves the release (latest vX.Y.Z-alpha.N including drafts, or -Tag), downloads
the NSIS installer and SHA256SUMS.txt with the already logged-in GitHub CLI,
verifies the SHA-256, refuses to run while AgentDock is open, runs the installer
silently and confirms the installed version in the registry.
It never reads or prints a token and never stops a process.

.PARAMETER Tag
Release tag to install, for example v0.1.0-alpha.0. Default: newest alpha release.

.PARAMETER Repo
GitHub repository (owner/name). Default: ChiJiun/agentdock.

.PARAMETER Force
Install even if the installed version already equals the target version.

.PARAMETER DryRun
Print what would be done. Nothing is downloaded or installed.

.EXAMPLE
pwsh -File scripts/install-agentdock.ps1 -DryRun
#>
[CmdletBinding()]
param(
    [ValidatePattern('^v\d+\.\d+\.\d+-alpha\.\d+$')]
    [string]$Tag,
    [ValidatePattern('^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$')]
    [string]$Repo = 'ChiJiun/agentdock',
    [switch]$Force,
    [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$TagPattern = '^v\d+\.\d+\.\d+-alpha\.\d+$'
$UninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\AgentDock'
$ProcessName = 'agentdock-desktop'

function Get-InstalledVersion {
    $item = Get-ItemProperty -Path $UninstallKey -ErrorAction SilentlyContinue
    if ($null -ne $item -and $item.PSObject.Properties['DisplayVersion']) {
        return [string]$item.DisplayVersion
    }
    return $null
}

function Resolve-LatestTag {
    $raw = & gh release list -R $Repo --json 'tagName,isDraft,isPrerelease,createdAt' --limit 100
    if ($LASTEXITCODE -ne 0) { throw "gh release list failed (exit $LASTEXITCODE). Is 'gh auth login' done?" }
    $releases = @($raw | ConvertFrom-Json)
    $match = @($releases | Where-Object { $_.tagName -match $TagPattern } |
            Sort-Object -Property { [datetime]$_.createdAt } -Descending)
    if ($match.Count -eq 0) { throw "No release matching $TagPattern found in $Repo." }
    return [string]$match[0].tagName
}

function Remove-DownloadDir([string]$Path) {
    if (Test-Path -LiteralPath $Path) { Remove-Item -LiteralPath $Path -Recurse -Force }
}

function Invoke-Main {
    if (-not (Get-Command gh -ErrorAction SilentlyContinue)) {
        Write-Host 'ERROR: GitHub CLI (gh) was not found on PATH.'
        return 1
    }

    if ($Tag) { $target = $Tag } else { $target = Resolve-LatestTag }
    $version = $target.Substring(1)
    $installerName = "AgentDock_${version}_x64-setup.exe"
    $workDir = Join-Path $env:TEMP "agentdock-install-$target"
    $installed = Get-InstalledVersion

    Write-Host "Repo:      $Repo"
    Write-Host "Target:    $target (version $version)"
    if ($installed) { Write-Host "Installed: $installed" } else { Write-Host 'Installed: (not installed)' }

    if ($installed -eq $version -and -not $Force) {
        Write-Host "AgentDock $version is already installed (up to date). Use -Force to reinstall."
        return 0
    }

    $running = @(Get-Process -Name $ProcessName -ErrorAction SilentlyContinue)

    if ($DryRun) {
        Write-Host '[DryRun] Nothing will be downloaded or installed. Would:'
        Write-Host "[DryRun]  1. Download $installerName and SHA256SUMS.txt from $Repo $target to $workDir"
        Write-Host '[DryRun]  2. Compare the SHA-256 of the installer with SHA256SUMS.txt'
        Write-Host "[DryRun]  3. Require that $ProcessName is not running (currently: $(if ($running.Count) { 'RUNNING, would stop with an error' } else { 'not running' }))"
        Write-Host "[DryRun]  4. Run '$installerName /S' and wait"
        Write-Host "[DryRun]  5. Check that DisplayVersion in $UninstallKey equals $version"
        return 0
    }

    if ($running.Count -gt 0) {
        Write-Host "ERROR: AgentDock is running. Please close AgentDock first ($ProcessName), then run this script again."
        return 1
    }

    Remove-DownloadDir $workDir
    New-Item -ItemType Directory -Path $workDir | Out-Null

    Write-Host "Downloading to $workDir ..."
    & gh release download $target -R $Repo -D $workDir -p $installerName -p 'SHA256SUMS.txt' --clobber
    if ($LASTEXITCODE -ne 0) {
        Remove-DownloadDir $workDir
        Write-Host "ERROR: gh release download failed (exit $LASTEXITCODE)."
        return 1
    }

    $installerPath = Join-Path $workDir $installerName
    $sumsPath = Join-Path $workDir 'SHA256SUMS.txt'
    if (-not (Test-Path -LiteralPath $installerPath) -or -not (Test-Path -LiteralPath $sumsPath)) {
        Remove-DownloadDir $workDir
        Write-Host "ERROR: $installerName or SHA256SUMS.txt was not downloaded."
        return 1
    }

    $expected = $null
    foreach ($line in (Get-Content -LiteralPath $sumsPath)) {
        if ($line -match '^\s*([0-9A-Fa-f]{64})\s+\*?(.+?)\s*$' -and $Matches[2] -eq $installerName) {
            $expected = $Matches[1]
            break
        }
    }
    if (-not $expected) {
        Remove-DownloadDir $workDir
        Write-Host "ERROR: SHA256SUMS.txt has no entry for $installerName."
        return 1
    }
    $actual = (Get-FileHash -LiteralPath $installerPath -Algorithm SHA256).Hash
    if ($actual -ine $expected) {
        Remove-DownloadDir $workDir
        Write-Host "ERROR: SHA-256 mismatch for $installerName. Expected $expected, got $actual. Downloaded files were deleted."
        return 1
    }
    Write-Host "SHA-256 OK: $actual"

    Write-Host "Installing $installerName (silent, current user) ..."
    $proc = Start-Process -FilePath $installerPath -ArgumentList '/S' -Wait -PassThru
    if ($proc.ExitCode -ne 0) {
        Write-Host "ERROR: installer exited with code $($proc.ExitCode)."
        return 1
    }

    $after = Get-InstalledVersion
    if ($after -ne $version) {
        $shown = if ($after) { $after } else { '(none)' }
        Write-Host "ERROR: installed version is $shown, expected $version."
        return 1
    }
    Remove-DownloadDir $workDir
    Write-Host "OK: AgentDock $after is installed."
    return 0
}

try {
    $code = Invoke-Main
} catch {
    Write-Host "ERROR: $($_.Exception.Message)"
    $code = 1
}
exit $code
