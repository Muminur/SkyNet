<#
.SYNOPSIS
    Install the pinned WiX and the two extensions that the setup is built with,
    for the current user, from packages whose SHA-256 is checked first.

.DESCRIPTION
    release.yml runs it on a clean runner, before the build that the release's
    attestation vouches for. The packages come from nuget.org into an empty
    folder, and dotnet and wix may then read only that folder.

    Another version: change $WixVersion here and in
    packaging\windows\build-setup.ps1, and the hashes below. To get one, download
    https://api.nuget.org/v3-flatcontainer/<id>/<version>/<id>.<version>.nupkg
    (the id in lower case) and run Get-FileHash on it; then compare the file's
    SHA-512 in base64 with "packageHash" in the package's nuget.org catalog
    entry ("catalogEntry" in
    https://api.nuget.org/v3/registration5-gz-semver2/<id>/<version>.json).
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3

$WixVersion = '5.0.2'
$packages = [ordered]@{
    'wix'                    = 'f30ef0c74e2a986126539c5780be93ac24e8136eaf723b1937b26272703ae173'
    'WixToolset.Bal.wixext'  = '22422b50a925477e33c2b5f78d2965a9a09c6622d17ba5aa5365b20ec662b7c8'
    'WixToolset.Util.wixext' = 'dda1cc1b4d3b2305b1246f167c6af6fcded5000be84b3bbff3dda4f442bf4740'
}

$work = Join-Path ([IO.Path]::GetTempPath()) "skynet-wix-$([guid]::NewGuid().ToString('N'))"
$source = Join-Path $work 'packages'
New-Item -ItemType Directory $source | Out-Null
foreach ($id in $packages.Keys) {
    $name = "$id.$WixVersion.nupkg".ToLowerInvariant()
    $file = Join-Path $source $name
    $url = "https://api.nuget.org/v3-flatcontainer/$($id.ToLowerInvariant())/$WixVersion/$name"
    & curl.exe --fail --location --proto '=https' --silent --show-error --retry 3 --output $file $url
    if ($LASTEXITCODE -ne 0) { throw "downloading $url failed (exit $LASTEXITCODE)" }
    $hash = (Get-FileHash -Algorithm SHA256 $file).Hash.ToLowerInvariant()
    if ($hash -cne $packages[$id]) { throw "$name has the SHA-256 $hash, not $($packages[$id]): nothing was installed" }
    Write-Host "$name  SHA-256 ok"
}

# <clear /> drops nuget.org and every other source. wix reads the file from the
# folder it runs in; NuGet's package cache is an empty one, so that neither
# takes a package from there instead.
$config = Join-Path $work 'nuget.config'
[IO.File]::WriteAllText($config, @"
<?xml version="1.0" encoding="utf-8"?>
<configuration>
  <packageSources>
    <clear />
    <add key="checked" value="$source" />
  </packageSources>
</configuration>
"@)
$cache = $env:NUGET_PACKAGES
$env:NUGET_PACKAGES = Join-Path $work 'cache'
Push-Location $work
try {
    & dotnet tool install --global wix --version $WixVersion --configfile $config
    if ($LASTEXITCODE -ne 0) { throw "installing WiX failed (exit $LASTEXITCODE)" }
    $env:PATH = "$(Join-Path $env:USERPROFILE '.dotnet\tools');$env:PATH"
    foreach ($id in $packages.Keys | Where-Object { $_ -ne 'wix' }) {
        & wix extension add -g "$id/$WixVersion"
        if ($LASTEXITCODE -ne 0) { throw "installing $id failed (exit $LASTEXITCODE)" }
    }
    & wix --version
} finally {
    Pop-Location
    $env:NUGET_PACKAGES = $cache
}
Remove-Item -Recurse -Force $work
