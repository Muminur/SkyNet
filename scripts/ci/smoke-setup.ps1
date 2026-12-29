<#
.SYNOPSIS
    Try a built SkyNet-Setup.exe on a clean GitHub runner: install it, use the
    installed programs for a dry run, remove it; then install it over the
    previous release, after an upgrade that was made to fail.

.DESCRIPTION
    release.yml runs it before anything is published. Every install is without
    a window and without the speech model.

      1. The app's MSI removes an older SkyNet inside its own transaction.
      2. A first install: the files, all of them signed or none, the shortcut, one entry in Apps & features,
         both programs, a dry run, and nothing of the program left at the end.
      3. An upgrade of the previous release that fails after its files were
         copied: the previous release is back, unchanged.
      4. The upgrade itself, while the previous SkyNet runs: the new version,
         one entry, no old process, settings and history kept, a dry run.
      5. "Remove my data": all of it is gone, except a file that is held open,
         which is named in the list; nothing beside it or behind a link.

    The dry run is the installed app with the scripted Demo model (no key, and
    nothing is clicked or typed): skynet.exe starts its own brain on a free
    port and connects to it, and `skynet-brain.exe mcp` gives them the task.

    It installs and removes SkyNet for the current user and writes its
    settings, so it refuses to run anywhere but on GitHub Actions, or where
    SkyNet is already installed.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Setup,
    # The version Apps & features and skynet-brain must report.
    [Parameter(Mandatory)][string]$Version,
    # The app's MSI that is inside $Setup (a copy of it is made to fail).
    [Parameter(Mandatory)][string]$Msi,
    # The speech model's MSI, which $Setup downloads files for.
    [Parameter(Mandatory)][string]$ModelMsi,
    # How they were signed (packaging\windows\sign.ps1): all of them, or none.
    [Parameter(Mandatory)][ValidateSet('none', 'test')][string]$Signing,
    # The setup of the newest release before $Version, and its version.
    [Parameter(Mandatory)][string]$PreviousSetup,
    [Parameter(Mandatory)][string]$PreviousVersion
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'this installs and removes SkyNet: it only runs on GitHub Actions' }

. (Join-Path $PSScriptRoot 'msi.ps1')
# What is piped to a program: UTF-8 without the mark that would break its first line.
[Console]::InputEncoding = New-Object Text.UTF8Encoding $false

$Setup = (Resolve-Path $Setup).Path
$Msi = (Resolve-Path $Msi).Path
$ModelMsi = (Resolve-Path $ModelMsi).Path
$sign = Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) 'packaging\windows\sign.ps1'
$PreviousSetup = (Resolve-Path $PreviousSetup).Path
$installed = Join-Path $env:LOCALAPPDATA 'Programs\SkyNet'
$app = Join-Path $installed 'skynet.exe'
$brain = Join-Path $installed 'skynet-brain.exe'
$shortcut = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\SkyNet.lnk'
$settings = Join-Path $env:APPDATA 'SkyNet\settings.json'
$history = Join-Path $env:LOCALAPPDATA 'SkyNet\history.json'
$logs = Join-Path $env:LOCALAPPDATA 'SkyNet\Logs'
$models = Join-Path $env:USERPROFILE '.skynet\models'
$work = Join-Path $env:RUNNER_TEMP 'skynet-smoke'
New-Item -ItemType Directory -Force $work | Out-Null

# Run a program without a window, at most $Seconds, and want its exit code.
function Invoke-Timed {
    param([string]$What, [string]$Exe, [string[]]$Arguments, [int]$Seconds, [string]$Log, [int]$ExitCode = 0)
    Write-Host "${What}: $Exe $($Arguments -join ' ')"
    $p = Start-Process -FilePath $Exe -ArgumentList $Arguments -PassThru
    $null = $p.Handle # keeps ExitCode readable after the exit
    $done = $p.WaitForExit($Seconds * 1000)
    if (-not $done) { & taskkill.exe /T /F /PID $p.Id | Out-Null }
    if (-not $done -or $p.ExitCode -ne $ExitCode) {
        if ($Log -and (Test-Path $Log)) { Get-Content $Log -Tail 80 | Write-Host }
        if (-not $done) { throw "$What did not finish in $Seconds s" }
        throw "$What ended with exit code $($p.ExitCode), not $ExitCode"
    }
}

