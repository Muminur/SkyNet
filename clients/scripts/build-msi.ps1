<#
.SYNOPSIS
    Build the SkyNet MSI: a per-user installer for Windows 10 and 11 (x64)
    with skynet.exe, skynet-brain.exe, the license and the icon.

.DESCRIPTION
    Builds the release programs with --locked, writes skynet.ico, stages
    everything in <target>\msi\stage and runs WiX (v4 or later, the `wix`
    command) on clients\app\installer\skynet.wxs. The version is the
    workspace version from Cargo. Nothing is signed by default (see
    clients\app\installer\README.md) and nothing is installed.

    The brain comes from, in order: -Brain (a built skynet-brain.exe),
    -BrainWorkspace (a clients folder with brain\server, built here), or
    this workspace when it has brain\server.

    -Speech builds the brain with on-device speech (the onnx feature, MSVC
    toolchain; ONNX Runtime is linked in) and ships DirectML.dll next to it.

    When a program was built with the MSVC toolchain (always with -Speech),
    the Visual C++ runtime DLLs are shipped too, app-local, from the Visual
    Studio redistributable folder: a fresh Windows does not have them.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File clients\scripts\build-msi.ps1 -BrainWorkspace D:\SkyNet\repo-brain\clients

.EXAMPLE
    powershell -File clients\scripts\build-msi.ps1 -Brain D:\builds\skynet-brain.exe -NoMsi
#>
[CmdletBinding()]
param(
    # A built skynet-brain.exe to ship as it is.
    [string]$Brain,
    # A Cargo workspace (a clients folder) with brain\server to build the brain from.
    [string]$BrainWorkspace,
    # Parallel jobs for cargo (cargo's default when 0).
    [int]$Jobs = 0,
    # Build and stage the files, but do not run WiX.
    [switch]$NoMsi,
    # The brain with on-device speech, and the DLLs it needs.
    [switch]$Speech,
    # The rustup toolchain for both programs, such as
    # 1.98.1-x86_64-pc-windows-msvc (default: cargo's own; stable MSVC for the -Speech brain).
    [string]$Toolchain,
    # packaging\windows\sign.ps1: the two programs, then the MSI they go into.
    [ValidateSet('none', 'test')][string]$Signing = 'none'
)

$ErrorActionPreference = 'Stop'
# The Visual C++ runtime an MSVC build imports from (skynet.wxs lists the same).
$CrtDlls = @('msvcp140.dll', 'msvcp140_1.dll', 'vcruntime140.dll', 'vcruntime140_1.dll')
Set-StrictMode -Version 3

$clients = Split-Path -Parent $PSScriptRoot
$repo = Split-Path -Parent $clients
$manifest = Join-Path $clients 'Cargo.toml'
$wxs = Join-Path $clients 'app\installer\skynet.wxs'
$license = Join-Path $repo 'LICENSE'
$sign = Join-Path $repo 'packaging\windows\sign.ps1'

function Invoke-Checked {
    param([string]$What, [string]$Exe, [string[]]$Arguments)
    & $Exe @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$What failed (exit $LASTEXITCODE): $Exe $($Arguments -join ' ')" }
}

# Whether a program imports the Visual C++ runtime: its import table names the DLLs in plain ASCII.
function Test-NeedsCrt {
    param([string]$Exe)
    $text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($Exe))
    foreach ($dll in $CrtDlls) {
        if ($text.IndexOf($dll, [StringComparison]::OrdinalIgnoreCase) -ge 0) { return $true }
    }
    return $false
}

function Get-CargoMetadata {
    param([string]$Manifest)
    $json = & cargo metadata --format-version 1 --no-deps --locked --manifest-path $Manifest
    if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed for $Manifest" }
    return ($json | Out-String | ConvertFrom-Json)
}

function Get-JobArgs {
    if ($Jobs -gt 0) { return @('-j', "$Jobs") }
    return @()
}

