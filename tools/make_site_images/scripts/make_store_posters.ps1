# Compose Microsoft Store promotional posters and logo assets from the rendered app screenshots.
# Usage (from repo root, after make_site_images.ps1 has produced the PNGs):
#   pwsh -NoProfile -File tools/make_site_images/scripts/make_store_posters.ps1
#   pwsh -NoProfile -File tools/make_site_images/scripts/make_store_posters.ps1 -Preset portrait
#   pwsh -NoProfile -File tools/make_site_images/scripts/make_store_posters.ps1 -Preset logos
# Presets:
#   all      -> wide 1920x1080 (main + settings), portrait 720x1080 (main),
#               square 1080x1080 (settings), compact 584x800 (main)
#               and logos 300 / 150 / 70 px wide
#   wide     -> 1920x1080 main + settings posters
#   portrait -> 720x1080 main poster
#   square   -> 1080x1080 settings poster
#   compact  -> 584x800 main poster
#   logos    -> logo PNGs at 300 / 150 / 70 px width
# Requires Windows PowerShell 7 with System.Drawing (built-in on Windows).
[CmdletBinding()]
param(
    [string]$ImagesDir = "site_images",
    [string]$OutDir = "",
    [ValidateSet("all", "wide", "portrait", "square", "compact", "logos")]
    [string]$Preset = "all",
    [int[]]$LogoWidths = @(300, 150, 70)
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing

$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path
$imagesDir = if ([IO.Path]::IsPathRooted($ImagesDir)) { $ImagesDir } else { Join-Path $root $ImagesDir }
if (-not $OutDir) {
    $OutDir = Join-Path $imagesDir "store"
}
elseif (-not [IO.Path]::IsPathRooted($OutDir)) {
    $OutDir = Join-Path $root $OutDir
}
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

$launcherShot = Join-Path $imagesDir "craftools-screenshot-launcher-dark.png"
$settingsShot = Join-Path $imagesDir "craftools-screenshot-settings-dark.png"
$shortcutsShot = Join-Path $imagesDir "craftools-screenshot-settings-shortcuts-dark.png"
$logoSrc = Join-Path $root "assets\icons\craftools-1024.png"
if (-not (Test-Path $logoSrc)) {
    $logoSrc = Join-Path $root "assets\icons\craftools-256.png"
}
$needShots = $Preset -ne "logos"
$needInputs = @($logoSrc)
if ($needShots) { $needInputs += @($launcherShot, $settingsShot) }
if ($Preset -in @("all", "wide")) { $needInputs += @($shortcutsShot) }
foreach ($need in $needInputs) {
    if (-not (Test-Path $need)) {
        throw "missing input $need - run tools/make_site_images/scripts/make_site_images.ps1 first"
    }
}

$script:Typo = [System.Drawing.StringFormat]::GenericTypographic.Clone()
$script:Typo.FormatFlags = [System.Drawing.StringFormatFlags]::NoWrap -bor [System.Drawing.StringFormatFlags]::MeasureTrailingSpaces

function New-RoundedRect([single]$x, [single]$y, [single]$w, [single]$h, [single]$r) {
    $p = [System.Drawing.Drawing2D.GraphicsPath]::new()
    if ($r -le 0.5) {
        $p.AddRectangle([System.Drawing.RectangleF]::new($x, $y, $w, $h))
        return $p
    }
    $d = [single](2 * $r)
    $p.AddArc($x, $y, $d, $d, 180, 90)
    $p.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
    $p.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90)
    $p.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
    $p.CloseFigure()
    return $p
}

function New-Font([string]$family, [single]$size, [bool]$bold) {
    $style = if ($bold) { [System.Drawing.FontStyle]::Bold } else { [System.Drawing.FontStyle]::Regular }
    return [System.Drawing.Font]::new($family, $size, $style, [System.Drawing.GraphicsUnit]::Pixel)
}

function Fill-Rounded($g, [single]$x, [single]$y, [single]$w, [single]$h, [single]$r, $color) {
    $path = New-RoundedRect $x $y $w $h $r
    $brush = [System.Drawing.SolidBrush]::new($color)
    $g.FillPath($brush, $path)
    $brush.Dispose()
    $path.Dispose()
}

function Stroke-Rounded($g, [single]$x, [single]$y, [single]$w, [single]$h, [single]$r, $color, [single]$thickness) {
    $path = New-RoundedRect $x $y $w $h $r
    $pen = [System.Drawing.Pen]::new($color, $thickness)
    $g.DrawPath($pen, $path)
    $pen.Dispose()
    $path.Dispose()
}

function Draw-Glow($g, [single]$cx, [single]$cy, [single]$radius, $color) {
    $path = [System.Drawing.Drawing2D.GraphicsPath]::new()
    $path.AddEllipse($cx - $radius, $cy - $radius, $radius * 2, $radius * 2)
    $brush = [System.Drawing.Drawing2D.PathGradientBrush]::new($path)
    $brush.CenterColor = $color
    $brush.SurroundColors = @([System.Drawing.Color]::FromArgb(0, $color.R, $color.G, $color.B))
    $g.FillPath($brush, $path)
    $brush.Dispose()
    $path.Dispose()
}