# Ask again until the answer is true or something, at most $Seconds.
function Wait-Until {
    param([string]$What, [int]$Seconds, [scriptblock]$Test)
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        $answer = & $Test
        if ($answer) { return $answer }
        if ($clock.Elapsed.TotalSeconds -gt $Seconds) { throw "$What did not happen in $Seconds s" }
        Start-Sleep -Milliseconds 500
    }
}

# What Apps & features shows for SkyNet (entries marked SystemComponent are hidden).
function Get-AppEntry {
    Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*' -ErrorAction SilentlyContinue | Where-Object {
        $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -eq 'SkyNet' -and
        -not ($_.PSObject.Properties['SystemComponent'] -and $_.SystemComponent -eq 1)
    }
}

# The processes of the installed SkyNet. Path is read once: it turns null when the
# process ends, also between two reads.
function Get-Running {
    Get-Process -Name skynet, skynet-brain -ErrorAction SilentlyContinue | Where-Object {
        $path = $_.Path
        $path -and $path.StartsWith("$installed\", [StringComparison]::OrdinalIgnoreCase)
    }
}

function Install-Setup {
    param([string]$What, [string]$Exe, [string]$Name, [string[]]$Options = @())
    $log = Join-Path $work "$Name.log"
    Invoke-Timed $What $Exe (@('/quiet', '/norestart', '/log', "`"$log`"") + $Options) 300 $log
}

# SkyNet $Want is installed, whole and once, for Windows Installer too.
function Assert-Installed {
    param([string]$Want)
    foreach ($name in 'skynet.exe', 'skynet-brain.exe', 'DirectML.dll', 'vcruntime140.dll', 'msvcp140.dll', 'LICENSE.txt', 'skynet.ico') {
        if (-not (Test-Path (Join-Path $installed $name))) { throw "$name is not installed" }
    }
    if (-not (Test-Path $shortcut)) { throw 'no Start menu shortcut' }
    $entries = @(Get-AppEntry)
    if ($entries.Count -ne 1) { throw "Apps & features shows $($entries.Count) SkyNet entries, not one" }
    $exactly = "^$([regex]::Escape($Want))(\.0)?$"
    if ($entries[0].DisplayVersion -notmatch $exactly) { throw "Apps & features says $($entries[0].DisplayVersion), not $Want" }
    $products = @(Get-RelatedProductVersion (Get-MsiProperty $Msi 'UpgradeCode'))
    if ($products.Count -ne 1 -or $products[0] -notmatch $exactly) {
        throw "Windows Installer has the SkyNet products [$($products -join ', ')], not only $Want"
    }
    $said = & $brain --version | Out-String
    if ($LASTEXITCODE -ne 0) { throw "skynet-brain.exe --version failed (exit $LASTEXITCODE)" }
    if ($said.Trim() -cne "skynet-brain $Want") { throw "skynet-brain.exe says '$($said.Trim())', not $Want" }
    Write-Host "SkyNet $Want is installed: $($said.Trim())"
}

# What was built and what is on this PC now is signed, or none of it is: also the
# setup's engine and the MSI that Windows keeps for the uninstall, which show
# that the parts inside the setup were signed before it was put together.
function Assert-SignedAlike {
    $kept = (@(Get-AppEntry)[0]).BundleCachePath
    $cache = Join-Path $env:LOCALAPPDATA 'Package Cache'
    $keptMsi = @(Get-ChildItem -Recurse -File $cache -Filter "SkyNet-$Version-x64.msi")
    if ($keptMsi.Count -ne 1) { throw "$cache has $($keptMsi.Count) copies of SkyNet's MSI, not one" }
    & $sign -Mode $Signing -Check -Files $Setup, $Msi, $ModelMsi, $app, $brain, $kept, $keptMsi[0].FullName
}

# release.py refuses to publish a setup in which it finds the name of the test
# certificate. So that name must be readable in a setup that has the signature.
function Assert-NameInSetup {
    $name = [regex]::Match([IO.File]::ReadAllText((Join-Path $PSScriptRoot 'release.py')), '(?m)^TEST_SIGNER = b"(.+)"').Groups[1].Value
    if (-not $name) { throw 'release.py has no TEST_SIGNER' }
    $there = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($Setup)).Contains($name)
    if ($there -ne ($Signing -eq 'test')) { throw "signing mode '$Signing', and '$name' in the setup: $there" }
    Write-Host "release.py would $(if ($there) { 'refuse to publish this setup: it names the test certificate' } else { 'not see a test certificate' })"
}

function Uninstall-Setup {
    param([string]$Name, [string[]]$Options = @())
    $log = Join-Path $work "$Name.log"
    Invoke-Timed 'Removing' $Setup (@('/uninstall', '/quiet', '/norestart', '/log', "`"$log`"") + $Options) 300 $log
    foreach ($path in $installed, $shortcut, 'HKCU:\Software\SkyNet\Installer') {
        if (Test-Path $path) { throw "$path is still there after the uninstall" }
    }
    if (@(Get-AppEntry).Count -ne 0) { throw 'Apps & features still lists SkyNet after the uninstall' }
    if (@(Get-RelatedProductVersion (Get-MsiProperty $Msi 'UpgradeCode')).Count -ne 0) {
        throw 'Windows Installer still has SkyNet after the uninstall'
    }
}

# Start the installed app in the tray, as at sign-in, and wait for its own brain.
function Start-App {
    Write-Host "Starting $app"
    Start-Process -FilePath $app -ArgumentList '--tray'
    Wait-Until 'skynet.exe starting its brain' 60 { Get-Running | Where-Object { $_.Name -eq 'skynet-brain' } } | Out-Null
}

function Stop-App {
    Get-Running | Stop-Process -Force -ErrorAction SilentlyContinue
    Wait-Until 'SkyNet ending' 30 { @(Get-Running).Count -eq 0 } | Out-Null
}

# One MCP tool of the brain on $Port, through the installed skynet-brain.exe.
function Invoke-Tool {
    param([int]$Port, [string]$Name, [hashtable]$Arguments = @{})
    $request = @{ jsonrpc = '2.0'; id = 1; method = 'tools/call'; params = @{ name = $Name; arguments = $Arguments } }
    $env:SKYNET_PORT = "$Port"
    try {
        $reply = $request | ConvertTo-Json -Compress -Depth 8 | & $brain mcp | Out-String
    } finally {
        Remove-Item Env:\SKYNET_PORT
    }
    if (-not $reply.Trim()) { throw "skynet-brain.exe mcp did not answer $Name" }
    return ($reply | ConvertFrom-Json).result
}

# The Demo tasks in the installed app's history with their steps carried out.
function Get-DemoTask {
    if (-not (Test-Path $history)) { return }
    $file = Get-Content -Raw -Encoding UTF8 $history | ConvertFrom-Json
    $file.tasks | Where-Object { $_.title -eq $demo -and $_.state -eq 'done' -and @($_.steps | Where-Object { $_.ok }).Count -gt 0 }
}
$demo = 'show me a dry run'

function Invoke-DryRun {
    $before = @(Get-DemoTask).Count
    Start-App
    try {
        # Where that brain listens: its control file. Never the default port.
        $port = Wait-Until "the brain's control file" 30 {
            $ids = @(Get-Running | ForEach-Object { $_.Id })
            Get-ChildItem (Join-Path $env:USERPROFILE '.skynet') -Filter 'control-*.json' -ErrorAction SilentlyContinue | ForEach-Object {
                # A starting brain removes the files of ended ones, also while this reads.
                $text = Get-Content -Raw $_.FullName -ErrorAction SilentlyContinue
                if (-not $text) { return }
                $file = $text | ConvertFrom-Json
                if ($file.app -and $ids -contains $file.pid) { $file.ws_port }
            } | Select-Object -First 1
        }
        if ($port -eq 8765) { throw 'the app started its brain on the default port' }
        Write-Host "The brain listens on 127.0.0.1:$port"
        # Without the app the mcp process would answer by itself, and the
        # next one would not know the task: only the brain keeps it.
        $status = Wait-Until 'the app connecting to its brain' 60 {
            $started = Invoke-Tool $port 'skynet_run_task' @{ text = $demo; mode = 'dry-run' }
            if ($started.isError) { Write-Host "  not yet: $($started.content[0].text)"; return }
            $id = $started.structuredContent.task_id
            $status = Invoke-Tool $port 'skynet_task_status' @{ id = $id }
            if ($status.isError) { Write-Host "  not yet: $($status.content[0].text)"; return }
            $status.structuredContent
        }
        $id = $status.task_id
        $status = Wait-Until 'the end of the dry run' 60 {
            $now = Invoke-Tool $port 'skynet_task_status' @{ id = $id }
            if ($now.isError) { throw "the dry run was lost: $($now.content[0].text)" }
            if ($now.structuredContent.state -ne 'active') { $now.structuredContent }
        }
        Write-Host "The dry run: $($status | ConvertTo-Json -Compress -Depth 5)"
        if ($status.state -ne 'done') { throw "the dry run ended $($status.state)" }
        # The app's own record: it got the brain's commands and answered them.
        Wait-Until "the dry run in the app's history" 15 { @(Get-DemoTask).Count -gt $before } | Out-Null
        foreach ($step in @(Get-DemoTask)[-1].steps) { Write-Host "  $($step.line)" }
    } catch {
        Get-ChildItem $logs -ErrorAction SilentlyContinue | ForEach-Object {
            Write-Host "--- $($_.Name)"
            Get-Content $_.FullName -Tail 60 | Write-Host
            Copy-Item $_.FullName $work -Force
        }
        throw
    } finally {
        Stop-App
    }
}

if ((Test-Path $installed) -or @(Get-AppEntry).Count -ne 0) { throw 'SkyNet is already installed here' }

Assert-NameInSetup

Write-Host '== 1. The MSI removes an older SkyNet inside its transaction'
Assert-RemovalInTransaction $Msi

Write-Host '== 2. A first install'
Install-Setup 'Installing' $Setup 'install' @('InstallSpeechModel=0')
Assert-Installed $Version
Assert-SignedAlike

# Again without a word about the speech model: leaving it out is remembered.
Install-Setup 'Installing again' $Setup 'again'
if (Test-Path $models) { throw 'the second run installed the speech model that the first left out' }

$shots = Join-Path $work 'shots'
Invoke-Timed 'Drawing the windows' $app @('--shots', "`"$shots`"") 300
$pictures = @(Get-ChildItem $shots -Filter *.png -ErrorAction SilentlyContinue | Where-Object { $_.Length -gt 0 })
Write-Host "skynet.exe --shots: $($pictures.Count) pictures"
if ($pictures.Count -eq 0) { throw 'skynet.exe --shots drew nothing' }

# As the first-run setup leaves them: the disclosure accepted, the Demo model.
New-Item -ItemType Directory -Force (Split-Path $settings) | Out-Null
$chosen = @{ provider = 'fake:demo'; decider = 'local'; mode = 'dry-run'; disclosure = 99; onboarding = 99; countdown_s = 7 }
[IO.File]::WriteAllText($settings, ($chosen | ConvertTo-Json))
Invoke-DryRun
Uninstall-Setup 'uninstall'

Write-Host "== 3. An upgrade of SkyNet $PreviousVersion that fails"
Install-Setup "Installing SkyNet $PreviousVersion" $PreviousSetup 'previous' @('InstallSpeechModel=0')
Assert-Installed $PreviousVersion
$before = @(Get-ChildItem -Recurse -File $installed | Get-FileHash | ForEach-Object { "$($_.Hash) $($_.Path)" })
$failing = Join-Path $work 'failing.msi'
New-FailingMsi $Msi $failing
$log = Join-Path $work 'failing.log'
Invoke-Timed 'Upgrading, to fail at the end' 'msiexec.exe' @('/i', "`"$failing`"", '/qn', '/norestart', '/l*v', "`"$log`"") 300 $log -ExitCode 1603
if (-not (Select-String -Path $log -SimpleMatch "CustomAction $FailingAction returned actual error code" -Quiet)) {
    throw "the upgrade failed, but not where it was made to: see $log"
}
if (-not (Test-Path $installed)) { throw "the failed upgrade removed SkyNet ${PreviousVersion}: no SkyNet is installed" }
$after = @(Get-ChildItem -Recurse -File $installed | Get-FileHash | ForEach-Object { "$($_.Hash) $($_.Path)" })
if ($changed = Compare-Object $before $after) {
    throw "the failed upgrade changed SkyNet ${PreviousVersion}:`n$($changed | Out-String)"
}
Assert-Installed $PreviousVersion

Write-Host "== 4. The upgrade of SkyNet $PreviousVersion, while it runs"
Start-App
$old = @(Get-Running | ForEach-Object { $_.Id })
Install-Setup 'Upgrading' $Setup 'upgrade'
$left = @(Get-Process -Id $old -ErrorAction SilentlyContinue)
if ($left.Count -ne 0) { throw "still running after the upgrade: $($left | Out-String)" }
Assert-Installed $Version
Assert-SignedAlike
if (Test-Path $models) { throw 'the upgrade installed the speech model that was left out' }
# Only the lines that installer/README.md calls harmless.
$log = Get-Content (Join-Path $work 'upgrade.log')
$errors = @($log | Where-Object { $_ -match '\]e\d{3}:' })
$errors | ForEach-Object { Write-Host "  $_" }
$other = @($errors | Where-Object { $_ -notmatch '\]e000: Error 0x80070003: (CreateProcessW failed|Failed to (create embedded process|run bundle as embedded|configure per-user related bundle))' })
if ($other.Count -ne 0) { throw "the upgrade's log has other errors:`n$($other -join "`n")" }
if (-not ($log -match 'Apply complete, result: 0x0,')) { throw "the upgrade's log has no 'Apply complete, result: 0x0'" }
if ((Get-Content -Raw $settings | ConvertFrom-Json).countdown_s -ne 7) { throw 'the upgrade lost the settings' }
if (@(Get-DemoTask).Count -eq 0) { throw 'the upgrade lost the history' }
Invoke-DryRun
Uninstall-Setup 'uninstall-upgraded'
if (-not (Test-Path $settings)) { throw 'the uninstall removed the settings without being asked' }

Write-Host '== 5. "Remove my data"'
$roaming = Split-Path $settings
$local = Split-Path $history
$brainHome = Join-Path $env:USERPROFILE '.skynet'
$list = Join-Path $env:LOCALAPPDATA 'Temp\SkyNet-data-removal.txt'
# Not SkyNet's: a folder beside its own, which a junction in SkyNet's leads to.
$beside = Join-Path $env:LOCALAPPDATA 'SkyNet-beside'
New-Item -ItemType Directory -Force $beside | Out-Null
Set-Content (Join-Path $beside 'mine.txt') 'mine'
New-Item -ItemType Junction -Path (Join-Path $local 'junction') -Target $beside | Out-Null
& cmdkey.exe /generic:SkyNet/SMOKE_TEST /user:smoke /pass:not-a-key | Out-Null
if ((& cmdkey.exe /list | Out-String) -notmatch 'SMOKE_TEST') { throw 'could not store the test key' }

Install-Setup 'Installing' $Setup 'install-data' @('InstallSpeechModel=0')
$heldPath = Join-Path $local 'held.txt'
$held = [IO.File]::Open($heldPath, 'Create', 'ReadWrite', 'None')
try {
    Uninstall-Setup 'uninstall-data-held' @('RemoveUserData=1')
} finally {
    $held.Dispose()
}
$said = Get-Content -Raw $list
Write-Host $said
# (With case: the first heading says "removed:" too.)
$still, $removed = $said -csplit 'Removed:', 2
if ($still -notmatch 'STILL ON THIS PC' -or -not $still.Contains($heldPath)) { throw 'the list does not name the held file' }
if (-not $removed) { throw 'the list does not say what was removed' }
$left = @(Get-ChildItem -Recurse -Force $local | ForEach-Object { $_.FullName })
if ($left.Count -ne 1 -or $left[0] -ne $heldPath) { throw "not only the held file stayed: $($left -join ', ')" }
if (Test-Path $roaming) { throw "$roaming is still there" }
if ((& cmdkey.exe /list | Out-String) -match 'SMOKE_TEST') { throw 'the saved key is still there' }

# Again with nothing in the way: no folder comes back, not even for a log.
Install-Setup 'Installing again' $Setup 'install-data-again' @('InstallSpeechModel=0')
Uninstall-Setup 'uninstall-data' @('RemoveUserData=1')
$said = Get-Content -Raw $list
Write-Host $said
if ($said -match 'STILL ON THIS PC') { throw 'something was not removed' }
foreach ($path in $roaming, $local, $brainHome) {
    if (Test-Path $path) { throw "$path is still there: $(Get-ChildItem -Recurse -Force $path | Out-String)" }
}
if ((Get-Content (Join-Path $beside 'mine.txt')) -ne 'mine') { throw "a folder that is not SkyNet's was changed" }

Write-Host "SkyNet $Version installs, runs, upgrades $PreviousVersion, survives a failed upgrade, uninstalls and removes its data when asked."
