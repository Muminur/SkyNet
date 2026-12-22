<#
.SYNOPSIS
    Builds every SkyNet logo raster from the two mark SVGs.

.DESCRIPTION
    The sources are assets\brand\skynet-mark.svg (the mark) and
    assets\brand\skynet-mark-small.svg (the same mark for 16 to 24 px: no
    faint outer arc, a heavier inner arc, a larger pointer). Nothing is
    drawn by hand: Microsoft Edge, headless, renders each picture from the
    SVGs (and from the banner SVGs this script writes around the mark), and
    System.Drawing only packs, converts or trims the PNGs Edge wrote.

    Writes:
      assets\brand\skynet.ico                  app icon: 16 20 24 (small mark), 32 40 48 64 256
      assets\brand\skynet-mark-{64,128,256,512}.png
      assets\brand\skynet-mark-small-48.png    the app's Logo at 32 px and less
      assets\brand\skynet-tray-32.rgba         tray icon fallback, raw RGBA 32x32 (small mark)
      assets\brand\setup-logo-{64,128}.png     the setup bundle's logo
      assets\brand\wix-banner.bmp              WixUI banner, 493x58
      assets\brand\wix-dialog.bmp              WixUI dialog, 493x312
      assets\brand\skynet-banner-{light,dark}.svg/.png   README banner, 1280x400
      assets\brand\skynet-lockup-{light,dark}.png        mark + wordmark, trimmed
      assets\social-preview.png                1280x640, the repository's social preview
      app\Resources\AppIcon.icns               the Mac app icon
      docs\favicon.svg, docs\og.png, docs\assets\skynet-logo-{light,dark}.png

    Wordmark: "Sky" #1C1C1E (white on dark) and "Net" #FF6A13 (#FF8A33 on
    dark), Segoe UI Black, tight letter spacing.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File packaging\brand\build-brand.ps1