function Measure-Text($g, [string]$text, $font) {
    return $g.MeasureString($text, $font, [System.Drawing.PointF]::new(0, 0), $script:Typo)
}

function Draw-Text($g, [string]$text, $font, $color, [single]$x, [single]$y) {
    $brush = [System.Drawing.SolidBrush]::new($color)
    $g.DrawString($text, $font, $brush, [System.Drawing.PointF]::new($x, $y), $script:Typo)
    $brush.Dispose()
}

function Draw-Paragraph($g, [string]$text, $font, $color, [single]$x, [single]$y, [single]$w, [single]$h) {
    $brush = [System.Drawing.SolidBrush]::new($color)
    $fmt = [System.Drawing.StringFormat]::new()
    $fmt.Alignment = [System.Drawing.StringAlignment]::Near
    $fmt.LineAlignment = [System.Drawing.StringAlignment]::Near
    $g.DrawString($text, $font, $brush, [System.Drawing.RectangleF]::new($x, $y, $w, $h), $fmt)
    $brush.Dispose()
    $fmt.Dispose()
}

function Draw-Pills($g, [string[]]$labels, $font, [single]$x, [single]$y, [single]$maxW, [single]$h, [single]$gap, [single]$padRatio = 0.72) {
    $cx = $x
    $cy = $y
    $fill = [System.Drawing.Color]::FromArgb(26, 255, 186, 80)
    $border = [System.Drawing.Color]::FromArgb(70, 255, 140, 96)
    $textColor = [System.Drawing.Color]::FromArgb(238, 255, 236, 226)
    $pad = [single]($h * $padRatio)
    foreach ($label in $labels) {
        $sz = Measure-Text $g $label $font
        $w = [single]([math]::Ceiling($sz.Width) + 2 * $pad)
        if ($cx -gt $x -and ($cx + $w) -gt ($x + $maxW)) {
            $cx = $x
            $cy += $h + $gap
        }
        Fill-Rounded $g $cx $cy $w $h ($h / 2) $fill
        Stroke-Rounded $g $cx $cy $w $h ($h / 2) $border 1.2
        $th = Measure-Text $g $label $font
        $tx = [single]($cx + ($w - $th.Width) / 2)
        $ty = [single]($cy + ($h - $th.Height) / 2)
        Draw-Text $g $label $font $textColor $tx $ty
        $cx += $w + $gap
    }
    return [single]($cy + $h)
}

function Import-Image([string]$path) {
    # Copy via memory stream so the source file is not left locked.
    $bytes = [System.IO.File]::ReadAllBytes($path)
    $ms = [System.IO.MemoryStream]::new($bytes)
    $img = [System.Drawing.Image]::FromStream($ms)
    return @($img, $ms)
}

function Draw-Brand($g, $logo, [string]$version, [single]$x, [single]$y, [single]$logoSize, [single]$titleSize, [single]$subSize, [single]$rightEdge) {
    $clip = New-RoundedRect $x $y $logoSize $logoSize ([single]($logoSize * 0.25))
    $g.SetClip($clip)
    $g.DrawImage($logo, [System.Drawing.RectangleF]::new($x, $y, $logoSize, $logoSize))
    $g.ResetClip()
    $clip.Dispose()
    $tx = [single]($x + $logoSize + $logoSize * 0.25)
    $titleFont = New-Font "Microsoft YaHei UI" $titleSize $true
    Draw-Text $g "Craftools" $titleFont ([System.Drawing.Color]::FromArgb(255, 248, 250, 252)) $tx ([single]($y + 1))
    $titleH = (Measure-Text $g "Craftools" $titleFont).Height
    $titleFont.Dispose()
    $subFont = New-Font "Microsoft YaHei UI" $subSize $false
    Draw-Text $g "TopUtils · Windows 原生效率工具" $subFont ([System.Drawing.Color]::FromArgb(190, 148, 163, 184)) ([single]($tx + 2)) ([single]($y + $logoSize - $subSize - 4))
    $subFont.Dispose()
    $badgeFont = New-Font "Microsoft YaHei UI" ([single]($subSize + 1)) $true
    $badge = "v$version"
    $bsz = Measure-Text $g $badge $badgeFont
    $bw = [single]([math]::Ceiling($bsz.Width) + 28)
    $bh = [single]($subSize + 18)
    $bx = [single]($rightEdge - $bw)
    $by = [single]($y + ($logoSize - $bh) / 2)
    Fill-Rounded $g $bx $by $bw $bh ($bh / 2) ([System.Drawing.Color]::FromArgb(34, 255, 255, 255))
    Stroke-Rounded $g $bx $by $bw $bh ($bh / 2) ([System.Drawing.Color]::FromArgb(70, 255, 255, 255)) 1.2
    $bth = Measure-Text $g $badge $badgeFont
    Draw-Text $g $badge $badgeFont ([System.Drawing.Color]::FromArgb(230, 226, 232, 240)) ([single]($bx + ($bw - $bth.Width) / 2)) ([single]($by + ($bh - $bth.Height) / 2))
    $badgeFont.Dispose()
}

