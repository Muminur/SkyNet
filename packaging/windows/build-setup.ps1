<#
.SYNOPSIS
    Build SkyNet-Setup.exe and SkyNet-Setup-Offline.exe: single-file
    installers for Windows 10 and 11 (x64), per user, no admin rights.

.DESCRIPTION
    1. Runs clients\scripts\build-msi.ps1 -Speech (release builds with
       --locked; the brain with on-device speech) for the SkyNet MSI, and
       checks with dumpbin, when Visual Studio has it, that every DLL the
       programs import comes with Windows or is shipped beside them.
    2. Checks the Parakeet v3 model files (names, sizes and SHA-256 read from
       clients\brain\server\src\local_speech.rs) in -ModelDir, by default
       the models folder SkyNet itself uses; any missing or different file
       is downloaded from the pinned Hugging Face revision and checked.
    3. Builds the speech model MSI (packaging\windows\speech-model.wxs).
    4. Builds the bundle (packaging\windows\bundle.wxs) twice:
         SkyNet-Setup.exe          downloads the model during setup
         SkyNet-Setup-Offline.exe  the model inside (-d Offline); not
                                   with -OnlineOnly
       into <target>\dist, with their sizes and SHA-256 (also written to
       <target>\dist\SHA256SUMS.txt).

    Needs Rust (GNU and MSVC toolchains, see build-msi.ps1), WiX 5 (the
    `wix` command) and its bootstrapper and util extensions:
        dotnet tool install --global wix --version 5.0.2
        wix extension add -g WixToolset.Bal.wixext/5.0.2
        wix extension add -g WixToolset.Util.wixext/5.0.2
    Nothing is signed by default (clients\app\installer\README.md) and nothing is
    installed or published.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File packaging\windows\build-setup.ps1 -Jobs 3

.EXAMPLE
    powershell -File packaging\windows\build-setup.ps1 -NoAppBuild -ModelDir D:\models\parakeet-tdt-0.6b-v3-int8