#>
[CmdletBinding()]
param(
    # msedge.exe; found in the usual places when not given.
    [string]$Edge,
    # Only assets\social-preview.png and docs\og.png.
    [switch]$CardsOnly
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3
Add-Type -AssemblyName System.Drawing

$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$brand = Join-Path $repo 'assets\brand'
$markSvg = Join-Path $brand 'skynet-mark.svg'
$smallSvg = Join-Path $brand 'skynet-mark-small.svg'

if (-not $Edge) {
    $Edge = @(
        "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe",
        "$env:ProgramFiles\Microsoft\Edge\Application\msedge.exe"
    ) | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $Edge -or -not (Test-Path $Edge)) { throw 'Microsoft Edge (msedge.exe) not found: pass -Edge <path>' }

$work = Join-Path ([System.IO.Path]::GetTempPath()) ('skynet-brand-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $work | Out-Null


function Get-FileUrl([string]$Path) { return ([System.Uri](Resolve-Path $Path).Path).AbsoluteUri }

# One picture: $Body inside a page exactly $W x $H CSS pixels, at scale 1,
# on a transparent background unless the page paints one.
function Invoke-Render {
    param([string]$Body, [int]$W, [int]$H, [string]$Out, [string]$Style = '')
    $page = Join-Path $work ('page-' + [guid]::NewGuid().ToString('N').Substring(0, 8) + '.html')
    $html = @"
<!doctype html><html><head><meta charset="utf-8"><style>
html,body{margin:0;padding:0;width:${W}px;height:${H}px;overflow:hidden;background:transparent}
img,svg{display:block}
$Style
</style></head><body>$Body</body></html>
"@
    [System.IO.File]::WriteAllText($page, $html, (New-Object System.Text.UTF8Encoding($false)))
    if (Test-Path $Out) { Remove-Item -Force $Out }
    # A fresh profile each time: a second headless run on the same profile
    # can stall.
    $profileDir = Join-Path $work ('profile-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    $edgeArgs = @(
        '--headless=new', '--disable-gpu', '--no-first-run', '--disable-extensions', '--disable-sync',
        '--hide-scrollbars', '--force-device-scale-factor=1', '--force-color-profile=srgb',
        '--virtual-time-budget=3000',
        "--user-data-dir=$profileDir", "--window-size=$W,$H", '--default-background-color=00000000',
        "--screenshot=$Out", (Get-FileUrl $page)
    )
    # The browser process itself, not its helpers (Start-Process -Wait
    # would wait for those too).
    $psi = New-Object System.Diagnostics.ProcessStartInfo($Edge)
    $psi.Arguments = ($edgeArgs | ForEach-Object { '"' + $_ + '"' }) -join ' '
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardError = $true
    $p = [System.Diagnostics.Process]::Start($psi)
    $null = $p.StandardError.ReadToEndAsync()
    $done = $p.WaitForExit(180000)
    # Its helpers too, before the next run.
    Get-CimInstance Win32_Process -Filter "Name='msedge.exe'" |
        Where-Object { $_.CommandLine -and $_.CommandLine.Contains($profileDir) } |
        ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    if (-not $done) { throw "Edge did not finish $Out" }
    if (-not (Test-Path $Out)) { throw "Edge wrote no $Out (exit $($p.ExitCode))" }
    $img = [System.Drawing.Image]::FromFile($Out)
    try {
        if ($img.Width -ne $W -or $img.Height -ne $H) { throw "$Out is $($img.Width)x$($img.Height), not ${W}x$H" }
    } finally { $img.Dispose() }
}

# The mark at several sizes in one run: each rendered at its own size (no
# scaling afterwards), side by side on one page, then cut apart.
# $Jobs: @(@{ Svg = ...; Size = ...; Out = ... }, ...)
function Invoke-Marks([object[]]$Jobs) {
    $x = 0; $body = ''; $h = 0
    foreach ($j in $Jobs) {
        $j.X = $x
        $body += "<img src=`"$(Get-FileUrl $j.Svg)`" width=`"$($j.Size)`" height=`"$($j.Size)`" style=`"position:absolute;left:${x}px;top:0`">"
        $x += $j.Size + 8
        $h = [math]::Max($h, $j.Size)
    }
    $sheet = Join-Path $work 'marks.png'
    Invoke-Render -Body $body -W $x -H $h -Out $sheet
    $bmp = New-Object System.Drawing.Bitmap($sheet)
    try {
        foreach ($j in $Jobs) {
            $crop = $bmp.Clone((New-Object System.Drawing.Rectangle($j.X, 0, $j.Size, $j.Size)), [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
            $crop.Save($j.Out, [System.Drawing.Imaging.ImageFormat]::Png)
            $crop.Dispose()
        }
    } finally { $bmp.Dispose() }
}

# A Windows .ico of PNG images (Vista and later), smallest first.
function Write-Ico([object[]]$Images, [string]$Out) {
    $ms = New-Object System.IO.MemoryStream
    $bw = New-Object System.IO.BinaryWriter($ms)
    $bw.Write([uint16]0); $bw.Write([uint16]1); $bw.Write([uint16]$Images.Count)
    $offset = 6 + 16 * $Images.Count
    foreach ($i in $Images) {
        $side = if ($i.Size -ge 256) { 0 } else { $i.Size }
        $bw.Write([byte]$side); $bw.Write([byte]$side); $bw.Write([byte]0); $bw.Write([byte]0)
        $bw.Write([uint16]1); $bw.Write([uint16]32)
        $bw.Write([uint32]$i.Bytes.Length); $bw.Write([uint32]$offset)
        $offset += $i.Bytes.Length
    }
    foreach ($i in $Images) { $bw.Write([byte[]]$i.Bytes) }
    $bw.Flush()
    [System.IO.File]::WriteAllBytes($Out, $ms.ToArray())
}

function Get-BigEndian([uint32]$V) {
    return [byte[]]@((($V -shr 24) -band 0xFF), (($V -shr 16) -band 0xFF), (($V -shr 8) -band 0xFF), ($V -band 0xFF))
}

# A Mac .icns of PNG entries: @(@{Type='ic07'; Bytes=...}, ...).
function Write-Icns([object[]]$Entries, [string]$Out) {
    $body = New-Object System.IO.MemoryStream
    foreach ($e in $Entries) {
        $t = [System.Text.Encoding]::ASCII.GetBytes($e.Type)
        $body.Write($t, 0, 4)
        $len = Get-BigEndian ([uint32](8 + $e.Bytes.Length))
        $body.Write($len, 0, 4)
        $body.Write($e.Bytes, 0, $e.Bytes.Length)
    }
    $all = New-Object System.IO.MemoryStream
    $magic = [System.Text.Encoding]::ASCII.GetBytes('icns')
    $all.Write($magic, 0, 4)
    $total = Get-BigEndian ([uint32](8 + $body.Length))
    $all.Write($total, 0, 4)
    $body.WriteTo($all)
    [System.IO.File]::WriteAllBytes($Out, $all.ToArray())
}

# Raw RGBA (straight alpha), row by row from the top: the tray icon.
function Write-Rgba([string]$Png, [string]$Out) {
    $bmp = New-Object System.Drawing.Bitmap($Png)
    try {
        $rect = New-Object System.Drawing.Rectangle(0, 0, $bmp.Width, $bmp.Height)
        $data = $bmp.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
        $n = $bmp.Width * $bmp.Height * 4
        $px = New-Object byte[] $n
        for ($y = 0; $y -lt $bmp.Height; $y++) {
            [System.Runtime.InteropServices.Marshal]::Copy([IntPtr]($data.Scan0.ToInt64() + $y * $data.Stride), $px, $y * $bmp.Width * 4, $bmp.Width * 4)
        }
        $bmp.UnlockBits($data)
        for ($i = 0; $i -lt $n; $i += 4) { $b = $px[$i]; $px[$i] = $px[$i + 2]; $px[$i + 2] = $b } # BGRA to RGBA
        [System.IO.File]::WriteAllBytes($Out, $px)
    } finally { $bmp.Dispose() }
}

# A 24-bit BMP (what WixUI wants) from an opaque PNG.
function Write-Bmp24([string]$Png, [string]$Out) {
    $src = New-Object System.Drawing.Bitmap($Png)
    try {
        $dst = New-Object System.Drawing.Bitmap($src.Width, $src.Height, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
        $g = [System.Drawing.Graphics]::FromImage($dst)
        $g.Clear([System.Drawing.Color]::White)
        $g.DrawImageUnscaled($src, 0, 0)
        $g.Dispose()
        $dst.Save($Out, [System.Drawing.Imaging.ImageFormat]::Bmp)
        $dst.Dispose()
    } finally { $src.Dispose() }
}

# Crop a PNG to what is not transparent, plus $Pad pixels.
function Invoke-Trim([string]$Png, [string]$Out, [int]$Pad = 0) {
    $bmp = New-Object System.Drawing.Bitmap($Png)
    try {
        $rect = New-Object System.Drawing.Rectangle(0, 0, $bmp.Width, $bmp.Height)
        $data = $bmp.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
        $px = New-Object byte[] ($data.Stride * $bmp.Height)
        [System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $px, 0, $px.Length)
        $bmp.UnlockBits($data)
        $x0 = $bmp.Width; $y0 = $bmp.Height; $x1 = -1; $y1 = -1
        for ($y = 0; $y -lt $bmp.Height; $y++) {
            for ($x = 0; $x -lt $bmp.Width; $x++) {
                if ($px[$y * $data.Stride + $x * 4 + 3] -ne 0) {
                    if ($x -lt $x0) { $x0 = $x }; if ($x -gt $x1) { $x1 = $x }
                    if ($y -lt $y0) { $y0 = $y }; if ($y -gt $y1) { $y1 = $y }
                }
            }
        }
        if ($x1 -lt 0) { throw "$Png is empty" }
        $x0 = [math]::Max(0, $x0 - $Pad); $y0 = [math]::Max(0, $y0 - $Pad)
        $x1 = [math]::Min($bmp.Width - 1, $x1 + $Pad); $y1 = [math]::Min($bmp.Height - 1, $y1 + $Pad)
        $crop = $bmp.Clone((New-Object System.Drawing.Rectangle($x0, $y0, ($x1 - $x0 + 1), ($y1 - $y0 + 1))), [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
        $crop.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
        $crop.Dispose()
    } finally { $bmp.Dispose() }
}

# The mark's drawing, for inlining in another SVG: its <defs> and shapes
# with ids prefixed, no metadata or comments.
function Get-MarkInner([string]$Svg, [string]$Prefix) {
    $text = [System.IO.File]::ReadAllText($Svg)
    $text = [regex]::Replace($text, '(?s)<metadata>.*?</metadata>', '')
    $text = [regex]::Replace($text, '(?s)<!--.*?-->', '')
    $m = [regex]::Match($text, '(?s)<svg[^>]*>(.*)</svg>')
    if (-not $m.Success) { throw "no <svg> in $Svg" }
    $inner = $m.Groups[1].Value
    $inner = [regex]::Replace($inner, 'id="([^"]+)"', "id=`"$Prefix`$1`"")
    $inner = [regex]::Replace($inner, 'url\(#([^)]+)\)', "url(#$Prefix`$1)")
    $inner = [regex]::Replace($inner, '<circle[^>]*r="0"[^>]*/>', '')
    $inner = [regex]::Replace($inner, '(?m)^\s*\r?\n', '')
    return $inner.Trim()
}

$wordmarkFont = "font-family:'Segoe UI',system-ui,sans-serif;font-weight:900;letter-spacing:-0.02em"

function Get-BannerSvg([bool]$Dark) {
    $mark = Get-MarkInner $markSvg 'm-'
    if ($Dark) {
        $bg = '<linearGradient id="b-bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#161B22"/><stop offset="1" stop-color="#0D1117"/></linearGradient>'
        $glow = '#FF6A13'; $glowOpacity = '0.22'; $edge = '#30363D'
        $sky = '#FFFFFF'; $net = '#FF8A33'; $ink = '#F3F4F7'; $ink2 = '#A4A9B5'
    } else {
        $bg = '<linearGradient id="b-bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#FFF6EE"/><stop offset="1" stop-color="#FFFFFF"/></linearGradient>'
        $glow = '#FF9A3D'; $glowOpacity = '0.20'; $edge = '#F1E3D6'
        $sky = '#1C1C1E'; $net = '#FF6A13'; $ink = '#1C1C1E'; $ink2 = '#5A606C'
    }
    $theme = if ($Dark) { 'dark' } else { 'light' }
    return @"
<svg xmlns="http://www.w3.org/2000/svg" width="1280" height="400" viewBox="0 0 1280 400" role="img" aria-label="SkyNet: Talk. It clicks. An open-source desktop agent for Windows, built in Rust.">
  <!-- The README banner, $theme. Written by packaging/brand/build-brand.ps1 from assets/brand/skynet-mark.svg; edit the script, not this file. -->
  <defs>
    $bg
    <radialGradient id="b-glow" cx="0.5" cy="0.5" r="0.5"><stop offset="0" stop-color="$glow" stop-opacity="$glowOpacity"/><stop offset="1" stop-color="$glow" stop-opacity="0"/></radialGradient>
  </defs>
  <rect x="0.5" y="0.5" width="1279" height="399" rx="28" fill="url(#b-bg)" stroke="$edge"/>
  <circle cx="230" cy="200" r="210" fill="url(#b-glow)"/>
  <svg x="90" y="60" width="280" height="280" viewBox="0 0 512 512">
$mark
  </svg>
  <text x="410" y="206" font-family="'Segoe UI', system-ui, sans-serif" font-weight="900" font-size="150" letter-spacing="-3"><tspan fill="$sky">Sky</tspan><tspan fill="$net">Net</tspan></text>
  <text x="416" y="292" font-family="'Segoe UI', system-ui, sans-serif" font-weight="700" font-size="40" fill="$ink">Talk. It clicks.</text>
  <text x="416" y="338" font-family="'Segoe UI', system-ui, sans-serif" font-weight="400" font-size="26" fill="$ink2">An open-source desktop agent for Windows, built in Rust.</text>
</svg>
"@
}

function Write-Utf8([string]$Path, [string]$Text) {
    [System.IO.File]::WriteAllText($Path, ($Text -replace "`r`n", "`n"), (New-Object System.Text.UTF8Encoding($false)))
}

try {
    Write-Host "Edge: $Edge"
    $mark = Get-FileUrl $markSvg

    # 1. Social previews: GitHub (1280x640, uploaded by hand in the repository
    #    settings) and the site's og.png (1200x630).
    function Get-Card([int]$W, [int]$H, [string]$Line1, [string]$Line2) {
        # The longer line keeps a margin on the narrower card.
        $small = if ($W -lt 1280) { 24 } else { 26 }
        return @"
<div style="position:relative;width:${W}px;height:${H}px;overflow:hidden;background:linear-gradient(135deg,#FFF6EE 0%,#FFFFFF 55%,#FFF1E6 100%);font-family:'Segoe UI',system-ui,sans-serif">
<div style="position:absolute;left:-180px;top:-200px;width:760px;height:760px;border-radius:50%;background:radial-gradient(circle,rgba(255,154,61,.28) 0%,rgba(255,154,61,0) 70%)"></div>
<div style="position:absolute;right:-220px;bottom:-260px;width:700px;height:700px;border-radius:50%;background:radial-gradient(circle,rgba(255,106,19,.16) 0%,rgba(255,106,19,0) 70%)"></div>
<div style="position:absolute;left:96px;top:0;height:${H}px;display:flex;align-items:center">
<img src="$mark" width="300" height="300" style="filter:drop-shadow(0 18px 36px rgba(232,67,10,.28))">
<div style="margin-left:56px">
<div style="$wordmarkFont;font-size:150px;line-height:1;letter-spacing:-4px"><span style="color:#1C1C1E">Sky</span><span style="color:#FF6A13">Net</span></div>
<div style="margin-top:22px;font-size:46px;font-weight:700;color:#1C1C1E">$Line1</div>
<div style="margin-top:10px;font-size:${small}px;white-space:nowrap;color:#5A606C">$Line2</div>
</div></div>
<div style="position:absolute;left:96px;bottom:40px;font-size:24px;color:#5A606C">github.com/Muminur/SkyNet</div>
</div>
"@
    }
    $cardLine1 = 'You talk. It clicks.'
    $cardLine2 = 'Open-source desktop automation agent &middot; Windows &middot; any model'
    Invoke-Render -W 1280 -H 640 -Out (Join-Path $repo 'assets\social-preview.png') -Body (Get-Card 1280 640 $cardLine1 $cardLine2)
    Invoke-Render -W 1200 -H 630 -Out (Join-Path $repo 'docs\og.png') -Body (Get-Card 1200 630 $cardLine1 $cardLine2)
    if ($CardsOnly) { Write-Host 'Done (social previews only).'; return }

    # 2. The mark at each size.
    $tmp = @{}
    $jobs = @()
    foreach ($n in 16, 20, 24, 32, 48) { $tmp["small$n"] = Join-Path $work "small-$n.png"; $jobs += @{ Svg = $smallSvg; Size = $n; Out = $tmp["small$n"] } }
    foreach ($n in 32, 40, 48, 64, 128, 256, 512, 1024) { $tmp["full$n"] = Join-Path $work "full-$n.png"; $jobs += @{ Svg = $markSvg; Size = $n; Out = $tmp["full$n"] } }
    Invoke-Marks $jobs
    Copy-Item $tmp['small48'] (Join-Path $brand 'skynet-mark-small-48.png') -Force
    foreach ($n in 64, 128, 256, 512) { Copy-Item $tmp["full$n"] (Join-Path $brand "skynet-mark-$n.png") -Force }

    # 3. skynet.ico: the small mark up to 24 px, the full mark above.
    $ico = @()
    foreach ($n in 16, 20, 24) { $ico += @{ Size = $n; Bytes = [System.IO.File]::ReadAllBytes($tmp["small$n"]) } }
    foreach ($n in 32, 40, 48, 64, 256) { $ico += @{ Size = $n; Bytes = [System.IO.File]::ReadAllBytes($tmp["full$n"]) } }
    Write-Ico $ico (Join-Path $brand 'skynet.ico')

    # 4. The tray icon when the exe has no icon resource: raw RGBA, 32 px, small mark.
    Write-Rgba $tmp['small32'] (Join-Path $brand 'skynet-tray-32.rgba')

    # 5. The setup bundle's logo.
    Copy-Item $tmp['full64'] (Join-Path $brand 'setup-logo-64.png') -Force
    Copy-Item $tmp['full128'] (Join-Path $brand 'setup-logo-128.png') -Force

    # 6. WixUI bitmaps: the banner (top of the inner dialogs, text sits on
    #    its left) and the dialog (Welcome and Finish; text on the right).
    $bannerPng = Join-Path $work 'wix-banner.png'
    Invoke-Render -W 493 -H 58 -Out $bannerPng -Body "<div style=`"width:493px;height:58px;background:#FFFFFF;position:relative`"><img src=`"$mark`" width=`"40`" height=`"40`" style=`"position:absolute;right:12px;top:9px`"></div>"
    Write-Bmp24 $bannerPng (Join-Path $brand 'wix-banner.bmp')
    $dialogPng = Join-Path $work 'wix-dialog.png'
    Invoke-Render -W 493 -H 312 -Out $dialogPng -Body @"
<div style="width:493px;height:312px;background:#FFFFFF;position:relative">
<div style="position:absolute;left:0;top:0;width:164px;height:312px;background:linear-gradient(160deg,#FF9A3D 0%,#FF6A13 55%,#E8430A 100%)"></div>
<img src="$mark" width="112" height="112" style="position:absolute;left:26px;top:38px;filter:drop-shadow(0 4px 10px rgba(0,0,0,.18))">
<div style="position:absolute;left:0;width:164px;top:168px;text-align:center;$wordmarkFont;font-size:30px;color:#FFFFFF">SkyNet</div>
</div>
"@
    Write-Bmp24 $dialogPng (Join-Path $brand 'wix-dialog.bmp')

    # 7. The README banner, light and dark: SVG (mark inlined), then PNG.
    foreach ($dark in $false, $true) {
        $theme = if ($dark) { 'dark' } else { 'light' }
        $svgOut = Join-Path $brand "skynet-banner-$theme.svg"
        Write-Utf8 $svgOut (Get-BannerSvg $dark)
        Invoke-Render -W 1280 -H 400 -Out (Join-Path $brand "skynet-banner-$theme.png") -Body "<img src=`"$(Get-FileUrl $svgOut)`" width=`"1280`" height=`"400`">"
    }

    # 8. Lockups (mark + wordmark), trimmed: docs header and anywhere else.
    foreach ($dark in $false, $true) {
        $theme = if ($dark) { 'dark' } else { 'light' }
        $sky = if ($dark) { '#FFFFFF' } else { '#1C1C1E' }
        $net = if ($dark) { '#FF8A33' } else { '#FF6A13' }
        $raw = Join-Path $work "lockup-$theme.png"
        Invoke-Render -W 1400 -H 240 -Out $raw -Body @"
<div style="display:flex;align-items:center;height:240px;padding-left:4px">
<img src="$mark" width="216" height="216">
<div style="margin-left:22px;$wordmarkFont;font-size:168px;line-height:1;letter-spacing:-4px;white-space:nowrap"><span style="color:$sky">Sky</span><span style="color:$net">Net</span></div>
</div>
"@
        Invoke-Trim $raw (Join-Path $brand "skynet-lockup-$theme.png") 2
        Copy-Item (Join-Path $brand "skynet-lockup-$theme.png") (Join-Path $repo "docs\assets\skynet-logo-$theme.png") -Force
    }

    # 9. The site's favicon: the small mark, as it is.
    Copy-Item $smallSvg (Join-Path $repo 'docs\favicon.svg') -Force

    # 10. The Mac app icon.
    $icns = @(
        @{ Type = 'icp4'; Bytes = [System.IO.File]::ReadAllBytes($tmp['small16']) },
        @{ Type = 'ic11'; Bytes = [System.IO.File]::ReadAllBytes($tmp['full32']) },
        @{ Type = 'icp5'; Bytes = [System.IO.File]::ReadAllBytes($tmp['full32']) },
        @{ Type = 'ic12'; Bytes = [System.IO.File]::ReadAllBytes($tmp['full64']) },
        @{ Type = 'ic07'; Bytes = [System.IO.File]::ReadAllBytes($tmp['full128']) },
        @{ Type = 'ic13'; Bytes = [System.IO.File]::ReadAllBytes($tmp['full256']) },
        @{ Type = 'ic08'; Bytes = [System.IO.File]::ReadAllBytes($tmp['full256']) },
        @{ Type = 'ic14'; Bytes = [System.IO.File]::ReadAllBytes($tmp['full512']) },
        @{ Type = 'ic09'; Bytes = [System.IO.File]::ReadAllBytes($tmp['full512']) },
        @{ Type = 'ic10'; Bytes = [System.IO.File]::ReadAllBytes($tmp['full1024']) }
    )
    Write-Icns $icns (Join-Path $repo 'app\Resources\AppIcon.icns')

    Write-Host 'Done.'
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