function Draw-Eyebrow($g, [string]$text, [single]$x, [single]$y, [single]$fontSize, [single]$h) {
    $eyebrowFont = New-Font "Microsoft YaHei UI" $fontSize $true
    $eySize = Measure-Text $g $text $eyebrowFont
    $eyW = [single]([math]::Ceiling($eySize.Width) + 44)
    Fill-Rounded $g $x $y $eyW $h ($h / 2) ([System.Drawing.Color]::FromArgb(40, 255, 112, 80))
    Stroke-Rounded $g $x $y $eyW $h ($h / 2) ([System.Drawing.Color]::FromArgb(130, 255, 160, 96)) 1.2
    $dot = [single]($h * 0.27)
    $dotBrush = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(255, 255, 186, 80))
    $g.FillEllipse($dotBrush, [single]($x + 16), [single]($y + ($h - $dot) / 2), $dot, $dot)
    $dotBrush.Dispose()
    $th = Measure-Text $g $text $eyebrowFont
    Draw-Text $g $text $eyebrowFont ([System.Drawing.Color]::FromArgb(255, 255, 224, 190)) ([single]($x + 34)) ([single]($y + ($h - $th.Height) / 2))
    $eyebrowFont.Dispose()
}

function Draw-ScreenshotCard($g, $img, [single]$x, [single]$y, [single]$w, [single]$r) {
    $h = [single]($w * $img.Height / $img.Width)
    # Soft layered shadow under the window card.
    foreach ($layer in @(@(26, 22, 18, 14), @(16, 26, 10, 12), @(8, 30, 4, 10))) {
        $spread = $layer[0]
        $alpha = $layer[1]
        $oy = $layer[2] * ($r / 22)
        $spread = [single]($spread * ($r / 22))
        $p = New-RoundedRect ($x - $spread) ($y - $spread + $oy) ($w + 2 * $spread) ($h + 2 * $spread) ($r + $spread)
        $b = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb($alpha, 0, 0, 0))
        $g.FillPath($b, $p)
        $b.Dispose()
        $p.Dispose()
    }
    $clip = New-RoundedRect $x $y $w $h $r
    $g.SetClip($clip)
    $g.DrawImage($img, [System.Drawing.RectangleF]::new($x, $y, $w, $h))
    $g.ResetClip()
    $clip.Dispose()
    Stroke-Rounded $g $x $y $w $h $r ([System.Drawing.Color]::FromArgb(125, 255, 140, 96)) 2
    Stroke-Rounded $g ($x + 1) ($y + 1) ($w - 2) ($h - 2) ($r - 1) ([System.Drawing.Color]::FromArgb(40, 0, 0, 0)) 1
    return $h
}

function Draw-CardWithCaption($g, $shot, [string]$caption, [single]$x, [single]$y, [single]$w, [single]$r, [single]$capSize) {
    $capFont = New-Font "Microsoft YaHei UI" $capSize $true
    $capSz = Measure-Text $g $caption $capFont
    $capH = [single]($capSize + 16)
    $capW = [single]([math]::Ceiling($capSz.Width) + 30)
    Fill-Rounded $g ($x + 4) ($y - $capH - 12) $capW $capH ([single]($capH * 0.3)) ([System.Drawing.Color]::FromArgb(52, 15, 23, 42))
    Stroke-Rounded $g ($x + 4) ($y - $capH - 12) $capW $capH ([single]($capH * 0.3)) ([System.Drawing.Color]::FromArgb(70, 255, 255, 255)) 1
    $cth = Measure-Text $g $caption $capFont
    Draw-Text $g $caption $capFont ([System.Drawing.Color]::FromArgb(220, 203, 213, 225)) ([single]($x + 19)) ([single]($y - $capH - 12 + ($capH - $cth.Height) / 2))
    $capFont.Dispose()
    return (Draw-ScreenshotCard $g $shot $x $y $w $r)
}

function Draw-Footer($g, [single]$x, [single]$y, [single]$fontSize, [string]$leftText, [single]$rightEdge) {
    $footFont = New-Font "Microsoft YaHei UI" $fontSize $false
    Draw-Text $g $leftText $footFont ([System.Drawing.Color]::FromArgb(200, 148, 163, 184)) $x $y
    $footFont.Dispose()
    $urlFont = New-Font "Microsoft YaHei UI" $fontSize $true
    $url = "toputils.top/craftools"
    $usz = Measure-Text $g $url $urlFont
    Draw-Text $g $url $urlFont ([System.Drawing.Color]::FromArgb(255, 255, 186, 80)) ([single]($rightEdge - $usz.Width)) $y
    $urlFont.Dispose()
}

