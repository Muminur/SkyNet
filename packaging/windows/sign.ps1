<#
.SYNOPSIS
    The one place that signs SkyNet's Windows files (Authenticode), or checks
    that all of them are signed, or that none is.

.DESCRIPTION
    build-msi.ps1 and build-setup.ps1 call it for the two programs, both MSIs
    and the setup, in that order: each goes into the next one, so it must be
    signed first. smoke-setup.ps1 checks what was built and what is installed.

    -Mode none   signs nothing. Every release today. A file that is signed
                 after all is an error: a release is signed whole or not at all.
    -Mode test   a self-signed certificate, made for one call and removed
                 after it, never trusted by any machine. It tries the way
                 through the build, for the release workflow's dry run on a
                 pull request only: it refuses to sign anywhere else, and
                 scripts\ci\release.py refuses to publish a setup with this
                 signature.

    A real certificate becomes a third mode: clients\app\installer\README.md,
    "Code signing".

.EXAMPLE
    & packaging\windows\sign.ps1 -Mode none -Check -Files a.exe, b.msi
#>
[CmdletBinding(DefaultParameterSetName = 'Files')]
param(
    [Parameter(Mandatory)][ValidateSet('none', 'test')][string]$Mode,
    # Programs and MSIs to sign, or with -Check to look at.
    [Parameter(Mandatory, ParameterSetName = 'Files')][string[]]$Files,
    # Sign nothing: fail unless every one of $Files is as $Mode says.
    [Parameter(ParameterSetName = 'Files')][switch]$Check,
    # A setup made by `wix build`: its engine is signed first, then all of it.
    [Parameter(Mandatory, ParameterSetName = 'Bundle')][string]$Bundle,
    # Try this script on small files of its own.
    [Parameter(Mandatory, ParameterSetName = 'SelfTest')][switch]$SelfTest
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3

# scripts\ci\release.py looks for this name in the setup it is to publish.
$TestSigner = 'SkyNet CI test certificate'

function Assert-DryRun {
    # GitHub sets these itself. The last one: not somebody's own machine.
    if ($env:GITHUB_ACTIONS -cne 'true' -or $env:GITHUB_EVENT_NAME -cne 'pull_request' -or
        "$env:GITHUB_REF" -cnotmatch '^refs/pull/\d+/' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted') {
        throw 'the test certificate is only for the dry run of a pull request on GitHub Actions'
    }
}

# Every file is as the mode says, or an error that names each one that is not.
function Assert-Signing {
    param([string[]]$Path)
    $wrong = @()
    foreach ($file in $Path) {
        if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "no file $file" }
        $found = Get-AuthenticodeSignature -LiteralPath $file
        $by = if ($null -ne $found.SignerCertificate) { $found.SignerCertificate.Subject } else { 'nobody' }
        # No machine trusts the test certificate. Windows calls an intact
        # signature by such a one "UnknownError", a changed file "HashMismatch".
        $good = if ($Mode -eq 'none') {
            $found.Status -eq 'NotSigned'
        } else {
            $by -ceq "CN=$TestSigner" -and $found.Status -in 'Valid', 'UnknownError'
        }
        if (-not $good) { $wrong += "  ${file}: $($found.Status), signed by $by" }
    }
    if ($wrong.Count -ne 0) { throw "signing mode '$Mode', but these files are not as it says:`n$($wrong -join "`n")" }
    Write-Host "Signing mode '$Mode': $($Path.Count) file(s) checked"
}

function Get-TestCertificate {
    Get-ChildItem Cert:\ -Recurse | Where-Object {
        $_ -is [Security.Cryptography.X509Certificates.X509Certificate2] -and $_.Subject -ceq "CN=$TestSigner"
    }
}

function Add-Signature {
    param([string[]]$Path)
    if ($Mode -eq 'test') {
        Assert-DryRun
        $new = @{
            Type = 'CodeSigningCert'
            Subject = "CN=$TestSigner"
            CertStoreLocation = 'Cert:\CurrentUser\My'
            KeyExportPolicy = 'NonExportable'
            NotAfter = (Get-Date).AddDays(1)
        }
        $certificate = New-SelfSignedCertificate @new
        try {
            foreach ($file in $Path) {
                # No timestamp: this signature is not meant to last.
                $null = Set-AuthenticodeSignature -LiteralPath $file -Certificate $certificate -HashAlgorithm SHA256
            }
        } finally {
            try {
                Remove-Item "Cert:\CurrentUser\My\$($certificate.Thumbprint)" -DeleteKey
            } finally {
                # Windows keeps a copy among the intermediate authorities.
                Get-TestCertificate | Remove-Item
            }
        }
        if (@(Get-TestCertificate).Count -ne 0) { throw 'the test certificate is still in a store' }
    }
    Assert-Signing $Path
}

# The engine is the part of the setup that Windows keeps for the uninstall, so
# it needs a signature of its own, and signing the whole file would break it.
function Add-BundleSignature {
    param([string]$Path)
    if ($Mode -eq 'none') { Assert-Signing $Path; return }
    $engine = "$Path.engine.exe"
    $whole = "$Path.whole.exe"
    & wix burn detach $Path -engine $engine
    if ($LASTEXITCODE -ne 0) { throw "wix burn detach failed (exit $LASTEXITCODE)" }
    Add-Signature $engine
    & wix burn reattach $Path -engine $engine -o $whole
    if ($LASTEXITCODE -ne 0) { throw "wix burn reattach failed (exit $LASTEXITCODE)" }
    Add-Signature $whole
    Move-Item -LiteralPath $whole -Destination $Path -Force
    Remove-Item -LiteralPath $engine
}

function Assert-Refused {
    param([string]$What, [scriptblock]$Do)
    try { & $Do } catch { Write-Host "refused, as it should: $What"; return }
    throw "not refused: $What"
}

function Invoke-SelfTest {
    Assert-DryRun
    $folder = Join-Path ([IO.Path]::GetTempPath()) "skynet-sign-$([Guid]::NewGuid())"
    New-Item -ItemType Directory $folder | Out-Null
    try {
        $one, $two = 'one', 'two' | ForEach-Object {
            $exe = Join-Path $folder "$_.exe"
            Add-Type -OutputAssembly $exe -OutputType ConsoleApplication -TypeDefinition "class $_ { static void Main() {} }"
            $exe
        }
        $both = $one, $two
        $script:Mode = 'none'
        Assert-Signing $both
        $script:Mode = 'test'
        Assert-Refused 'nothing is signed' { Assert-Signing $both }
        Add-Signature $one
        Assert-Refused 'only one of two is signed' { Assert-Signing $both }
        $script:Mode = 'none'
        Assert-Refused 'one of two is signed, and the mode is none' { Assert-Signing $both }
        Assert-Refused 'a signed setup, and the mode is none' { Add-BundleSignature $one }
        $script:Mode = 'test'
        Add-Signature $two
        Assert-Signing $both
        $bytes = [IO.File]::ReadAllBytes($two)
        $bytes[0x200] = $bytes[0x200] -bxor 1
        [IO.File]::WriteAllBytes($two, $bytes)
        Assert-Refused 'a file changed after it was signed' { Assert-Signing $both }
    } finally {
        Remove-Item -Recurse -Force $folder
    }
    Write-Host 'sign.ps1 -SelfTest: ok'
}

if ($SelfTest) { Invoke-SelfTest }
elseif ($Bundle) { Add-BundleSignature $Bundle }
elseif ($Check) { Assert-Signing $Files }
else { Add-Signature $Files }