$cargoToolchain = @()
if ($Toolchain) {
    if ($Speech -and $Toolchain -notmatch 'msvc') { throw "-Speech needs an MSVC toolchain, not $Toolchain" }
    $cargoToolchain = @("+$Toolchain")
}

# WiX first: no point building for minutes to stop at the last step.
$wix = $null
if (-not $NoMsi) {
    $wix = Get-Command wix -ErrorAction SilentlyContinue
    if ($null -eq $wix) {
        throw ("WiX (the 'wix' command, v4 or later) is not installed. With the .NET SDK (6 or later): " +
            "dotnet tool install --global wix --version 5.0.2   (or run with -NoMsi to build and stage only)")
    }
    $wixVersion = (& wix --version | Out-String).Trim()
    if ($wixVersion -notmatch '^(\d+)\.' -or [int]$Matches[1] -lt 4) {
        throw "WiX $wixVersion found; skynet.wxs needs v4 or later."
    }
    Write-Host "WiX $wixVersion"
}

# The version: MSI wants major.minor.build, each a number.
$meta = Get-CargoMetadata $manifest
$app = $meta.packages | Where-Object { $_.name -eq 'skynet-app' }
if ($null -eq $app) { throw 'skynet-app is not in the workspace' }
$version = $app.version
if ($version -notmatch '^\d+\.\d+\.\d+$') {
    throw "version $version is not x.y.z; an MSI cannot carry a pre-release or build suffix"
}
$target = $meta.target_directory
$release = Join-Path $target 'release'
Write-Host "SkyNet $version, target $target"

# The app, then the icon (an example in the app crate, same release build).
# Both programs carry the icon as a resource (their build.rs): a build that
# cannot embed it fails here instead of shipping without it.
$env:SKYNET_REQUIRE_ICON = '1'
Invoke-Checked 'building skynet.exe' 'cargo' ($cargoToolchain + @('build', '--release', '--locked', '--manifest-path', $manifest, '-p', 'skynet-app', '--bin', 'skynet') + (Get-JobArgs))
$stage = Join-Path $target 'msi\stage'
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null
$ico = Join-Path $stage 'skynet.ico'
Invoke-Checked 'writing skynet.ico' 'cargo' ($cargoToolchain + @('run', '--release', '--locked', '--manifest-path', $manifest, '-p', 'skynet-app', '--example', 'icon') + (Get-JobArgs) + @('--', $ico))

# The brain.
if ($Brain) {
    $brainExe = (Resolve-Path $Brain).Path
} else {
    $brainManifest = $manifest
    if ($BrainWorkspace) {
        $brainManifest = Join-Path (Resolve-Path $BrainWorkspace).Path 'Cargo.toml'
    } elseif (-not (Test-Path (Join-Path $clients 'brain\server\Cargo.toml'))) {
        throw 'this workspace has no brain\server: pass -Brain <skynet-brain.exe> or -BrainWorkspace <clients folder with brain\server>'
    }
    $brainMeta = Get-CargoMetadata $brainManifest
    $brainPkg = $brainMeta.packages | Where-Object { $_.name -eq 'skynet-brain' }
    if ($null -eq $brainPkg) { throw "no skynet-brain package in $brainManifest" }
    if ($brainPkg.version -ne $version) { Write-Warning "skynet-brain is $($brainPkg.version), the app $version" }
    $brainArgs = @('build', '--release', '--locked', '--manifest-path', $brainManifest, '-p', 'skynet-brain', '--bin', 'skynet-brain')
    if ($Speech) {
        # ort's prebuilt ONNX Runtime links with the MSVC toolchain only; its
        # own target folder keeps it apart from the GNU builds.
        $brainTarget = Join-Path $brainMeta.target_directory 'speech'
        # (@() around it: an `if` hands back a list of one as a plain string,
        # and adding to that glues every argument into one.)
        $speechToolchain = @(if ($Toolchain) { $cargoToolchain } else { '+stable-x86_64-pc-windows-msvc' })
        $rustflags = $env:RUSTFLAGS
        $env:RUSTFLAGS = ''
        try {
            Invoke-Checked 'building skynet-brain.exe (speech)' 'cargo' ($speechToolchain + $brainArgs + @('--features', 'onnx', '--target-dir', $brainTarget) + (Get-JobArgs))
        } finally {
            $env:RUSTFLAGS = $rustflags
        }
    } else {
        $brainTarget = $brainMeta.target_directory
        Invoke-Checked 'building skynet-brain.exe' 'cargo' ($cargoToolchain + $brainArgs + (Get-JobArgs))
    }
    $brainExe = Join-Path (Join-Path $brainTarget 'release') 'skynet-brain.exe'
}
if (-not (Test-Path $brainExe)) { throw "no brain at $brainExe" }