function New-PosterCanvas([int]$W, [int]$H) {
    $bmp = [System.Drawing.Bitmap]::new($W, $H, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $bmp.SetResolution(96, 96)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::AntiAlias
    $rect = [System.Drawing.Rectangle]::new(0, 0, $W, $H)
    # Ember palette: obsidian plum base with coral / amber glows, matching the v0.9.6 UI.
    $bg = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
        $rect,
        [System.Drawing.Color]::FromArgb(255, 18, 12, 16),
        [System.Drawing.Color]::FromArgb(255, 36, 19, 23),
        35.0)
    $g.FillRectangle($bg, $rect)
    $bg.Dispose()
    Draw-Glow $g ([single]($W * 0.86)) ([single]($H * 0.08)) ([single]([math]::Max($W, $H) * 0.62)) ([System.Drawing.Color]::FromArgb(92, 255, 112, 80))
    Draw-Glow $g ([single]($W * 0.12)) ([single]($H * 0.96)) ([single]([math]::Max($W, $H) * 0.58)) ([System.Drawing.Color]::FromArgb(78, 255, 186, 80))
    Draw-Glow $g ([single]($W * 0.62)) ([single]($H * 0.72)) ([single]([math]::Max($W, $H) * 0.46)) ([System.Drawing.Color]::FromArgb(54, 190, 70, 110))
    # Top brand energy line: coral to amber.
    $lineRect = [System.Drawing.RectangleF]::new(0, 0, $W, 6)
    $lineBrush = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
        $lineRect,
        [System.Drawing.Color]::FromArgb(255, 255, 112, 80),
        [System.Drawing.Color]::FromArgb(255, 255, 186, 80),
        0.0)
    $g.FillRectangle($lineBrush, $lineRect)
    $lineBrush.Dispose()
    return @($bmp, $g)
}

$script:Version = "0.9.7"
$cargoToml = Get-Content (Join-Path $root "Cargo.toml") -Raw
if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
    $script:Version = $Matches[1]
}

function Draw-GradientText($g, [string]$text, $font, [single]$x, [single]$y) {
    $sz = Measure-Text $g $text $font
    $rect = [System.Drawing.RectangleF]::new($x, $y, [single]($sz.Width + 12), [single]($sz.Height + 6))
    $brush = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
        $rect,
        [System.Drawing.Color]::FromArgb(255, 255, 112, 80),
        [System.Drawing.Color]::FromArgb(255, 255, 186, 80),
        0.0)
    $g.DrawString($text, $font, $brush, [System.Drawing.PointF]::new($x, $y), $script:Typo)
    $brush.Dispose()
}

function Draw-FeatureTile($g, [string]$title, [string]$body, [single]$x, [single]$y, [single]$w, [single]$h) {
    Fill-Rounded $g $x $y $w $h 16 ([System.Drawing.Color]::FromArgb(30, 255, 236, 226))
    Stroke-Rounded $g $x $y $w $h 16 ([System.Drawing.Color]::FromArgb(52, 255, 150, 96)) 1.2
    # Left coral-to-amber accent bar.
    $barRect = [System.Drawing.RectangleF]::new($x + 14, $y + 16, 4, $h - 32)
    $barBrush = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
        $barRect,
        [System.Drawing.Color]::FromArgb(255, 255, 112, 80),
        [System.Drawing.Color]::FromArgb(255, 255, 186, 80),
        90.0)
    $g.FillRectangle($barBrush, $barRect)
    $barBrush.Dispose()
    $titleFont = New-Font "Microsoft YaHei UI" 20 $true
    Draw-Text $g $title $titleFont ([System.Drawing.Color]::FromArgb(255, 255, 242, 232)) ($x + 30) ($y + 10)
    $titleFont.Dispose()
    $bodyFont = New-Font "Microsoft YaHei UI" 13.5 $false
    Draw-Text $g $body $bodyFont ([System.Drawing.Color]::FromArgb(205, 226, 200, 188)) ($x + 30) ($y + 43)
    $bodyFont.Dispose()
}

function Draw-StoreBadge($g, [string]$text, [single]$rightEdge, [single]$y, [single]$fontSize, [single]$h) {
    $font = New-Font "Microsoft YaHei UI" $fontSize $true
    $sz = Measure-Text $g $text $font
    $w = [single]([math]::Ceiling($sz.Width) + 48)
    $x = [single]($rightEdge - $w)
    $path = New-RoundedRect $x $y $w $h ($h / 2)
    $brush = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
        [System.Drawing.RectangleF]::new($x, $y, $w, $h),
        [System.Drawing.Color]::FromArgb(255, 255, 112, 80),
        [System.Drawing.Color]::FromArgb(255, 255, 186, 80),
        0.0)
    $g.FillPath($brush, $path)
    $brush.Dispose()
    $path.Dispose()
    $th = Measure-Text $g $text $font
    Draw-Text $g $text $font ([System.Drawing.Color]::FromArgb(235, 38, 18, 14)) ([single]($x + ($w - $th.Width) / 2)) ([single]($y + ($h - $th.Height) / 2))
    $font.Dispose()
}

