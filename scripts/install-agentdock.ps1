<#
.SYNOPSIS
Installs or updates AgentDock from a GitHub release (per-user, no admin rights).

.DESCRIPTION
Resolves the release (highest vX.Y.Z-alpha.N by version, including drafts, or -Tag), downloads
the NSIS installer and SHA256SUMS.txt with the already logged-in GitHub CLI,
verifies the SHA-256, refuses to run while AgentDock is open, runs the installer
silently and confirms the installed version in the registry.
It never reads or prints a token and never stops a process. Note: the Tauri
NSIS installer itself kills a running app in silent mode, so the script checks
twice that AgentDock is closed (before download and right before running setup).

.PARAMETER Tag
Release tag to install, for example v0.1.0-alpha.0. Default: newest alpha release.

.PARAMETER Repo
GitHub repository (owner/name). Default: ChiJiun/agentdock.

.PARAMETER Force
Install even if the installed version already equals the target version. Also allows a downgrade, and overwriting an installed version that cannot be recognised.

.PARAMETER DryRun
Print what would be done. Nothing is downloaded or installed.

.NOTES
The environment variable INSTSCR_UNINSTALL_KEY is for the test suite only. It replaces the uninstall registry key, but only with -DryRun and only when it matches ^HKCU:\Software\<name>(\<name>)*$ with names of letters, digits, _ and -. Otherwise it is ignored and the default key is used, so a leftover value can never affect a real install. Do not set it for real installs.