#>
[CmdletBinding()]
param(
    # Parallel jobs for cargo (cargo's default when 0).
    [int]$Jobs = 0,
    # A folder with the four Parakeet v3 files (default: the models folder SkyNet uses).
    [string]$ModelDir,
    # Reuse the MSI that build-msi.ps1 -Speech built last (no cargo, no WiX for it).
    [switch]$NoAppBuild,
    # Build SkyNet-Setup.exe only (what a release publishes).
    [switch]$OnlineOnly,
    # The rustup toolchain, passed on to build-msi.ps1.
    [string]$Toolchain,
    # Download the model from here instead (tests of a failing download only).
    [string]$ModelUrl,
    # The setup window's logo, a 64 x 64 PNG (default: assets\brand\setup-logo-64.png).
    [string]$LogoPng,
    # The setup's icon (default: assets\brand\skynet.ico).
    [string]$IconIco,
    # sign.ps1: the programs, both MSIs and the setups, all of them or none.
    [ValidateSet('none', 'test')][string]$Signing = 'none'
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3

$here = $PSScriptRoot
$repo = Split-Path -Parent (Split-Path -Parent $here)
$clients = Join-Path $repo 'clients'
$manifest = Join-Path $clients 'Cargo.toml'
$speechRs = Join-Path $clients 'brain\server\src\local_speech.rs'
$sign = Join-Path $here 'sign.ps1'
$WixVersion = '5.0.2'

function Invoke-Checked {
    param([string]$What, [string]$Exe, [string[]]$Arguments)
    & $Exe @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$What failed (exit $LASTEXITCODE): $Exe $($Arguments -join ' ')" }
}

function Get-Sha256 {
    param([string]$Path)
    return (Get-FileHash -Algorithm SHA256 $Path).Hash.ToLowerInvariant()
}

# WiX and its extensions first: no point building for minutes to stop at the end.
$wix = Get-Command wix -ErrorAction SilentlyContinue
if ($null -eq $wix) {
    throw "WiX (the 'wix' command) is not installed: dotnet tool install --global wix --version $WixVersion"
}
$foundVersion = (& wix --version | Out-String).Trim()
if ($foundVersion -notmatch '^5\.') { Write-Warning "WiX ${foundVersion}: bundle.wxs is written for WiX 5" }
$extArgs = @()
foreach ($ext in @('WixToolset.Bal.wixext', 'WixToolset.Util.wixext')) {
    $extDir = Join-Path $env:USERPROFILE ".wix\extensions\$ext\$WixVersion"
    $extDll = Get-ChildItem -Recurse -Filter '*.wixext.dll' $extDir -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($null -eq $extDll) { throw "A WiX extension is not installed: wix extension add -g $ext/$WixVersion" }
    $extArgs += @('-ext', $extDll.FullName)
}
Write-Host "WiX $foundVersion, Bal and Util extensions $WixVersion"

# The model: what local_speech.rs pins for parakeet:v3, so the setup can never disagree with the brain.
$rs = [IO.File]::ReadAllText($speechRs)
$m = [regex]::Match($rs, '(?s)spec:\s*"parakeet:v3".*?folder:\s*"([^"]+)".*?repo:\s*"([^"]+)".*?revision:\s*"([0-9a-f]{40})".*?files:\s*&\[(.*?)\],\s*languages')
if (-not $m.Success) { throw "parakeet:v3 not found in $speechRs" }
$folder = $m.Groups[1].Value
$hfRepo = $m.Groups[2].Value
$revision = $m.Groups[3].Value
$files = @([regex]::Matches($m.Groups[4].Value, '\(\s*"([^"]+)",\s*"([^"]+)",\s*(\d+),\s*"([0-9a-f]{64})",?\s*\)') | ForEach-Object {
        [pscustomobject]@{ Name = $_.Groups[1].Value; Remote = $_.Groups[2].Value; Size = [int64]$_.Groups[3].Value; Sha = $_.Groups[4].Value }
    })
if ($files.Count -ne 4) { throw "expected 4 parakeet:v3 files in $speechRs, found $($files.Count)" }
if ($files | Where-Object { $_.Name -ne $_.Remote }) { throw 'speech-model.wxs expects each file saved under its name in the repository' }
$baseUrl = "https://huggingface.co/$hfRepo/resolve/$revision"
Write-Host "Model parakeet:v3: $hfRepo@$revision ($folder)"

# The app MSI (and the version and target folder).
$meta = & cargo metadata --format-version 1 --no-deps --locked --manifest-path $manifest | Out-String | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
$version = ($meta.packages | Where-Object { $_.name -eq 'skynet-app' }).version
$target = $meta.target_directory
if (-not $NoAppBuild) {
    $msiArgs = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $clients 'scripts\build-msi.ps1'), '-Speech', '-Signing', $Signing)
    if ($Jobs -gt 0) { $msiArgs += @('-Jobs', "$Jobs") }
    if ($Toolchain) { $msiArgs += @('-Toolchain', $Toolchain) }
    Invoke-Checked 'build-msi.ps1 -Speech' 'powershell' $msiArgs
}
$appMsi = Join-Path $target "msi\SkyNet-$version-x64.msi"
$stage = Join-Path $target 'msi\stage'
if (-not (Test-Path $appMsi)) { throw "no $appMsi (run without -NoAppBuild)" }
if (-not (Test-Path (Join-Path $stage 'DirectML.dll'))) { throw "$appMsi is not the speech build: run without -NoAppBuild" }

# Every DLL the programs import is a Windows DLL or ships beside them (no VC++ redist package).
# The Visual C++ runtime must ship: a build PC has it in System32, a fresh Windows does not.
$MustShip = '^(msvcp|vcruntime|concrt|vccorlib|vcomp|vcamp|mfc)\d'
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$dumpbin = $null
if (Test-Path $vswhere) {
    $vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if ($vs) { $dumpbin = Get-ChildItem -Recurse -Filter dumpbin.exe (Join-Path $vs 'VC\Tools\MSVC') -ErrorAction SilentlyContinue | Where-Object { $_.FullName -match 'Hostx64\\x64' } | Select-Object -First 1 }
}
if ($null -eq $dumpbin -and $env:CI) { throw 'dumpbin not found (Visual Studio C++ tools): CI must not skip the DLL check' }
if ($null -eq $dumpbin) {
    Write-Warning 'dumpbin not found (Visual Studio C++ tools): the DLL check is skipped'
} else {
    $shipped = @(Get-ChildItem $stage -Filter *.dll | ForEach-Object { $_.Name.ToLowerInvariant() })
    $system32 = [Environment]::GetFolderPath('System')
    foreach ($exe in @('skynet.exe', 'skynet-brain.exe') + $shipped) {
        $out = & $dumpbin.FullName /nologo /dependents (Join-Path $stage $exe) | Out-String
        $deps = @([regex]::Matches($out, '(?im)^\s+(\S+\.dll)\s*$') | ForEach-Object { $_.Groups[1].Value })
        foreach ($dll in $deps) {
            $lower = $dll.ToLowerInvariant()
            $ok = ($shipped -contains $lower) -or $lower.StartsWith('api-ms-win-') -or $lower.StartsWith('ext-ms-') -or
                ($lower -notmatch $MustShip -and (Test-Path (Join-Path $system32 $dll)))
            if (-not $ok) { throw "$exe imports $dll, which is neither shipped nor part of Windows" }
        }
        Write-Host ("  {0,-18} imports {1}" -f $exe, ($deps -join ', '))
    }
}