# ---------- 1920x1080 landscape (Ember redesign) ----------
function Draw-PosterWide([string]$eyebrow, [string[]]$accentLines, [string[]]$headlineLines, [string]$desc, $tiles, [string[]]$pills, [string]$badge, [string]$caption, $shot, $logo, [string]$outPath) {
    $W = 1920
    $H = 1080
    $canvas = New-PosterCanvas $W $H
    $bmp = $canvas[0]
    $g = $canvas[1]
    try {
        Draw-Brand $g $logo $script:Version 96 62 60 34 15 ($W - 96)
        Draw-StoreBadge $g $badge ($W - 96) 74 17 40
        $left = 96
        $colW = 620
        Draw-Eyebrow $g $eyebrow $left 184 17 38
        $y = 244
        if ($accentLines.Count -gt 0) {
            $accentFont = New-Font "Microsoft YaHei UI" 70 $true
            foreach ($line in $accentLines) {
                Draw-GradientText $g $line $accentFont $left ([single]$y)
                $y += 84
            }
            $accentFont.Dispose()
        }
        $headFont = New-Font "Microsoft YaHei UI" 58 $true
        foreach ($line in $headlineLines) {
            Draw-Text $g $line $headFont ([System.Drawing.Color]::FromArgb(255, 255, 244, 236)) $left ([single]$y)
            $y += 70
        }
        $headFont.Dispose()
        $y += 12
        $descFont = New-Font "Microsoft YaHei UI" 21 $false
        Draw-Paragraph $g $desc $descFont ([System.Drawing.Color]::FromArgb(220, 226, 198, 184)) $left $y $colW 96
        $y += 88
        $descFont.Dispose()
        $tileW = [single](($colW - 14) / 2)
        $tileH = 78
        $tileGap = 14
        $tx = $left
        for ($i = 0; $i -lt $tiles.Count; $i++) {
            $col = $i % 2
            $row = [math]::Floor($i / 2)
            Draw-FeatureTile $g $tiles[$i][0] $tiles[$i][1] ([single]($tx + $col * ($tileW + $tileGap))) ([single]($y + $row * ($tileH + $tileGap))) $tileW $tileH
        }
        $rows = [math]::Ceiling($tiles.Count / 2)
        $y += $rows * ($tileH + $tileGap) + 12
        $pillFont = New-Font "Microsoft YaHei UI" 16.5 $false
        $pillsBottom = Draw-Pills $g $pills $pillFont $left ([single]$y) $colW 38 10
        $pillFont.Dispose()

        $shotW = 1080
        $shotH = [single]($shotW * $shot.Height / $shot.Width)
        $shotX = $W - $shotW - 72
        $shotY = [single](($H - $shotH) / 2 + 8)
        $drawnH = Draw-CardWithCaption $g $shot $caption $shotX $shotY $shotW 22 15
        if ($shotY + $drawnH -gt $H - 40) {
            throw "wide screenshot card overflows the canvas bottom (y=$($shotY + $drawnH))"
        }
        if ($pillsBottom -gt $H - 92) {
            throw "wide text column overlaps the footer (pills end at $pillsBottom)"
        }
        Draw-Footer $g $left ($H - 66) 18 "免费 · MIT 开源 · 无账号 · 无遥测 · 不请求管理员权限" ($W - 96)
        $bmp.Save($outPath, [System.Drawing.Imaging.ImageFormat]::Png)
        Write-Host "  $(Split-Path $outPath -Leaf)  (${W}x${H})"
    }
    finally {
        $g.Dispose()
        $bmp.Dispose()
    }
}

