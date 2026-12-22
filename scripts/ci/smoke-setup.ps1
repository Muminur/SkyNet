<#
.SYNOPSIS
    Try a built SkyNet-Setup.exe on a clean GitHub runner: install it without a
    window and without the speech model, run both programs, remove it, and
    check that nothing of the program is left.

.DESCRIPTION
    release.yml runs it before anything is published. It installs and removes
    SkyNet for the current user, so it refuses to run anywhere but on GitHub
    Actions, or where SkyNet is already installed.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Setup,
    # The version Apps & features and skynet-brain must report.
    [Parameter(Mandatory)][string]$Version
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'this installs and removes SkyNet: it only runs on GitHub Actions' }

$Setup = (Resolve-Path $Setup).Path
$installed = Join-Path $env:LOCALAPPDATA 'Programs\SkyNet'
$shortcut = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\SkyNet.lnk'
$models = Join-Path $env:USERPROFILE '.skynet\models'
$work = Join-Path $env:RUNNER_TEMP 'skynet-smoke'
New-Item -ItemType Directory -Force $work | Out-Null

# Run a program without a window, at most $Seconds, and want exit code 0.
function Invoke-Timed {
    param([string]$What, [string]$Exe, [string[]]$Arguments, [int]$Seconds, [string]$Log)
    Write-Host "${What}: $Exe $($Arguments -join ' ')"
    $p = Start-Process -FilePath $Exe -ArgumentList $Arguments -PassThru
    $null = $p.Handle # keeps ExitCode readable after the exit
    $done = $p.WaitForExit($Seconds * 1000)
    if (-not $done) { & taskkill.exe /T /F /PID $p.Id | Out-Null }
    if (-not $done -or $p.ExitCode -ne 0) {
        if ($Log -and (Test-Path $Log)) { Get-Content $Log -Tail 80 | Write-Host }
        if (-not $done) { throw "$What did not finish in $Seconds s" }
        throw "$What failed (exit $($p.ExitCode))"
    }
}

# What Apps & features shows for SkyNet (entries marked SystemComponent are hidden).
function Get-AppEntry {
    Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*' -ErrorAction SilentlyContinue | Where-Object {
        $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -eq 'SkyNet' -and
        -not ($_.PSObject.Properties['SystemComponent'] -and $_.SystemComponent -eq 1)
    }
}

if ((Test-Path $installed) -or @(Get-AppEntry).Count -ne 0) { throw 'SkyNet is already installed here' }

$log = Join-Path $work 'install.log'
Invoke-Timed 'Installing' $Setup @('/quiet', '/norestart', '/log', "`"$log`"", 'InstallSpeechModel=0') 300 $log
$files = 'skynet.exe', 'skynet-brain.exe', 'DirectML.dll', 'vcruntime140.dll', 'msvcp140.dll', 'LICENSE.txt', 'skynet.ico'
foreach ($name in $files) {
    if (-not (Test-Path (Join-Path $installed $name))) { throw "$name was not installed" }
}
if (-not (Test-Path $shortcut)) { throw 'no Start menu shortcut' }
$entries = @(Get-AppEntry)
if ($entries.Count -ne 1) { throw "Apps & features shows $($entries.Count) SkyNet entries, not one" }
if ($entries[0].DisplayVersion -notlike "$Version*") { throw "Apps & features says $($entries[0].DisplayVersion), not $Version" }

# Again without a word about the speech model: leaving it out is remembered.
$log = Join-Path $work 'again.log'
Invoke-Timed 'Installing again' $Setup @('/quiet', '/norestart', '/log', "`"$log`"") 300 $log
if (Test-Path $models) { throw 'the second run installed the speech model that the first left out' }

$said = & (Join-Path $installed 'skynet-brain.exe') --version | Out-String
if ($LASTEXITCODE -ne 0) { throw "skynet-brain.exe --version failed (exit $LASTEXITCODE)" }
Write-Host "skynet-brain.exe --version: $said"
if ($said -notmatch [regex]::Escape($Version)) { throw "skynet-brain.exe does not say it is $Version" }

$shots = Join-Path $work 'shots'
Invoke-Timed 'Drawing the windows' (Join-Path $installed 'skynet.exe') @('--shots', "`"$shots`"") 300
$pictures = @(Get-ChildItem $shots -Filter *.png -ErrorAction SilentlyContinue | Where-Object { $_.Length -gt 0 })
Write-Host "skynet.exe --shots: $($pictures.Count) pictures"
if ($pictures.Count -eq 0) { throw 'skynet.exe --shots drew nothing' }

$log = Join-Path $work 'uninstall.log'
Invoke-Timed 'Removing' $Setup @('/uninstall', '/quiet', '/norestart', '/log', "`"$log`"") 300 $log
foreach ($path in $installed, $shortcut, 'HKCU:\Software\SkyNet\Installer') {
    if (Test-Path $path) { throw "$path is still there after the uninstall" }
}
if (@(Get-AppEntry).Count -ne 0) { throw 'Apps & features still lists SkyNet after the uninstall' }
Write-Host "SkyNet $Version installs, runs and uninstalls."