# The model files: checked where they are, or downloaded and checked.
if (-not $ModelDir) {
    $root = if ($env:SKYNET_MODELS_DIR) { $env:SKYNET_MODELS_DIR } else { Join-Path $env:USERPROFILE '.skynet\models' }
    $ModelDir = Join-Path $root $folder
}
$setup = Join-Path $target 'setup'
$download = Join-Path $setup "download\$folder"
function Test-ModelFile {
    param([string]$Path, $File)
    return (Test-Path $Path) -and ((Get-Item $Path).Length -eq $File.Size) -and ((Get-Sha256 $Path) -eq $File.Sha)
}
$modelFolder = $ModelDir
foreach ($f in $files) {
    if (-not (Test-ModelFile (Join-Path $ModelDir $f.Name) $f)) { $modelFolder = $download; break }
}
if ($modelFolder -eq $download) {
    Write-Host "The model in $ModelDir is missing or different: downloading to $download"
    New-Item -ItemType Directory -Force $download | Out-Null
    foreach ($f in $files) {
        $p = Join-Path $download $f.Name
        if (Test-ModelFile $p $f) { continue }
        $from = Join-Path $ModelDir $f.Name
        if (Test-ModelFile $from $f) { Copy-Item $from $p -Force; continue }
        Invoke-Checked "downloading $($f.Name)" 'curl.exe' @('--fail', '--location', '--silent', '--show-error', '--retry', '3', '--output', $p, "$baseUrl/$($f.Remote)")
        if (-not (Test-ModelFile $p $f)) { throw "$($f.Name) from $baseUrl does not match local_speech.rs (size $($f.Size), SHA-256 $($f.Sha))" }
    }
}
foreach ($f in $files) { Write-Host ("  {0,-30} {1,12:N0} bytes  SHA-256 ok" -f $f.Name, $f.Size) }

# The brand files: the setup's icon and the 64 px logo on its pages, from
# assets\brand (or -IconIco / -LogoPng). Until they are there, the app's own
# icon (skynet.ico, written by build-msi.ps1) and its 64 px image stand in.
New-Item -ItemType Directory -Force $setup | Out-Null
$appIco = Join-Path $stage 'skynet.ico'
if (-not $IconIco) { $IconIco = Join-Path $repo 'assets\brand\skynet.ico' }
if (-not (Test-Path $IconIco)) {
    Write-Warning "no ${IconIco}: the setup uses the app's icon ($appIco)"
    $IconIco = $appIco
}
if (-not $LogoPng) { $LogoPng = Join-Path $repo 'assets\brand\setup-logo-64.png' }
$logo = $LogoPng
if (-not (Test-Path $LogoPng)) {
    $logo = Join-Path $setup 'logo.png'
    Write-Warning "no ${LogoPng}: the setup uses the 64 px image of $IconIco"
    $ico = [IO.File]::ReadAllBytes($IconIco)
    $found = $false
    for ($i = 0; $i -lt [BitConverter]::ToUInt16($ico, 4); $i++) {
        $e = 6 + 16 * $i
        if ($ico[$e] -eq 64) {
            $len = [BitConverter]::ToInt32($ico, $e + 8)
            $at = [BitConverter]::ToInt32($ico, $e + 12)
            [IO.File]::WriteAllBytes($logo, [byte[]]$ico[$at..($at + $len - 1)])
            $found = $true
        }
    }
    if (-not $found) { throw "$IconIco has no 64 px image to use as the logo (pass -LogoPng)" }
}
Write-Host "Icon $IconIco, logo $logo"

# The model MSI. Its files are not inside it: WiX lays them out beside it.
$modelOut = Join-Path $setup 'model'
if (Test-Path $modelOut) { Remove-Item -Recurse -Force $modelOut }
$modelMsi = Join-Path $modelOut 'SkyNet-SpeechModel.msi'
Invoke-Checked 'wix build (speech model)' 'wix' @('build', (Join-Path $here 'speech-model.wxs'), '-arch', 'x64', '-d', "ModelDir=$modelFolder", '-o', $modelMsi)