# ---------- 720x1080 portrait ----------
function Draw-PosterPortrait([string]$eyebrow, [string[]]$accentLines, [string[]]$headlineLines, [string]$desc, [string[]]$pills, [string]$caption, $shot, $logo, [string]$outPath) {
    $W = 720
    $H = 1080
    $pad = 40
    $canvas = New-PosterCanvas $W $H
    $bmp = $canvas[0]
    $g = $canvas[1]
    try {
        Draw-Brand $g $logo $script:Version $pad 40 48 28 13 ($W - $pad)
        Draw-Eyebrow $g $eyebrow $pad 132 15 34
        $y = 186
        $accentFont = New-Font "Microsoft YaHei UI" 50 $true
        foreach ($line in $accentLines) {
            Draw-Text $g $line $accentFont ([System.Drawing.Color]::FromArgb(255, 255, 186, 80)) $pad $y
            $y += 60
        }
        $accentFont.Dispose()
        $headFont = New-Font "Microsoft YaHei UI" 42 $true
        foreach ($line in $headlineLines) {
            Draw-Text $g $line $headFont ([System.Drawing.Color]::FromArgb(255, 248, 250, 252)) $pad $y
            $y += 52
        }
        $headFont.Dispose()
        $y += 6
        $descFont = New-Font "Microsoft YaHei UI" 16.5 $false
        Draw-Paragraph $g $desc $descFont ([System.Drawing.Color]::FromArgb(225, 148, 163, 184)) $pad $y ($W - 2 * $pad) 80
        $y += 76
        $descFont.Dispose()
        $pillFont = New-Font "Microsoft YaHei UI" 15 $false
        $pillsBottom = Draw-Pills $g $pills $pillFont $pad $y ($W - 2 * $pad) 34 10
        $pillFont.Dispose()

        $shotW = [single]($W - 2 * 28)
        $shotH = [single]($shotW * $shot.Height / $shot.Width)
        $shotX = 28
        $shotY = [single]($H - 68 - $shotH)
        if ($shotY - $pillsBottom -lt 16) {
            throw "portrait layout overlap: pills end at $pillsBottom, card starts at $shotY"
        }
        $drawnH = Draw-CardWithCaption $g $shot $caption $shotX $shotY $shotW 18 13
        if ($shotY + $drawnH -gt $H - 30) {
            throw "portrait screenshot card overflows the canvas bottom"
        }
        Draw-Footer $g $pad ($H - 46) 13 "免费 · MIT 开源 · 无账号 · 无遥测 · 不请求管理员权限" ($W - $pad)
        $bmp.Save($outPath, [System.Drawing.Imaging.ImageFormat]::Png)
        Write-Host "  $(Split-Path $outPath -Leaf)  (${W}x${H})"
    }
    finally {
        $g.Dispose()
        $bmp.Dispose()
    }
}

# ---------- 1080x1080 square ----------
function Draw-PosterSquare([string]$eyebrow, [string[]]$accentLines, [string[]]$headlineLines, [string]$desc, [string[]]$pills, [string]$caption, $shot, $logo, [string]$outPath) {
    $W = 1080
    $H = 1080
    $pad = 64
    $canvas = New-PosterCanvas $W $H
    $bmp = $canvas[0]
    $g = $canvas[1]
    try {
        Draw-Brand $g $logo $script:Version $pad 36 52 30 14 ($W - $pad)
        Draw-Eyebrow $g $eyebrow $pad 112 15 34
        $y = 160
        $accentFont = New-Font "Microsoft YaHei UI" 46 $true
        foreach ($line in $accentLines) {
            Draw-Text $g $line $accentFont ([System.Drawing.Color]::FromArgb(255, 255, 186, 80)) $pad $y
            $y += 54
        }
        $accentFont.Dispose()
        $headFont = New-Font "Microsoft YaHei UI" 42 $true
        foreach ($line in $headlineLines) {
            Draw-Text $g $line $headFont ([System.Drawing.Color]::FromArgb(255, 248, 250, 252)) $pad $y
            $y += 50
        }
        $headFont.Dispose()
        $y += 2
        $descFont = New-Font "Microsoft YaHei UI" 18 $false
        Draw-Paragraph $g $desc $descFont ([System.Drawing.Color]::FromArgb(225, 148, 163, 184)) $pad $y ($W - 2 * $pad) 72
        $y += 62
        $descFont.Dispose()
        $pillFont = New-Font "Microsoft YaHei UI" 14.5 $false
        $pillsBottom = Draw-Pills $g $pills $pillFont $pad $y ($W - 2 * $pad) 36 8 0.55
        $pillFont.Dispose()

        $shotW = [single]($W - 2 * 130)
        $shotH = [single]($shotW * $shot.Height / $shot.Width)
        $shotX = 130
        $shotY = [single]($H - 66 - $shotH)
        if ($shotY - ($capSize + 16) - 12 - $pillsBottom -lt 14) {
            throw "square layout overlap: pills end at $pillsBottom, caption starts at $($shotY - $capSize - 28)"
        }
        $drawnH = Draw-CardWithCaption $g $shot $caption $shotX $shotY $shotW 20 14
        if ($shotY + $drawnH -gt $H - 28) {
            throw "square screenshot card overflows the canvas bottom"
        }
        Draw-Footer $g $pad ($H - 44) 14 "免费 · MIT 开源 · 无账号 · 无遥测 · 不请求管理员权限" ($W - $pad)
        $bmp.Save($outPath, [System.Drawing.Imaging.ImageFormat]::Png)
        Write-Host "  $(Split-Path $outPath -Leaf)  (${W}x${H})"
    }
    finally {
        $g.Dispose()
        $bmp.Dispose()
    }
}

