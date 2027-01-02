<#
.SYNOPSIS
Runs SkyNet's real-desktop tests on this PC and writes down what came out.

.DESCRIPTION
THIS MOVES THE REAL MOUSE AND PRESSES REAL KEYS. It opens and closes small
test windows, and a test page in each of Microsoft Edge, Google Chrome, Brave
and Mozilla Firefox that this PC has (each with a new, empty profile, never
yours). Save your work, close what you do not want touched, and leave the PC
alone until it is done (about 10 minutes, more the first time, when it builds
SkyNet). It asks before it starts.

It needs what "Build from source" in README.md needs, an unlocked desktop, and
for the Drive tests a Python with SkyNet's brain in .venv (CONTRIBUTING.md).
It reads no SkyNet settings, keys or history, starts no installed SkyNet, and
sends nothing anywhere: a scripted stand-in answers instead of a model.

The result is a Markdown file without names or folders of yours. Paste it into
docs/windows-verification.md, or into an issue.

CI only checks that this file parses. It is never run there.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File clients\scripts\desktop-checks.ps1
#>
[CmdletBinding()]
param(
    # Where the result goes.
    [string]$Out = (Join-Path ([Environment]::GetFolderPath('Desktop')) ('skynet-desktop-checks-{0:yyyy-MM-dd-HHmm}.md' -f (Get-Date))),
    # A Python with SkyNet's brain installed.
    [string]$Python
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$manifest = Join-Path $root 'clients\Cargo.toml'

function Test-Locked {
    # The lock screen's own program, in this session.
    $session = (Get-Process -Id $PID).SessionId
    [bool](Get-Process -Name LogonUI -ErrorAction SilentlyContinue | Where-Object { $_.SessionId -eq $session })
}

Write-Host ''
Write-Host 'SkyNet desktop checks' -ForegroundColor Yellow
Write-Host 'This moves your real mouse, presses real keys, and opens and closes test windows and a test page in'
Write-Host 'each of Edge, Chrome, Brave and Firefox that this PC has (with a new, empty profile, never yours).'
Write-Host 'Save your work first. Then do not touch the mouse or the keyboard until it says "Done".'
Write-Host 'To stop it, press Ctrl+C in this window.'
$answer = Read-Host 'Type yes to start, anything else to leave'
if ($answer -cne 'yes') {
    Write-Host 'Nothing was started.'
    exit 0
}
if (Test-Locked) { throw 'The desktop is locked. Unlock it and start this again.' }
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { throw 'Rust is missing: see "Build from source" in README.md.' }

# Whole paths: cargo starts the tests in another folder, and .NET keeps its own.
function Get-WholePath([string]$path) { $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($path) }
$Out = Get-WholePath $Out
if (-not $Python) { $Python = Join-Path $root '.venv\Scripts\python.exe' }
$Python = Get-WholePath $Python
if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = Get-WholePath $env:CARGO_TARGET_DIR }
$hasPython = Test-Path -LiteralPath $Python

# cargo writes its progress to the error output, which is no error here.
$ErrorActionPreference = 'Continue'
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'clients\target' }
Write-Host 'Building. This can take a while the first time.'
& cargo build --locked --manifest-path $manifest -p skynet-brain -p skynet-windows
if ($LASTEXITCODE -ne 0) { throw 'The build failed, so nothing was checked.' }

$env:SKYNET_WINDOWS_E2E = '1'
$env:SKYNET_REQUIRE_E2E = '1'  # a test that would skip fails instead
$env:SKYNET_BRAIN_EXE = Join-Path $target 'debug\skynet-brain.exe'
if ($hasPython) { $env:SKYNET_PYTHON = $Python }

$rows = @()
foreach ($suite in 'capture_windows', 'e2e_background', 'e2e_windows') {
    if ($suite -eq 'e2e_windows' -and -not $hasPython) {
        $rows += [pscustomobject]@{ Suite = $suite; Passed = '-'; Failed = '-'; Notes = 'not run: no Python with the brain (.venv)' }
        continue
    }
    if (Test-Locked) {
        $rows += [pscustomobject]@{ Suite = $suite; Passed = '-'; Failed = '-'; Notes = 'not run: the desktop was locked' }
        continue
    }
    Write-Host "Running $suite. Hands off, please."
    # --show-output: also what a test that passed said (see $absent below).
    $lines = @(& cargo test --locked --manifest-path $manifest -p skynet-windows --test $suite -- --test-threads=1 --show-output | ForEach-Object { "$_" })
    $code = $LASTEXITCODE
    $result = @($lines -match '^test result: ')[-1]
    $passed = if ($result -match '(\d+) passed') { $Matches[1] } else { '-' }
    $failed = if ($result -match '(\d+) failed') { $Matches[1] } else { '-' }
    # Names only: what a failed test printed can hold folders of this PC.
    $names = @($lines | ForEach-Object { if ($_ -match '^test (\S+) \.\.\. FAILED') { $Matches[1] } }) -join ', '
    # The test of a browser this PC does not have says so and passes: it did
    # not run, and does not count as passed. (Only a browser's name is kept.)
    $skipped = @($lines | ForEach-Object { if ($_ -match '^skipped: ([A-Za-z ]+) is not installed$') { $Matches[1] } })
    $absent = @($skipped | Select-Object -Unique)
    if ($skipped -and $passed -ne '-') { $passed = [string]([int]$passed - $skipped.Count) }
    $said = @()
    if ($names) { $said += "failed: $names" } elseif ($code -ne 0) { $said += "ended with code $code" }
    if ($absent) { $said += "not run, because not installed: $($absent -join ', ')" }
    $notes = $said -join '; '
    $rows += [pscustomobject]@{ Suite = $suite; Passed = $passed; Failed = $failed; Notes = $notes }
}

$windows = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
$system = (Get-CimInstance Win32_OperatingSystem).Caption
$dpi = (Get-ItemProperty 'HKCU:\Control Panel\Desktop\WindowMetrics' -ErrorAction SilentlyContinue).AppliedDPI
$scale = if ($dpi) { '{0} %' -f [math]::Round($dpi / 96 * 100) } else { 'unknown' }
$screens = @(Get-CimInstance Win32_PnPEntity -Filter "PNPClass='Monitor' AND Status='OK'").Count
$commit = (& git -C $root rev-parse --short HEAD)
$changed = if (& git -C $root status --porcelain) { ' (with local changes)' } else { '' }

$text = @(
    ('## Desktop checks, {0:yyyy-MM-dd}' -f (Get-Date))
    ''
    "$system, build $($windows.CurrentBuildNumber), display scaling $scale, monitors: $screens, commit $commit$changed."
    'Run with `clients/scripts/desktop-checks.ps1`, against the project''s own test windows and test page.'
    ''
    '| Tests | Passed | Failed | Notes |'
    '|---|---|---|---|'
) + @($rows | ForEach-Object { "| ``$($_.Suite)`` | $($_.Passed) | $($_.Failed) | $($_.Notes) |" })
[IO.File]::WriteAllLines($Out, [string[]]$text)  # UTF-8, no byte order mark

Write-Host ''
$text | ForEach-Object { Write-Host $_ }
Write-Host ''
Write-Host "Done. The result is in $Out"