.EXAMPLE
pwsh -File scripts/install-agentdock.ps1 -DryRun
#>
[CmdletBinding()]
param(
    [ValidatePattern('^v[0-9]+\.[0-9]+\.[0-9]+-alpha\.[0-9]+\z', Options = [System.Text.RegularExpressions.RegexOptions]::None)]
    [string]$Tag,
    [ValidatePattern('^[A-Za-z0-9][A-Za-z0-9_.-]*/[A-Za-z0-9][A-Za-z0-9_.-]*\z')]
    [string]$Repo = 'ChiJiun/agentdock',
    [switch]$Force,
    [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$TagPattern = '^v[0-9]+\.[0-9]+\.[0-9]+-alpha\.[0-9]+\z'
$VersionPattern = '^v?([0-9]+)\.([0-9]+)\.([0-9]+)-alpha\.([0-9]+)\z'
$UninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\AgentDock'
# Test-only override (see .NOTES): -DryRun only, strict allow-list, so a stale variable cannot change a real install.
$overrideKey = $env:INSTSCR_UNINSTALL_KEY
if ($DryRun -and $overrideKey -cmatch '^HKCU:\\Software\\[A-Za-z0-9_-]+(\\[A-Za-z0-9_-]+)*\z') { $UninstallKey = $overrideKey }
$ProcessName = 'agentdock-desktop'

# $null = key absent (not installed). Otherwise the raw DisplayVersion when it is a REG_SZ; '' when it is missing or
# not a REG_SZ. The value is never trimmed: any stray whitespace makes ConvertTo-VersionKey reject it (fail closed).
function Get-InstalledVersion {
    if (-not (Test-Path -LiteralPath $UninstallKey)) { return $null }
    $key = Get-Item -LiteralPath $UninstallKey -ErrorAction SilentlyContinue
    if ($null -eq $key) { return '' }
    try {
        if (@($key.GetValueNames()) -notcontains 'DisplayVersion') { return '' }
        if ([string]$key.GetValueKind('DisplayVersion') -ne 'String') { return '' }
        $value = $key.GetValue('DisplayVersion', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    } finally {
        $key.Close()
    }
    if ($value -is [string]) { return $value }
    return ''
}

function ConvertTo-VersionKey([string]$Text) {
    if ($Text -cmatch $VersionPattern) {
        try {
            return @([int]$Matches[1], [int]$Matches[2], [int]$Matches[3], [int]$Matches[4])
        } catch {
            return $null
        }
    }
    return $null
}

function Compare-VersionKey($A, $B) {
    for ($i = 0; $i -lt 4; $i++) {
        if ($A[$i] -lt $B[$i]) { return -1 }
        if ($A[$i] -gt $B[$i]) { return 1 }
    }
    return 0
}

function Get-AgentDockProcess([string]$Name = $ProcessName) {
    return @(Get-Process -Name $Name -ErrorAction SilentlyContinue)
}

function Resolve-LatestTag([string]$Repo) {
    $raw = & gh release list -R $Repo --json 'tagName,isDraft,isPrerelease,createdAt' --limit 100
    if ($LASTEXITCODE -ne 0) { throw "gh release list failed (exit $LASTEXITCODE). Is 'gh auth login' done?" }
    $parsed = ($raw -join "`n") | ConvertFrom-Json
    $releases = @(foreach ($r in $parsed) { $r })
    $best = $null
    $bestKey = $null
    foreach ($r in $releases) {
        if ([string]$r.tagName -cnotmatch $TagPattern) { continue }
        $key = ConvertTo-VersionKey ([string]$r.tagName)
        if ($null -eq $key) { continue }
        if ($null -eq $best -or (Compare-VersionKey $key $bestKey) -gt 0) {
            $best = $r
            $bestKey = $key
        }
    }
    if ($null -eq $best) { throw "No release matching $TagPattern found in $Repo." }
    return [string]$best.tagName
}

function Get-ExpectedHash([string]$SumsPath, [string]$FileName) {
    $found = @()
    foreach ($line in (Get-Content -LiteralPath $SumsPath)) {
        if ($line -match '^\s*([0-9A-Fa-f]{64})\s+\*?(.+?)\s*$' -and $Matches[2] -ceq $FileName) {
            $found += $Matches[1]
        }
    }
    if ($found.Count -ne 1) {
        throw "SHA256SUMS.txt must have exactly one entry for $FileName (found $($found.Count))."
    }
    return $found[0]
}

function Remove-DownloadDir([string]$Path) {
    if (Test-Path -LiteralPath $Path) { Remove-Item -LiteralPath $Path -Recurse -Force }
}

function Invoke-Installer([string]$Path) {
    $proc = Start-Process -FilePath $Path -ArgumentList '/S' -Wait -PassThru
    return [int]$proc.ExitCode
}

function Test-ReleaseAssets([string]$Repo, [string]$Target, [string]$InstallerName) {
    $raw = & gh release view $Target -R $Repo --json assets
    if ($LASTEXITCODE -ne 0) { throw "gh release view $Target failed (exit $LASTEXITCODE)." }
    $view = ($raw -join "`n") | ConvertFrom-Json
    $names = @(foreach ($a in @($view.assets)) { [string]$a.name })
    foreach ($need in @($InstallerName, 'SHA256SUMS.txt')) {
        if ($names -cnotcontains $need) { throw "Release $Target has no asset named $need." }
    }
}

function Invoke-Main([string]$Tag, [string]$Repo, [bool]$Force, [bool]$DryRun) {
    if (-not (Get-Command gh -ErrorAction SilentlyContinue)) {
        Write-Host 'ERROR: GitHub CLI (gh) was not found on PATH.'
        return 1
    }

    if ($Tag) { $target = $Tag } else { $target = Resolve-LatestTag $Repo }
    $version = $target.Substring(1)
    $installerName = "AgentDock_${version}_x64-setup.exe"
    $workDir = Join-Path $env:TEMP "agentdock-install-$target"
    $installed = Get-InstalledVersion

    Write-Host "Repo:      $Repo"
    Write-Host "Target:    $target (version $version)"
    if ($null -eq $installed) { Write-Host 'Installed: (not installed)' }
    elseif ($installed -eq '') { Write-Host 'Installed: (unknown: registry key has no DisplayVersion)' }
    else { Write-Host "Installed: $installed" }

    $targetKey = ConvertTo-VersionKey $version
    $installedKey = $null
    if ($null -ne $installed) {
        $installedKey = ConvertTo-VersionKey $installed
        if ($null -eq $installedKey) {
            if (-not $Force) {
                Write-Host "ERROR: Cannot determine the installed version '$installed'. Add -Force to overwrite."
                return 1
            }
            Write-Host "NOTE: installed version '$installed' is not a recognised version; -Force given, continuing without a downgrade check."
        }
    }
    if ($null -ne $installedKey -and -not $Force) {
        $cmp = Compare-VersionKey $installedKey $targetKey
        if ($cmp -eq 0) {
            Write-Host "AgentDock $version is already installed (up to date). Use -Force to reinstall."
            return 0
        }
        if ($cmp -gt 0) {
            Write-Host "ERROR: installed version $installed is newer than target $version. Use -Force to downgrade."
            return 1
        }
    }

    $running = @(Get-AgentDockProcess)

    if ($DryRun) {
        Test-ReleaseAssets $Repo $target $installerName
        Write-Host '[DryRun] Nothing will be downloaded or installed. Release and assets exist. Would:'
        Write-Host "[DryRun]  1. Download $installerName and SHA256SUMS.txt from $Repo $target to $workDir"
        Write-Host '[DryRun]  2. Compare the SHA-256 of the installer with SHA256SUMS.txt'
        Write-Host "[DryRun]  3. Require that $ProcessName is not running, before download and again right before setup (currently: $(if ($running.Count) { 'RUNNING, would stop with an error' } else { 'not running' }))"
        Write-Host "[DryRun]  4. Run '$installerName /S' and wait"
        Write-Host "[DryRun]  5. Check that DisplayVersion in $UninstallKey equals $version"
        return 0
    }

    if ($running.Count -gt 0) {
        Write-Host "ERROR: AgentDock is running. Please close AgentDock first ($ProcessName), then run this script again."
        return 1
    }

    Remove-DownloadDir $workDir
    $null = New-Item -ItemType Directory -Path $workDir

    Write-Host "Downloading to $workDir ..."
    $null = & gh release download $target -R $Repo -D $workDir -p $installerName -p 'SHA256SUMS.txt' --clobber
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

    try {
        $expected = Get-ExpectedHash $sumsPath $installerName
    } catch {
        Remove-DownloadDir $workDir
        Write-Host "ERROR: $($_.Exception.Message)"
        return 1
    }
    $actual = (Get-FileHash -LiteralPath $installerPath -Algorithm SHA256).Hash
    if ($actual -ine $expected) {
        Remove-DownloadDir $workDir
        Write-Host "ERROR: SHA-256 mismatch for $installerName. Expected $expected, got $actual. Downloaded files were deleted."
        return 1
    }
    Write-Host "SHA-256 OK: $actual"

    if (@(Get-AgentDockProcess).Count -gt 0) {
        Remove-DownloadDir $workDir
        Write-Host "ERROR: AgentDock was started during the download. Please close AgentDock first ($ProcessName), then run this script again. (The silent installer would kill it.)"
        return 1
    }

    Write-Host "Installing $installerName (silent, current user) ..."
    $exitCode = Invoke-Installer $installerPath
    if ($exitCode -ne 0) {
        Write-Host "ERROR: installer exited with code $exitCode."
        return 1
    }

    $after = Get-InstalledVersion
    if ($after -cne $version) {
        $shown = if ($after) { $after } else { '(none)' }
        Write-Host "ERROR: installed version is $shown, expected $version."
        return 1
    }
    Remove-DownloadDir $workDir
    Write-Host "OK: AgentDock $after is installed."
    return 0
}

if ($MyInvocation.InvocationName -ne '.') {
    $code = 1
    try {
        $result = @(Invoke-Main -Tag $Tag -Repo $Repo -Force ([bool]$Force) -DryRun ([bool]$DryRun))
        if ($result.Count -gt 0 -and $result[-1] -is [int]) { $code = $result[-1] }
    } catch {
        Write-Host "ERROR: $($_.Exception.Message)"
    }
    exit $code
}