# ---------- 584x800 compact portrait ----------
function Draw-PosterCompact([string]$eyebrow, [string[]]$accentLines, [string[]]$headlineLines, [string]$desc, $tiles, [string[]]$pills, [string]$caption, $shot, $logo, [string]$outPath) {
    $W = 584
    $H = 800
    $pad = 36
    $canvas = New-PosterCanvas $W $H
    $bmp = $canvas[0]
    $g = $canvas[1]
    try {
        Draw-Brand $g $logo $script:Version $pad 28 44 26 12 ($W - $pad)
        Draw-Eyebrow $g $eyebrow $pad 92 13 30
        $y = 130
        $accentFont = New-Font "Microsoft YaHei UI" 40 $true
        foreach ($line in $accentLines) {
            Draw-GradientText $g $line $accentFont $pad ([single]$y)
            $y += 48
        }
        $accentFont.Dispose()
        $headFont = New-Font "Microsoft YaHei UI" 32 $true
        foreach ($line in $headlineLines) {
            Draw-Text $g $line $headFont ([System.Drawing.Color]::FromArgb(255, 255, 244, 236)) $pad ([single]$y)
            $y += 40
        }
        $headFont.Dispose()
        $y += 4
        $descFont = New-Font "Microsoft YaHei UI" 13.5 $false
        Draw-Paragraph $g $desc $descFont ([System.Drawing.Color]::FromArgb(222, 226, 198, 184)) $pad $y ($W - 2 * $pad) 48
        $y += 44
        $descFont.Dispose()
        $pillFont = New-Font "Microsoft YaHei UI" 12 $false
        $pillsBottom = Draw-Pills $g $pills $pillFont $pad ([single]$y) ($W - 2 * $pad) 28 8 0.6
        $pillFont.Dispose()
        $tileW = [single](($W - 2 * $pad - 10) / 2)
        $tileH = 48
        $tileY = [single]($pillsBottom + 10)
        for ($i = 0; $i -lt $tiles.Count; $i++) {
            Draw-FeatureTile $g $tiles[$i][0] $tiles[$i][1] ([single]($pad + $i * ($tileW + 10))) $tileY $tileW $tileH
        }
        if ($tiles.Count -gt 0) { $tileY = [single]($tileY + $tileH) }

        $shotW = [single]($W - 2 * 40)
        $shotH = [single]($shotW * $shot.Height / $shot.Width)
        $shotX = 40
        $shotY = [single]($H - 42 - $shotH)
        $capTop = [single]($shotY - (13 + 16) - 12)
        if ($capTop - $tileY -lt 10) {
            throw "compact layout overlap: content ends at $tileY, caption starts at $capTop"
        }
        $drawnH = Draw-CardWithCaption $g $shot $caption $shotX $shotY $shotW 16 13
        if ($shotY + $drawnH -gt $H - 32) {
            throw "compact screenshot card overflows the canvas bottom"
        }
        Draw-Footer $g $pad ($H - 34) 11 "免费 · MIT 开源 · 无账号 · 无遥测 · 不请求管理员权限" ($W - $pad)
        $bmp.Save($outPath, [System.Drawing.Imaging.ImageFormat]::Png)
        Write-Host "  $(Split-Path $outPath -Leaf)  (${W}x${H})"
    }
    finally {
        $g.Dispose()
        $bmp.Dispose()
    }
}