# Its package code, the same in every build of the same model MSI. WiX makes a
# new one each time, but the ProductCode is fixed: Windows Installer refuses to
# repair an installed product from an MSI with another package code (error 1638),
# so a repair by a newer setup would fail. Made from what is in the MSI: the
# source without its comments, and the files' hashes.
function Set-PackageCode {
    param([string]$Msi, [string]$Source, [string[]]$Hashes)
    $text = [IO.File]::ReadAllText($Source) -replace '(?s)<!--.*?-->', '' -replace '\s+', ' '
    $sha = [Security.Cryptography.SHA256]::Create()
    $bytes = $sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($text + ($Hashes -join ' ')))
    $code = (New-Object Guid (, [byte[]]$bytes[0..15])).ToString('B').ToUpperInvariant()
    $call = [Reflection.BindingFlags]
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $info = $installer.GetType().InvokeMember('SummaryInformation', $call::GetProperty, $null, $installer, @($Msi, 1))
    # 9: PID_REVNUMBER, where an MSI keeps its package code.
    [void]$info.GetType().InvokeMember('Property', $call::SetProperty, $null, $info, @(9, $code))
    [void]$info.GetType().InvokeMember('Persist', $call::InvokeMethod, $null, $info, $null)
    foreach ($o in @($info, $installer)) { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($o) }
    return $code
}
$code = Set-PackageCode $modelMsi (Join-Path $here 'speech-model.wxs') @($files | ForEach-Object { $_.Sha })
# After the package code: writing that changes the file.
& $sign -Mode $Signing -Files $modelMsi
Write-Host "Speech model MSI, package code $code"

# The bundles.
$dist = Join-Path $target 'dist'
New-Item -ItemType Directory -Force $dist | Out-Null
$common = @(
    'build', (Join-Path $here 'bundle.wxs'), '-arch', 'x64'
) + $extArgs + @(
    '-d', "Version=$version",
    '-d', "AppMsi=$appMsi",
    '-d', "ModelMsi=$modelMsi",
    '-d', "ModelDir=$modelFolder",
    '-d', "IconFile=$IconIco",
    '-d', "LogoFile=$logo",
    '-d', "LicenseFile=$(Join-Path $repo 'LICENSE')",
    '-d', "ModelUrl=$(if ($ModelUrl) { $ModelUrl } else { $baseUrl })"
)
$variants = @(@{ Name = 'SkyNet-Setup.exe'; Args = @() })
if (-not $OnlineOnly) { $variants += @{ Name = 'SkyNet-Setup-Offline.exe'; Args = @('-d', 'Offline=1') } }
$built = @()
foreach ($variant in $variants) {
    $out = Join-Path $setup ([IO.Path]::GetFileNameWithoutExtension($variant.Name))
    if (Test-Path $out) { Remove-Item -Recurse -Force $out }
    $exe = Join-Path $out $variant.Name
    $sw = [Diagnostics.Stopwatch]::StartNew()
    Invoke-Checked "wix build ($($variant.Name))" 'wix' ($common + $variant.Args + @('-o', $exe))
    & $sign -Mode $Signing -Bundle $exe
    # The online bundle's model files are laid out beside it by WiX; only the .exe ships.
    Copy-Item $exe (Join-Path $dist $variant.Name) -Force
    Remove-Item -Recurse -Force $out
    Write-Host ("Built {0} in {1:N0} s" -f $variant.Name, $sw.Elapsed.TotalSeconds)
    $built += Get-Item (Join-Path $dist $variant.Name)
}

# All of it once more: with -NoAppBuild the programs and their MSI are older.
$all = @('skynet.exe', 'skynet-brain.exe' | ForEach-Object { Join-Path $stage $_ }) + @($appMsi, $modelMsi) + @($built | ForEach-Object { $_.FullName })
& $sign -Mode $Signing -Check -Files $all

# LF line ends: sha256sum -c reads a CR as part of the file name.
$sums = $built | ForEach-Object { "{0}  {1}`n" -f (Get-Sha256 $_.FullName), $_.Name }
[IO.File]::WriteAllText((Join-Path $dist 'SHA256SUMS.txt'), ($sums -join ''), [Text.Encoding]::ASCII)
Write-Host ''
Write-Host "SkyNet $version setup, in ${dist}:"
foreach ($b in $built) {
    Write-Host ("  {0,-26} {1,15:N0} bytes ({2:N1} MB)  SHA-256 {3}" -f $b.Name, $b.Length, ($b.Length / 1MB), (Get-Sha256 $b.FullName))
}
Write-Host "Signing: $Signing (clients\app\installer\README.md)"