# Stage the files under the names they are installed with.
$appExe = Join-Path $stage 'skynet.exe'
Copy-Item (Join-Path $release 'skynet.exe') $appExe
Copy-Item $brainExe (Join-Path $stage 'skynet-brain.exe')
Copy-Item $license (Join-Path $stage 'LICENSE.txt')
if ($Speech) {
    # DirectML.dll comes with ort's ONNX Runtime download (copy-dylibs).
    $directml = Get-ChildItem -Recurse -Filter 'DirectML.dll' (Split-Path -Parent $brainExe) | Select-Object -First 1
    if ($null -eq $directml) { throw "no DirectML.dll beside ${brainExe}: build the brain with -Speech" }
    Copy-Item $directml.FullName (Join-Path $stage 'DirectML.dll')
}
$needsCrt = $Speech -or (Test-NeedsCrt $appExe) -or (Test-NeedsCrt (Join-Path $stage 'skynet-brain.exe'))
if ($needsCrt) {
    # The Visual C++ runtime, app-local (Microsoft's redistributable files),
    # from the newest Visual Studio that has the C++ tools.
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path $vswhere)) { throw 'the programs need the Visual C++ runtime, and there is no Visual Studio to take it from' }
    $vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if (-not $vs) { throw 'the programs need the Visual C++ runtime, and no Visual Studio here has the C++ tools' }
    $crt = Get-ChildItem -Directory (Join-Path $vs 'VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT') | Sort-Object FullName | Select-Object -Last 1
    if ($null -eq $crt) { throw "no Visual C++ redistributable folder under $vs" }
    foreach ($dll in $CrtDlls) { Copy-Item (Join-Path $crt.FullName $dll) (Join-Path $stage $dll) }
}
# Before the MSI takes them in.
& $sign -Mode $Signing -Files $appExe, (Join-Path $stage 'skynet-brain.exe')
Get-ChildItem $stage | ForEach-Object { Write-Host ("  {0,-18} {1,12:N0} bytes" -f $_.Name, $_.Length) }

if ($NoMsi) {
    Write-Host "Staged in $stage (no MSI: -NoMsi)."
    return
}

$out = Join-Path $target 'msi'
$msi = Join-Path $out "SkyNet-$version-x64.msi"
$wixArgs = @(
    'build', $wxs, '-arch', 'x64',
    '-d', "Version=$version",
    '-d', "AppExe=$appExe",
    '-d', "BrainExe=$(Join-Path $stage 'skynet-brain.exe')",
    '-d', "IconFile=$ico",
    '-d', "LicenseFile=$(Join-Path $stage 'LICENSE.txt')",
    '-o', $msi
)
if ($Speech) { $wixArgs += @('-d', "SpeechDir=$stage") }
if ($needsCrt) { $wixArgs += @('-d', "CrtDir=$stage") }
Invoke-Checked 'wix build' 'wix' $wixArgs
& $sign -Mode $Signing -Files $msi
$hash = (Get-FileHash -Algorithm SHA256 $msi).Hash
Write-Host "Built $msi"
Write-Host "SHA-256 $hash"
Write-Host "Signing: $Signing (clients\app\installer\README.md)"