# ---------- Logo PNGs at the requested pixel widths ----------
function Export-Logos($logo, [string]$dir, [int[]]$widths) {
    New-Item -ItemType Directory -Path $dir -Force | Out-Null
    foreach ($w in $widths) {
        if ($w -lt 16 -or $w -gt 1024) {
            throw "logo width must be between 16 and 1024 (got $w)"
        }
        $bmp = [System.Drawing.Bitmap]::new($w, $w, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
        $bmp.SetResolution(96, 96)
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        try {
            $g.CompositingMode = [System.Drawing.Drawing2D.CompositingMode]::SourceCopy
            $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
            $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
            $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
            $g.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
            $attrs = [System.Drawing.Imaging.ImageAttributes]::new()
            $attrs.SetWrapMode([System.Drawing.Drawing2D.WrapMode]::TileFlipXY)
            $g.DrawImage(
                $logo,
                [System.Drawing.Rectangle]::new(0, 0, $w, $w),
                0, 0, $logo.Width, $logo.Height,
                [System.Drawing.GraphicsUnit]::Pixel,
                $attrs)
            $attrs.Dispose()
        }
        finally {
            $g.Dispose()
        }
        $out = Join-Path $dir "craftools-logo-$w.png"
        $bmp.Save($out, [System.Drawing.Imaging.ImageFormat]::Png)
        $bmp.Dispose()
        Write-Host "  $(Split-Path $out -Leaf)  (${w}x${w})"
    }
}

$logoPair = Import-Image $logoSrc
$logo = $logoPair[0]
$logoMs = $logoPair[1]
try {
    if ($Preset -eq "logos") {
        Write-Host "logos: $($LogoWidths -join ', ')"
        Export-Logos $logo (Join-Path $OutDir "logos") $LogoWidths
    }
    else {
        $launcherPair = Import-Image $launcherShot
        $launcherImg = $launcherPair[0]
        $launcherMs = $launcherPair[1]
        $settingsPair = Import-Image $settingsShot
        $settingsImg = $settingsPair[0]
        $settingsMs = $settingsPair[1]
        $shortcutsPair = $null
        $shortcutsImg = $null
        $shortcutsMs = $null
        if ($Preset -in @("all", "wide")) {
            $shortcutsPair = Import-Image $shortcutsShot
            $shortcutsImg = $shortcutsPair[0]
            $shortcutsMs = $shortcutsPair[1]
        }
        try {
            $mainDesc = "拼音与模糊匹配，选中结果按 Tab 直接预览；`n截图标注、OCR 取字、录屏剪辑与 LocalSend 一站完成。"
            $mainDescCompact = "拼音与模糊匹配，按 Tab 直接预览；`n截图、OCR、录屏剪辑与 LocalSend 一站完成。"
            $mainPills = @("文件秒搜", "快速预览", "截图标注", "录屏剪辑", "OCR 取字", "二维码识别", "LocalSend 互传", "保持唤醒", "找鼠标", "Ember 余烬玻璃")
            $mainTiles = @(
                @("秒搜启动器", "拼音 · 模糊匹配 · 毫秒响应"),
                @("独立预览窗口", "图片 · 文档 · 压缩包"),
                @("截图与 OCR", "滚动长截图 · 内置 PP-OCRv6"),
                @("找鼠标", "连按 3 次 Ctrl 聚光灯定位")
            )
            $settingsDesc = "搜索索引、截图与录屏、视频编辑、LocalSend、`n保持唤醒、组件包、快捷键与外观主题，修改即时保存。"
            $settingsDescCompact = "搜索索引、截图录屏、视频编辑、LocalSend、`n保持唤醒、组件包、快捷键与主题外观统一管理。"
            $settingsPills = @("搜索索引", "截图与录屏", "视频编辑", "LocalSend", "保持唤醒", "组件包", "快捷键")
            $settingsTiles = @(
                @("找鼠标", "默认连按 3 次 Ctrl · 可改绑可关闭"),
                @("Ember 余烬玻璃", "珊瑚橙 → 琥珀金渐变主题"),
                @("10 个设置页签", "索引 · 录屏 · 互传 · 组件包"),
                @("商店版内置 OCR", "ONNX Runtime + PP-OCRv6 + MI-GAN")
            )
            $storeBadge = "已上架 Microsoft Store"

            if ($Preset -in @("all", "wide")) {
                Draw-PosterWide "离线优先 · 本地索引 · 毫秒响应" @("Alt + Space") @("秒搜电脑里的一切") $mainDesc $mainTiles $mainPills $storeBadge "启动器 · 搜索结果" $launcherImg $logo (Join-Path $OutDir "craftools-store-poster-main-1920x1080.png")
                Draw-PosterWide "原生设置中心 · 10 个页签 · 全部本机生效" @() @("所有功能，", "一个设置页搞定") $settingsDesc $settingsTiles $settingsPills $storeBadge "设置 · 快捷键与找鼠标" $shortcutsImg $logo (Join-Path $OutDir "craftools-store-poster-settings-1920x1080.png")
            }
            if ($Preset -in @("all", "portrait")) {
                Draw-PosterPortrait "离线优先 · 本地索引 · 毫秒响应" @("Alt + Space") @("秒搜电脑里的一切") $mainDescCompact $mainPills "启动器 · 搜索结果" $launcherImg $logo (Join-Path $OutDir "craftools-store-poster-main-720x1080.png")
            }
            if ($Preset -in @("all", "square")) {
                Draw-PosterSquare "原生设置中心 · 全部本机生效" @() @("所有功能，", "一个设置页搞定") $settingsDescCompact $settingsPills "设置 · 搜索索引" $settingsImg $logo (Join-Path $OutDir "craftools-store-poster-settings-1080x1080.png")
            }
            if ($Preset -in @("all", "compact")) {
                $compactDesc = "拼音与模糊匹配，按 Tab 直接预览；`n截图、OCR、录屏剪辑与 LocalSend 一站完成。"
                $compactPills = @("文件秒搜", "快速预览", "OCR 取字", "录屏剪辑", "找鼠标")
                $compactTiles = @(
                    @("Ember 余烬玻璃", "珊瑚橙 → 琥珀金渐变"),
                    @("商店版内置 OCR", "PP-OCRv6 · 自动更新")
                )
                Draw-PosterCompact "离线优先 · 本地索引 · 毫秒响应" @("Alt + Space") @("秒搜电脑里的一切") $compactDesc $compactTiles $compactPills "启动器 · 搜索结果" $launcherImg $logo (Join-Path $OutDir "craftools-store-poster-main-584x800.png")
            }
        }
        finally {
            $launcherImg.Dispose(); $launcherMs.Dispose()
            $settingsImg.Dispose(); $settingsMs.Dispose()
            if ($shortcutsImg) { $shortcutsImg.Dispose(); $shortcutsMs.Dispose() }
        }
        if ($Preset -eq "all") {
            Write-Host "logos: $($LogoWidths -join ', ')"
            Export-Logos $logo (Join-Path $OutDir "logos") $LogoWidths
        }
    }
}
finally {
    $logo.Dispose(); $logoMs.Dispose()
}

Write-Host "done: $OutDir"
