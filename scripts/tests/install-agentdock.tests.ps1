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
$psExe = (Get-Process -Id $PID).Path

try {
    $null = New-Item -ItemType Directory -Path $bin -Force
    $env:TEMP = $scratch
    $env:TMP = $scratch

    # ---- fake gh (a .cmd on PATH that runs fake-gh.ps1 with the same PowerShell host as this test) ----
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
    Assert-That $false "cips negative check"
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
    function Invoke-Installer([string]$Path) {
        $script:InstallerCalls++
        if ($script:InstallResult) { Set-Installed $script:InstallResult }
        return 0
    }
    function Set-Installed([string]$Version) {
        if ($Version) {
            $null = New-Item -Path $testKey -Force
            Set-ItemProperty -Path $testKey -Name DisplayVersion -Value $Version
        } elseif (Test-Path $testKey) { Remove-Item -Path $testKey -Recurse -Force }
    }
    function Invoke-Run([string]$Tag, [bool]$Force, [bool]$DryRun, [int[]]$Procs = @(0)) {
        $script:ProcCounts = $Procs
        $script:ProcCall = 0
        $script:InstallerCalls = 0
        $out = @()
        try { $out = @(Invoke-Main -Tag $Tag -Repo 'ChiJiun/agentdock' -Force $Force -DryRun $DryRun 6>&1) }
        catch { $out = @(1, "EXCEPTION: $($_.Exception.Message)") }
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
    Assert-That ((Resolve-LatestTag 'ChiJiun/agentdock') -ceq 'v0.1.0-alpha.10') 'latest: alpha.10 beats alpha.2 and alpha.9 although it is the oldest by createdAt'
    Set-Fake -Releases (New-Releases @(@('v0.1.9-alpha.50', '2026-12-20T10:00:00Z'), @('v0.2.0-alpha.0', '2026-12-01T10:00:00Z'), @('v0.1.0-alpha.99', '2026-12-21T10:00:00Z')))
    Assert-That ((Resolve-LatestTag 'ChiJiun/agentdock') -ceq 'v0.2.0-alpha.0') 'latest: numeric minor beats newer createdAt of older versions'
    Set-Fake -Releases (New-Releases @(, @('v1.0.0-alpha.3', '2026-12-01T10:00:00Z')))
    Assert-That ((Resolve-LatestTag 'ChiJiun/agentdock') -ceq 'v1.0.0-alpha.3') 'latest: a single release works'
    Set-Fake -Releases (New-Releases @(@('nightly', '2026-12-01T10:00:00Z'), @('V0.1.0-ALPHA.1', '2026-12-02T10:00:00Z')))
    $threw = $false; try { $null = Resolve-LatestTag 'ChiJiun/agentdock' } catch { $threw = $true }
    Assert-That $threw 'latest: no matching tag (case-sensitive) is an error'

    # ---- B2: version parsing and downgrade protection ----
    Assert-That ((Compare-VersionKey (ConvertTo-VersionKey '0.1.0-alpha.10') (ConvertTo-VersionKey 'v0.1.0-alpha.2')) -eq 1) 'compare: alpha.10 is greater than alpha.2'
    Assert-That ($null -eq (ConvertTo-VersionKey '0.1.0')) 'parse: non-alpha string is unknown'
    Assert-That ($null -eq (ConvertTo-VersionKey '99999999999.0.0-alpha.0')) 'parse: overflow is unknown'

    Set-Fake -Assets (New-Assets '0.1.0-alpha.2')
    Set-Installed '0.1.0-alpha.10'
    $r = Invoke-Run 'v0.1.0-alpha.2' $false $true
    Assert-That ($r.Code -eq 1 -and $r.Text -match 'newer than target') 'downgrade alpha.10 -> alpha.2 is refused (exit 1)'
    $r = Invoke-Run 'v0.1.0-alpha.2' $true $true
    Assert-That ($r.Code -eq 0 -and $r.Text -match '\[DryRun\]') 'downgrade with -Force is allowed'
    Set-Installed '0.1.0-alpha.2'
    Set-Content -LiteralPath $env:INSTSCR_LOG -Value '' -Encoding ASCII
    $r = Invoke-Run 'v0.1.0-alpha.2' $false $true
    Assert-That ($r.Code -eq 0 -and $r.Text -match 'already installed') 'same version: already up to date (exit 0)'
    Assert-That ((Get-GhLog) -notmatch 'release view') 'same version: no further gh call'
    Set-Installed 'weird build'
    $r = Invoke-Run 'v0.1.0-alpha.2' $false $true
    Assert-That ($r.Code -eq 0 -and $r.Text -match 'not a recognised version' -and $r.Text -match '\[DryRun\]') 'unparsable installed version: note printed, continues'
    Set-Installed $null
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
    Assert-That ($r.Code -eq 1 -and $r.Text -match 'SHA256SUMS.txt') 'dry run: missing SHA256SUMS.txt asset is exit 1'
    Set-Fake -Assets (New-Assets '0.1.0-alpha.9')
    $r = Invoke-Run 'v0.1.0-alpha.3' $false $true
    Assert-That ($r.Code -eq 1 -and $r.Text -match 'no asset named AgentDock_0.1.0-alpha.3') 'dry run: missing installer asset is exit 1'
    Set-Fake -ViewFail
    $r = Invoke-Run 'v0.1.0-alpha.3' $false $true
    Assert-That ($r.Code -eq 1) 'dry run: release not found is exit 1'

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
    $script:InstallResult = $ver
    Set-Fake -Assets (New-Assets $ver) -Sums "$fakeInstallerHash  $instName`n"
    Set-Installed '0.1.0-alpha.0'
    $r = Invoke-Run $tag $false $false @(0, 0)
    Assert-That ($r.Code -eq 0 -and $script:InstallerCalls -eq 1 -and $r.Text -match 'SHA-256 OK' -and $r.Text -match "OK: AgentDock $ver") 'install: success path runs the installer once and verifies the version'
    Assert-That (-not (Test-Path $work)) 'install: download dir removed after success'
    Assert-That ((Get-InstalledVersion) -ceq $ver) 'install: registry version equals target'

    Set-Installed '0.1.0-alpha.0'
    Set-Fake -Assets (New-Assets $ver) -Sums ('b' * 64 + "  $instName`n")
    $r = Invoke-Run $tag $false $false @(0, 0)
    Assert-That ($r.Code -eq 1 -and $script:InstallerCalls -eq 0 -and $r.Text -match 'mismatch' -and -not (Test-Path $work)) 'install: wrong hash -> exit 1, installer not run, download dir deleted'
    Set-Fake -Assets (New-Assets $ver) -Sums "$fakeInstallerHash  other.exe`n"
    $r = Invoke-Run $tag $false $false @(0, 0)
    Assert-That ($r.Code -eq 1 -and $script:InstallerCalls -eq 0 -and -not (Test-Path $work)) 'install: no entry for the installer -> exit 1'
    Set-Fake -Assets (New-Assets $ver) -Sums "$fakeInstallerHash  $instName`n$fakeInstallerHash  $instName`n"
    $r = Invoke-Run $tag $false $false @(0, 0)
    Assert-That ($r.Code -eq 1 -and $script:InstallerCalls -eq 0 -and -not (Test-Path $work)) 'install: duplicate entry -> exit 1'
    Set-Fake -Assets (New-Assets $ver)
    $r = Invoke-Run $tag $false $false @(0, 0)
    Assert-That ($r.Code -eq 1 -and $script:InstallerCalls -eq 0 -and -not (Test-Path $work)) 'install: SHA256SUMS.txt missing from download -> exit 1'
    Set-Fake -Assets (New-Assets $ver) -Sums "$fakeInstallerHash  $instName`n" -NoInstaller
    $r = Invoke-Run $tag $false $false @(0, 0)
    Assert-That ($r.Code -eq 1 -and $script:InstallerCalls -eq 0 -and -not (Test-Path $work)) 'install: installer missing from download -> exit 1'

    # ---- B3: process checks, never kill ----
    Set-Fake -Assets (New-Assets $ver) -Sums "$fakeInstallerHash  $instName`n"
    $r = Invoke-Run $tag $false $false @(1)
    Assert-That ($r.Code -eq 1 -and $r.Text -match 'close AgentDock' -and (Get-GhLog) -notmatch 'release download' -and $script:InstallerCalls -eq 0) 'running before download -> exit 1, nothing downloaded'
    $r = Invoke-Run $tag $false $false @(0, 1)
    Assert-That ($r.Code -eq 1 -and $r.Text -match 'started during the download' -and $script:InstallerCalls -eq 0 -and -not (Test-Path $work)) 'started during download -> exit 1, installer not run, download dir deleted'

    # ---- process lookup with a real process (a copy of ping.exe started by this test) ----
    $pingCopy = Join-Path $scratch 'instscr-ping.exe'
    Copy-Item -LiteralPath (Join-Path $env:SystemRoot 'System32\PING.EXE') -Destination $pingCopy
    $before = @(& $realGetProcess -Name 'instscr-ping')
    $pingProc = Start-Process -FilePath $pingCopy -ArgumentList '-n', '60', '127.0.0.1' -PassThru -WindowStyle Hidden
    $pingPid = $pingProc.Id
    Start-Sleep -Milliseconds 500
    $found = @(& $realGetProcess -Name 'instscr-ping')
    Assert-That ($before.Count -eq 0 -and $found.Count -eq 1 -and $found[0].Id -eq $pingPid) 'process lookup: finds only the injected process name'
    Assert-That (@(& $realGetProcess -Name 'instscr-no-such-process').Count -eq 0) 'process lookup: unknown name is empty'
    Stop-Process -Id $pingPid -Force
    $pingProc.WaitForExit(5000) | Out-Null
    $pingPid = $null
    Assert-That (@(& $realGetProcess -Name 'instscr-ping').Count -eq 0) 'process lookup: empty after our own PID was stopped'

    # ---- end to end through a child process (real entry point, -DryRun only, fake gh) ----
    Set-Fake -Assets (New-Assets '9.9.9-alpha.1')
    $childOut = & $psExe -NoProfile -ExecutionPolicy Bypass -File $ScriptPath -Tag v9.9.9-alpha.1 -DryRun 2>&1 | ForEach-Object { "$_" }
    $childCode = $LASTEXITCODE
    Assert-That ($childCode -eq 0 -and ($childOut -join "`n") -match '\[DryRun\]' -and (Get-GhLog) -notmatch 'release download') 'entry point: -DryRun exits 0 and never downloads'
    $ErrorActionPreference = 'Continue'
    $null = & $psExe -NoProfile -ExecutionPolicy Bypass -File $ScriptPath -Tag 'v9.9.9-alpha.1 ' -DryRun 2>&1
    $badCode = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    Assert-That ($badCode -ne 0) 'entry point: a tag with trailing garbage is rejected'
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
