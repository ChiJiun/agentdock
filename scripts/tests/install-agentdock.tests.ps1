[CmdletBinding()]
param(
    [string]$ScriptPath
)
if (-not $ScriptPath) {
    $ScriptPath = Join-Path (Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)) 'install-agentdock.ps1'
}

# Plain-PowerShell tests for install-agentdock.ps1 (no Pester). Runs on Windows PowerShell 5.1 and PowerShell 7.
# Safety: a fake gh is put first on PATH, the registry key and the installer are replaced by test doubles, and
# the only process touched is the copy of ping.exe that this script starts itself.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$script:Failures = 0
$script:Passed = 0
function Assert-That([bool]$Condition, [string]$Name) {
    if ($Condition) { $script:Passed++; Write-Host "PASS  $Name" }
    else { $script:Failures++; Write-Host "FAIL  $Name" }
}

$origTemp = $env:TEMP
$origPath = $env:PATH
$scratch = Join-Path $origTemp ('instscr-test-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
$bin = Join-Path $scratch 'bin'
$testKey = 'HKCU:\Software\instscr-test-' + [guid]::NewGuid().ToString('N').Substring(0, 8)
$pingPid = $null
$psExe = if ($PSVersionTable.PSEdition -eq 'Core') { 'pwsh' } else { 'powershell' }

try {
    $null = New-Item -ItemType Directory -Path $bin -Force
    $env:TEMP = $scratch
    $env:TMP = $scratch

    # ---- fake gh (a .cmd on PATH that runs fake-gh.ps1 with the same PowerShell edition as this test, found by name on PATH) ----
    [IO.File]::WriteAllText((Join-Path $bin 'gh.cmd'),
        "@echo off`r`n`"%INSTSCR_PS%`" -NoProfile -ExecutionPolicy Bypass -File `"%~dp0fake-gh.ps1`" %*`r`nexit /b %ERRORLEVEL%`r`n")
    $fakeGh = @'
if ($env:INSTSCR_LOG) { Add-Content -LiteralPath $env:INSTSCR_LOG -Value ($args -join ' ') }
$verb = "$($args[0]) $($args[1])"
if ($verb -eq 'release list') { Get-Content -LiteralPath $env:INSTSCR_RELEASES; exit 0 }
if ($verb -eq 'release view') {
    if ($env:INSTSCR_VIEW_FAIL) { [Console]::Error.WriteLine('release not found'); exit 1 }
    Get-Content -LiteralPath $env:INSTSCR_ASSETS; exit 0
}
if ($verb -eq 'release download') {
    $dir = $null; $names = @()
    for ($i = 2; $i -lt $args.Count; $i++) {
        if ($args[$i] -eq '-D') { $dir = $args[$i + 1] }
        if ($args[$i] -eq '-p') { $names += $args[$i + 1] }
    }
    if (-not $env:INSTSCR_NO_INSTALLER) {
        [IO.File]::WriteAllText((Join-Path $dir $names[0]), 'instscr-fake-installer', [Text.Encoding]::ASCII)
    }
    if ($env:INSTSCR_SUMS) { Copy-Item -LiteralPath $env:INSTSCR_SUMS -Destination (Join-Path $dir 'SHA256SUMS.txt') }
    exit 0
}
[Console]::Error.WriteLine("fake gh: unexpected $verb"); exit 2
'@
    [IO.File]::WriteAllText((Join-Path $bin 'fake-gh.ps1'), $fakeGh)
    $env:PATH = "$bin;$origPath"
    $env:INSTSCR_PS = $psExe
    $env:INSTSCR_LOG = Join-Path $scratch 'gh.log'
    Assert-That ((Get-Command gh).Source -like "$bin*") 'fake gh is first on PATH'

    function Set-Fake {
        param([string]$Releases, [string]$Assets, [string]$Sums, [switch]$ViewFail, [switch]$NoInstaller)
        Set-Content -LiteralPath $env:INSTSCR_LOG -Value '' -Encoding ASCII
        $env:INSTSCR_RELEASES = Join-Path $scratch 'releases.json'
        $env:INSTSCR_ASSETS = Join-Path $scratch 'assets.json'
        if ($Releases) { [IO.File]::WriteAllText($env:INSTSCR_RELEASES, $Releases) }
        if ($Assets) { [IO.File]::WriteAllText($env:INSTSCR_ASSETS, $Assets) }
        if ($Sums) { $env:INSTSCR_SUMS = Join-Path $scratch 'sums.txt'; [IO.File]::WriteAllText($env:INSTSCR_SUMS, $Sums) }
        else { Remove-Item Env:\INSTSCR_SUMS -ErrorAction SilentlyContinue }
        if ($ViewFail) { $env:INSTSCR_VIEW_FAIL = '1' } else { Remove-Item Env:\INSTSCR_VIEW_FAIL -ErrorAction SilentlyContinue }
        if ($NoInstaller) { $env:INSTSCR_NO_INSTALLER = '1' } else { Remove-Item Env:\INSTSCR_NO_INSTALLER -ErrorAction SilentlyContinue }
    }
    function Get-GhLog { return [string](Get-Content -LiteralPath $env:INSTSCR_LOG -Raw) }
    function New-Assets([string]$Version, [bool]$WithSums = $true) {
        $names = @("AgentDock_${Version}_x64-setup.exe")
        if ($WithSums) { $names += 'SHA256SUMS.txt' }
        return '{"assets":[' + (($names | ForEach-Object { '{"name":"' + $_ + '"}' }) -join ',') + ']}'
    }
    function New-Releases($Items) {
        return '[' + (($Items | ForEach-Object { '{"tagName":"' + $_[0] + '","isDraft":true,"isPrerelease":true,"createdAt":"' + $_[1] + '"}' }) -join ',') + ']'
    }
    $fakeInstallerHash = ([BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash(
                [Text.Encoding]::ASCII.GetBytes('instscr-fake-installer'))) -replace '-', '')

    # ---- load the script under test (dot-sourced: the entry point does not run) ----
    . $ScriptPath
    Assert-That ($UninstallKey -like '*Uninstall\AgentDock') 'script points at the real uninstall key before override'
    $UninstallKey = $testKey
    Assert-That ($UninstallKey -like '*instscr-test-*') 'registry key overridden with a test key'
    $realGetProcess = ${function:Get-AgentDockProcess}

    $script:ProcCounts = @(0)
    $script:ProcCall = 0
    function Get-AgentDockProcess([string]$Name = 'x') {
        $n = $script:ProcCounts[[Math]::Min($script:ProcCall, $script:ProcCounts.Count - 1)]
        $script:ProcCall++
        $list = @()
        for ($i = 0; $i -lt $n; $i++) { $list += [pscustomobject]@{ Id = 0 } }
        return $list
    }
    $script:InstallerCalls = 0
    $script:InstallResult = $null
    $script:InstallerExit = 0
    function Invoke-Installer([string]$Path) {
        $script:InstallerCalls++
        if ($script:InstallResult) { Set-Installed $script:InstallResult }
        return $script:InstallerExit
    }
    function Set-Installed([string]$Version) {
        if ($Version) {
            $null = New-Item -Path $testKey -Force
            Set-ItemProperty -Path $testKey -Name DisplayVersion -Value $Version
        } elseif (Test-Path $testKey) { Remove-Item -Path $testKey -Recurse -Force }
    }
    function Set-InstalledRaw([string]$Mode) {
        $null = New-Item -Path $testKey -Force
        if ($Mode -eq 'empty') { Set-ItemProperty -Path $testKey -Name DisplayVersion -Value '' }
        elseif ($Mode -eq 'blank') { Set-ItemProperty -Path $testKey -Name DisplayVersion -Value '   ' }
        elseif ($Mode -eq 'dword') { Set-ItemProperty -Path $testKey -Name DisplayVersion -Value 7 -Type DWord }
        elseif ($Mode -eq 'multi') { Set-ItemProperty -Path $testKey -Name DisplayVersion -Value @('0.1.0-alpha.2') -Type MultiString }
        elseif ($Mode -eq 'expand') { Set-ItemProperty -Path $testKey -Name DisplayVersion -Value '0.1.0-alpha.2' -Type ExpandString }
        elseif ($Mode -eq 'lead') { Set-ItemProperty -Path $testKey -Name DisplayVersion -Value ' 0.1.0-alpha.2' }
        elseif ($Mode -eq 'trail') { Set-ItemProperty -Path $testKey -Name DisplayVersion -Value '0.1.0-alpha.2 ' }
        else { Set-ItemProperty -Path $testKey -Name Publisher -Value 'instscr-test' }
    }
    function Reset-State([string]$Installed, [string]$InstallResult = $null, [int]$InstallerExit = 0) {
        Set-Installed $Installed
        $script:InstallResult = $InstallResult
        $script:InstallerExit = $InstallerExit
    }
    function Invoke-Child([string[]]$ChildArgs) {
        if ($ChildArgs -cnotcontains '-DryRun') { throw 'Invoke-Child must always pass -DryRun (the test key override is DryRun-only)' }
        $ErrorActionPreference = 'Continue'
        $env:INSTSCR_UNINSTALL_KEY = $testKey
        $text = (& $psExe -NoProfile -ExecutionPolicy Bypass -File $ScriptPath @ChildArgs 2>&1 | ForEach-Object { "$_" }) -join "`n"
        $code = $LASTEXITCODE
        Remove-Item Env:\INSTSCR_UNINSTALL_KEY -ErrorAction SilentlyContinue
        $ErrorActionPreference = 'Stop'
        return [pscustomobject]@{ Code = $code; Text = $text }
    }
    function Get-Flat([string]$Text) { return (($Text -replace '\x1b\[[0-9;]*m', '') -replace '\s', '') }
    # English text on en-US hosts; on other UI languages the message is localised, so fall back to its fixed parts:
    # the parameter name, the rejected argument and the ValidatePattern regex.
    function Test-TagValidationError([string]$Text, [string]$BadArg) {
        $flat = Get-Flat $Text
        if ($flat -match 'Cannotvalidateargumentonparameter''Tag''') { return $true }
        return ($flat.Contains("'Tag'") -and $flat.Contains('"' + (Get-Flat $BadArg) + '"') -and $flat.Contains('-alpha\.[0-9]+\z"'))
    }
    function Get-Latest {
        try { return [string](Resolve-LatestTag 'ChiJiun/agentdock') } catch { return "EXCEPTION: $($_.Exception.Message)" }
    }
    function Invoke-Run([string]$Tag, [bool]$Force, [bool]$DryRun, [int[]]$Procs = @(0)) {
        $script:ProcCounts = $Procs
        $script:ProcCall = 0
        $script:InstallerCalls = 0
        $out = @()
        try { $out = @(Invoke-Main -Tag $Tag -Repo 'ChiJiun/agentdock' -Force $Force -DryRun $DryRun 6>&1) }
        catch { $out = @(-99, "EXCEPTION: $($_.Exception.Message)") }
        $codes = @($out | Where-Object { $_ -is [int] })
        return [pscustomobject]@{
            Code = $(if ($codes.Count) { $codes[-1] } else { -1 })
            Text = (($out | Where-Object { $_ -isnot [int] } | ForEach-Object { "$_" }) -join "`n")
        }
    }

    # ---- B1/B2: release selection ----
    $items = @(
        @('v0.1.0-alpha.2', '2026-12-16T10:00:00Z'),
        @('v0.1.0-alpha.10', '2026-12-01T10:00:00Z'),
        @('v0.1.0-alpha.9', '2026-12-10T10:00:00Z'),
        @('nightly', '2026-12-17T10:00:00Z'),
        @('v0.1.0-alpha.11-rc', '2026-12-18T10:00:00Z'),
        @('v0.2.0-beta.1', '2026-12-19T10:00:00Z')
    )
    Set-Fake -Releases (New-Releases $items)
    Assert-That ((Get-Latest) -ceq 'v0.1.0-alpha.10') 'latest: alpha.10 beats alpha.2 and alpha.9 although it is the oldest by createdAt'
    Set-Fake -Releases (New-Releases @(@('v0.1.9-alpha.50', '2026-12-20T10:00:00Z'), @('v0.2.0-alpha.0', '2026-12-01T10:00:00Z'), @('v0.1.0-alpha.99', '2026-12-21T10:00:00Z')))
    Assert-That ((Get-Latest) -ceq 'v0.2.0-alpha.0') 'latest: numeric minor beats newer createdAt of older versions'
    Set-Fake -Releases (New-Releases @(, @('v1.0.0-alpha.3', '2026-12-01T10:00:00Z')))
    Assert-That ((Get-Latest) -ceq 'v1.0.0-alpha.3') 'latest: a single release works'
    Set-Fake -Releases (New-Releases @(@('nightly', '2026-12-01T10:00:00Z'), @('V0.1.0-ALPHA.1', '2026-12-02T10:00:00Z')))
    Assert-That ((Get-Latest) -match '^EXCEPTION: No release matching') 'latest: no matching tag (case-sensitive) is an error'

    # ---- B2: version parsing and downgrade protection ----
    Assert-That ((Compare-VersionKey (ConvertTo-VersionKey '0.1.0-alpha.10') (ConvertTo-VersionKey 'v0.1.0-alpha.2')) -eq 1) 'compare: alpha.10 is greater than alpha.2'
    Assert-That ($null -eq (ConvertTo-VersionKey '0.1.0')) 'parse: non-alpha string is unknown'
    Assert-That ($null -eq (ConvertTo-VersionKey '99999999999.0.0-alpha.0')) 'parse: overflow is unknown'

    Set-Fake -Assets (New-Assets '0.1.0-alpha.2')
    Reset-State '0.1.0-alpha.10'
    $r = Invoke-Run 'v0.1.0-alpha.2' $false $true
    Assert-That ($r.Code -eq 1 -and $r.Text -match 'newer than target') 'downgrade alpha.10 -> alpha.2 is refused (exit 1)'
    $r = Invoke-Run 'v0.1.0-alpha.2' $true $true
    Assert-That ($r.Code -eq 0 -and $r.Text -match '\[DryRun\]') 'downgrade with -Force is allowed'
    Set-Installed '0.1.0-alpha.2'
    Set-Content -LiteralPath $env:INSTSCR_LOG -Value '' -Encoding ASCII
    $r = Invoke-Run 'v0.1.0-alpha.2' $false $true
    Assert-That ($r.Code -eq 0 -and $r.Text -match 'already installed') 'same version: already up to date (exit 0)'
    Assert-That ((Get-GhLog) -notmatch 'release view') 'same version: no further gh call'
    foreach ($odd in @('weird build', '0.2.0-beta.1', '1.0.0', '0.1.0-ALPHA.2', '0.1.0-alpha.2+build')) {
        Reset-State $odd
        $r = Invoke-Run 'v0.1.0-alpha.2' $false $true
        Assert-That ($r.Code -eq 1 -and $r.Text -match "Cannot determine the installed version '$([regex]::Escape($odd))'" -and $r.Text -match 'Add -Force' -and $r.Text -notmatch '\[DryRun\]') "unrecognised installed version '$odd' without -Force: fail closed (exit 1)"
        $r = Invoke-Run 'v0.1.0-alpha.2' $true $true
        Assert-That ($r.Code -eq 0 -and $r.Text -match 'not a recognised version' -and $r.Text -match '\[DryRun\]') "unrecognised installed version '$odd' with -Force: continues"
    }
    foreach ($mode in @('empty', 'blank', 'missing', 'dword', 'multi', 'expand', 'lead', 'trail')) {
        Set-InstalledRaw $mode
        Assert-That ($null -ne (Get-InstalledVersion) -and (Get-InstalledVersion) -isnot [int]) "registry key present with $mode DisplayVersion: not reported as not installed"
        $r = Invoke-Run 'v0.1.0-alpha.2' $false $true
        Assert-That ($r.Code -eq 1 -and $r.Text -match 'Cannot determine the installed version' -and $r.Text -match 'Add -Force' -and $r.Text -notmatch 'not installed' -and $r.Text -notmatch '\[DryRun\]') "$mode DisplayVersion without -Force: fail closed (exit 1)"
        $r = Invoke-Run 'v0.1.0-alpha.2' $true $true
        Assert-That ($r.Code -eq 0 -and $r.Text -match 'not a recognised version' -and $r.Text -match '\[DryRun\]') "$mode DisplayVersion with -Force: continues"
    }
    Set-InstalledRaw 'empty'
    Set-Fake -Assets (New-Assets '0.1.0-alpha.2') -Sums "$fakeInstallerHash  AgentDock_0.1.0-alpha.2_x64-setup.exe`n"
    $script:InstallResult = '0.1.0-alpha.2'
    $r = Invoke-Run 'v0.1.0-alpha.2' $false $false @(0, 0)
    Assert-That ($r.Code -eq 1 -and $script:InstallerCalls -eq 0 -and (Get-GhLog) -notmatch 'release download') 'empty DisplayVersion, real run without -Force: nothing downloaded, installer not run'
    Reset-State $null
    Assert-That ($null -eq (Get-InstalledVersion)) 'registry key absent: reported as not installed ($null)'

    Reset-State '0.2.0-beta.1' '0.1.0-alpha.2'
    Set-Fake -Assets (New-Assets '0.1.0-alpha.2') -Sums "$fakeInstallerHash  AgentDock_0.1.0-alpha.2_x64-setup.exe`n"
    $r = Invoke-Run 'v0.1.0-alpha.2' $false $false @(0, 0)
    Assert-That ($r.Code -eq 1 -and $script:InstallerCalls -eq 0 -and $r.Text -match 'Cannot determine' -and (Get-GhLog) -notmatch 'release download' -and (Get-InstalledVersion) -ceq '0.2.0-beta.1') 'installed 0.2.0-beta.1, target alpha, no -Force: exit 1, nothing downloaded, installer not run'
    Reset-State $null
    $r = Invoke-Run 'v0.1.0-alpha.2' $false $true
    Assert-That ($r.Code -eq 0 -and $r.Text -match 'not installed') 'not installed: continues'

    # ---- -DryRun: never downloads, checks the release ----
    Set-Fake -Assets (New-Assets '0.1.0-alpha.3')
    Set-Installed '0.1.0-alpha.0'
    $r = Invoke-Run 'v0.1.0-alpha.3' $false $true
    Assert-That ($r.Code -eq 0 -and (Get-GhLog) -notmatch 'release download' -and (Get-GhLog) -match 'release view') 'dry run: views the release, never downloads'
    Assert-That ($script:InstallerCalls -eq 0 -and -not (Test-Path (Join-Path $scratch 'agentdock-install-v0.1.0-alpha.3'))) 'dry run: no installer run, no download dir'
    Set-Fake -Assets (New-Assets '0.1.0-alpha.3' $false)
    $r = Invoke-Run 'v0.1.0-alpha.3' $false $true
    Assert-That ($r.Code -eq -99 -and $r.Text -match 'EXCEPTION: Release v0.1.0-alpha.3 has no asset named SHA256SUMS.txt') 'dry run: missing SHA256SUMS.txt asset is an error (entry point exits 1)'
    Set-Fake -Assets (New-Assets '0.1.0-alpha.9')
    $r = Invoke-Run 'v0.1.0-alpha.3' $false $true
    Assert-That ($r.Code -eq -99 -and $r.Text -match 'EXCEPTION: .*no asset named AgentDock_0.1.0-alpha.3') 'dry run: missing installer asset is an error (entry point exits 1)'
    Set-Fake -ViewFail
    $r = Invoke-Run 'v0.1.0-alpha.3' $false $true
    Assert-That ($r.Code -eq -99 -and $r.Text -match 'EXCEPTION: gh release view v0.1.0-alpha.3 failed') 'dry run: release not found is an error (entry point exits 1, see below)'

    # ---- SHA256SUMS parsing ----
    $name = 'AgentDock_0.1.0-alpha.3_x64-setup.exe'
    $sumsFile = Join-Path $scratch 'parse-sums.txt'
    $h = 'a' * 64
    [IO.File]::WriteAllText($sumsFile, "$h  $name`n")
    Assert-That ((Get-ExpectedHash $sumsFile $name) -ceq $h) 'sums: correct entry'
    [IO.File]::WriteAllText($sumsFile, "$h *$name`r`n")
    Assert-That ((Get-ExpectedHash $sumsFile $name) -ceq $h) 'sums: binary-mode star and CRLF accepted'
    foreach ($case in @(
            @('different case in file name', "$h  $($name.ToUpper())`n"),
            @('duplicate entries', "$h  $name`n$h  $name`n"),
            @('entry for another file only', "$h  other.exe`n"),
            @('hash too short', "abc  $name`n"),
            @('empty file', ''))) {
        [IO.File]::WriteAllText($sumsFile, $case[1])
        $threw = $false; try { $null = Get-ExpectedHash $sumsFile $name } catch { $threw = $true }
        Assert-That $threw "sums: $($case[0]) is rejected"
    }

    # ---- full flow with test doubles: download, hash, process re-check, install, verify ----
    $ver = '0.1.0-alpha.4'
    $tag = "v$ver"
    $instName = "AgentDock_${ver}_x64-setup.exe"
    $work = Join-Path $scratch "agentdock-install-$tag"
    Set-Fake -Assets (New-Assets $ver) -Sums "$fakeInstallerHash  $instName`n"
    Reset-State '0.1.0-alpha.0' $ver
    $r = Invoke-Run $tag $false $false @(0, 0)
    Assert-That ($r.Code -eq 0 -and $script:InstallerCalls -eq 1 -and $r.Text -match 'SHA-256 OK' -and $r.Text -match "OK: AgentDock $ver") 'install: success path runs the installer once and verifies the version'
    Assert-That (-not (Test-Path $work)) 'install: download dir removed after success'
    Assert-That ((Get-InstalledVersion) -ceq $ver) 'install: registry version equals target'

    Reset-State '0.1.0-alpha.0' $ver
    Set-Fake -Assets (New-Assets $ver) -Sums ('b' * 64 + "  $instName`n")
    $r = Invoke-Run $tag $false $false @(0, 0)
    Assert-That ($r.Code -eq 1 -and $script:InstallerCalls -eq 0 -and $r.Text -match 'SHA-256 mismatch' -and -not (Test-Path $work)) 'install: wrong hash -> exit 1, installer not run, download dir deleted'
    Set-Fake -Assets (New-Assets $ver) -Sums "$fakeInstallerHash  other.exe`n"
    $r = Invoke-Run $tag $false $false @(0, 0)
    Assert-That ($r.Code -eq 1 -and $script:InstallerCalls -eq 0 -and $r.Text -match 'exactly one entry' -and -not (Test-Path $work)) 'install: no entry for the installer -> exit 1'
    Set-Fake -Assets (New-Assets $ver) -Sums "$fakeInstallerHash  $instName`n$fakeInstallerHash  $instName`n"
    $r = Invoke-Run $tag $false $false @(0, 0)
    Assert-That ($r.Code -eq 1 -and $script:InstallerCalls -eq 0 -and $r.Text -match 'exactly one entry' -and -not (Test-Path $work)) 'install: duplicate entry -> exit 1'
    Set-Fake -Assets (New-Assets $ver)
    $r = Invoke-Run $tag $false $false @(0, 0)
    Assert-That ($r.Code -eq 1 -and $script:InstallerCalls -eq 0 -and $r.Text -match 'was not downloaded' -and -not (Test-Path $work)) 'install: SHA256SUMS.txt missing from download -> exit 1'
    Set-Fake -Assets (New-Assets $ver) -Sums "$fakeInstallerHash  $instName`n" -NoInstaller
    $r = Invoke-Run $tag $false $false @(0, 0)
    Assert-That ($r.Code -eq 1 -and $script:InstallerCalls -eq 0 -and $r.Text -match 'was not downloaded' -and -not (Test-Path $work)) 'install: installer missing from download -> exit 1'

    # ---- installer failure paths ----
    Set-Fake -Assets (New-Assets $ver) -Sums "$fakeInstallerHash  $instName`n"
    Reset-State '0.1.0-alpha.0' '0.1.0-alpha.0'
    $r = Invoke-Run $tag $false $false @(0, 0)
    Assert-That ($r.Code -eq 1 -and $script:InstallerCalls -eq 1 -and $r.Text -match 'installed version is 0.1.0-alpha.0, expected 0.1.0-alpha.4' -and $r.Text -notmatch 'OK: AgentDock') 'installer returns 0 but registry still has another version -> exit 1'
    Reset-State $null $null
    $r = Invoke-Run $tag $false $false @(0, 0)
    Assert-That ($r.Code -eq 1 -and $script:InstallerCalls -eq 1 -and $r.Text -match 'installed version is \(none\), expected 0.1.0-alpha.4') 'installer returns 0 but registry has no version -> exit 1'
    Reset-State '0.1.0-alpha.0' $ver 7
    $r = Invoke-Run $tag $false $false @(0, 0)
    Assert-That ($r.Code -eq 1 -and $script:InstallerCalls -eq 1 -and $r.Text -match 'installer exited with code 7' -and $r.Text -notmatch 'OK: AgentDock') 'installer returns non-zero -> exit 1'

    # ---- B3: process checks, never kill ----
    Reset-State '0.1.0-alpha.0' $ver
    Set-Fake -Assets (New-Assets $ver) -Sums "$fakeInstallerHash  $instName`n"
    $r = Invoke-Run $tag $false $false @(1)
    Assert-That ($r.Code -eq 1 -and $r.Text -match 'close AgentDock' -and (Get-GhLog) -notmatch 'release download' -and $script:InstallerCalls -eq 0) 'running before download -> exit 1, nothing downloaded'
    $r = Invoke-Run $tag $false $false @(0, 1)
    Assert-That ($r.Code -eq 1 -and $r.Text -match 'started during the download' -and $script:InstallerCalls -eq 0 -and -not (Test-Path $work)) 'started during download -> exit 1, installer not run, download dir deleted'

    # ---- process lookup with a real process (a copy of ping.exe started by this test, unique name) ----
    $pingName = 'instscr-ping-' + [guid]::NewGuid().ToString('N').Substring(0, 12)
    $pingCopy = Join-Path $scratch "$pingName.exe"
    Copy-Item -LiteralPath (Join-Path $env:SystemRoot 'System32\PING.EXE') -Destination $pingCopy
    $before = @(& $realGetProcess -Name $pingName)
    $pingProc = Start-Process -FilePath $pingCopy -ArgumentList '-n', '60', '127.0.0.1' -PassThru -WindowStyle Hidden
    $pingPid = $pingProc.Id
    $found = @()
    for ($i = 0; $i -lt 100 -and $found.Count -eq 0; $i++) {
        $found = @(& $realGetProcess -Name $pingName)
        if ($found.Count -eq 0) { Start-Sleep -Milliseconds 100 }
    }
    Assert-That ($before.Count -eq 0 -and @($found | Where-Object { $_.Id -eq $pingPid }).Count -eq 1) 'process lookup: finds our own PID by the injected process name'
    Assert-That (@(& $realGetProcess -Name 'instscr-no-such-process').Count -eq 0) 'process lookup: unknown name is empty'
    Stop-Process -Id $pingPid -Force
    $pingProc.WaitForExit(10000) | Out-Null
    $pingPid = $null
    $left = @()
    for ($i = 0; $i -lt 100; $i++) {
        $left = @(& $realGetProcess -Name $pingName)
        if ($left.Count -eq 0) { break }
        Start-Sleep -Milliseconds 100
    }
    Assert-That ($left.Count -eq 0) 'process lookup: gone after our own PID was stopped'

    # ---- end to end through a child process (real entry point, fake gh; -DryRun only) ----
    Set-Fake -Assets (New-Assets '9.9.9-alpha.1')
    $c = Invoke-Child @('-Tag', 'v9.9.9-alpha.1', '-DryRun')
    Assert-That ($c.Code -eq 0 -and $c.Text -match '\[DryRun\]' -and (Get-GhLog) -notmatch 'release download') 'entry point: -DryRun exits 0 and never downloads'
    foreach ($bad in @('v9.9.9-alpha.1 ', "v9.9.9-alpha.1`n", 'v9.9.9-alpha.1x')) {
        Set-Fake -Assets (New-Assets '9.9.9-alpha.1')
        $c = Invoke-Child @('-Tag', $bad, '-DryRun')
        Assert-That ($c.Code -ne 0 -and (Test-TagValidationError $c.Text $bad) -and (Get-GhLog) -notmatch 'release') "entry point: tag with trailing garbage ($($bad.Length) chars) fails parameter validation before any gh call"
    }
    Set-Fake -Assets (New-Assets '9.9.9-alpha.1')
    $c = Invoke-Child @('-Tag', 'V0.1.0-ALPHA.1', '-DryRun')
    Assert-That ($c.Code -ne 0 -and (Test-TagValidationError $c.Text 'V0.1.0-ALPHA.1') -and (Get-GhLog) -notmatch 'release') 'entry point: upper-case tag fails parameter validation before any gh call'
    function Get-ChildKey([string]$Override, [bool]$WithDryRun) {
        $env:INSTSCR_UNINSTALL_KEY = $Override
        $dry = if ($WithDryRun) { ' -DryRun' } else { '' }
        $out = (& $psExe -NoProfile -ExecutionPolicy Bypass -Command ". '$ScriptPath'$dry; `$UninstallKey" 2>&1 | ForEach-Object { "$_" }) -join "`n"
        Remove-Item Env:\INSTSCR_UNINSTALL_KEY -ErrorAction SilentlyContinue
        return $out
    }
    foreach ($badKey in @('HKCU:\Other\instscr-x', 'HKLM:\Software\instscr-x', 'HKCU:\Software\', 'HKCU:\Softwarex\y',
            'HKCU:\Software\..\Environment', 'HKCU:\Software\.', 'HKCU:\Software\\', 'HKCU:\Software\x\..', 'hkcu:\software\..\Environment',
            'hkcu:\software\instscr-x', 'HKCU:\Software\x\', 'HKCU:\Software\x y', 'HKCU:\Software\x/y', 'HKCU:\Software\x ')) {
        $k = Get-ChildKey $badKey $true
        Assert-That ($k -like '*Uninstall\AgentDock') "override '$badKey' is ignored even with -DryRun, default key used"
    }
    $k = Get-ChildKey 'HKCU:\Software\instscr-ok\sub_1' $true
    Assert-That ($k -ceq 'HKCU:\Software\instscr-ok\sub_1') 'override under HKCU:\Software\ is honoured with -DryRun'
    $k = Get-ChildKey 'HKCU:\Software\instscr-ok' $false
    Assert-That ($k -like '*Uninstall\AgentDock') 'a valid override without -DryRun is ignored, default key used'
    Set-Installed '9.9.9-alpha.1'
    Set-Fake -Assets (New-Assets '9.9.9-alpha.1')
    $c = Invoke-Child @('-Tag', 'v9.9.9-alpha.1', '-DryRun')
    Assert-That ($c.Code -eq 0 -and $c.Text -match 'already installed' -and $c.Text -match 'Installed: 9\.9\.9-alpha\.1') 'entry point: reads the test key, not the real registry'
    Set-InstalledRaw 'empty'
    $c = Invoke-Child @('-Tag', 'v9.9.9-alpha.1', '-DryRun')
    Assert-That ($c.Code -eq 1 -and $c.Text -match 'Cannot determine the installed version' -and $c.Text -notmatch '\[DryRun\]') 'entry point: empty DisplayVersion exits 1 without -Force'
    $c = Invoke-Child @('-Tag', 'v9.9.9-alpha.1', '-DryRun', '-Force')
    Assert-That ($c.Code -eq 0 -and $c.Text -match '\[DryRun\]') 'entry point: empty DisplayVersion with -Force continues'
    Reset-State $null
    $c = Invoke-Child @('-Tag', 'v9.9.9-alpha.1', '-DryRun')
    Assert-That ($c.Code -eq 0 -and $c.Text -match 'not installed') 'entry point: absent test key counts as not installed'
    Set-Fake -Assets (New-Assets '9.9.9-alpha.1') -ViewFail
    $c = Invoke-Child @('-Tag', 'v9.9.9-alpha.1', '-DryRun')
    Assert-That ($c.Code -eq 1 -and $c.Text -match 'gh release view v9\.9\.9-alpha\.1 failed') 'entry point: release view failure with -DryRun exits 1 with the error text'
}
finally {
    if ($pingPid) { Stop-Process -Id $pingPid -Force -ErrorAction SilentlyContinue }
    if ($testKey -and (Test-Path $testKey)) { Remove-Item -Path $testKey -Recurse -Force -ErrorAction SilentlyContinue }
    $env:PATH = $origPath
    $env:TEMP = $origTemp
    $env:TMP = $origTemp
    Get-ChildItem Env: | Where-Object { $_.Name -like 'INSTSCR_*' } | ForEach-Object { Remove-Item "Env:\$($_.Name)" -ErrorAction SilentlyContinue }
    if ($scratch -like (Join-Path $origTemp 'instscr-test-*') -and (Test-Path $scratch)) {
        Remove-Item -LiteralPath $scratch -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Write-Host "Passed: $($script:Passed), failed: $($script:Failures)"
if ($script:Failures -gt 0) { exit 1 }
exit 0
