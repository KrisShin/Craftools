# Compose Microsoft Store promotional posters and logo assets from the rendered app screenshots.
# Usage (from repo root, after make_site_images.ps1 has produced the PNGs):
#   pwsh -NoProfile -File tools/make_site_images/scripts/make_store_posters.ps1
#   pwsh -NoProfile -File tools/make_site_images/scripts/make_store_posters.ps1 -Preset portrait
#   pwsh -NoProfile -File tools/make_site_images/scripts/make_store_posters.ps1 -Preset logos
# Presets:
#   all      -> wide 1920x1080 (main + settings), portrait 720x1080 (main),
#               square 1080x1080 (settings) and logos 300 / 150 / 70 px wide
#   wide     -> 1920x1080 main + settings posters
#   portrait -> 720x1080 main poster
#   square   -> 1080x1080 settings poster
#   logos    -> logo PNGs at 300 / 150 / 70 px width
# Requires Windows PowerShell 7 with System.Drawing (built-in on Windows).
[CmdletBinding()]
param(
    [string]$ImagesDir = "site_images",
    [string]$OutDir = "",
    [ValidateSet("all", "wide", "portrait", "square", "logos")]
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
$logoSrc = Join-Path $root "assets\icons\craftools-1024.png"
if (-not (Test-Path $logoSrc)) {
    $logoSrc = Join-Path $root "assets\icons\craftools-256.png"
}
$needShots = $Preset -ne "logos"
$needInputs = @($logoSrc)
if ($needShots) { $needInputs += @($launcherShot, $settingsShot) }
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
    $fill = [System.Drawing.Color]::FromArgb(30, 255, 255, 255)
    $border = [System.Drawing.Color]::FromArgb(60, 255, 255, 255)
    $textColor = [System.Drawing.Color]::FromArgb(235, 241, 245, 249)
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
    Fill-Rounded $g $x $y $eyW $h ($h / 2) ([System.Drawing.Color]::FromArgb(46, 96, 165, 250))
    Stroke-Rounded $g $x $y $eyW $h ($h / 2) ([System.Drawing.Color]::FromArgb(120, 125, 211, 252)) 1.2
    $dot = [single]($h * 0.27)
    $dotBrush = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(255, 125, 211, 252))
    $g.FillEllipse($dotBrush, [single]($x + 16), [single]($y + ($h - $dot) / 2), $dot, $dot)
    $dotBrush.Dispose()
    $th = Measure-Text $g $text $eyebrowFont
    Draw-Text $g $text $eyebrowFont ([System.Drawing.Color]::FromArgb(255, 191, 219, 254)) ([single]($x + 34)) ([single]($y + ($h - $th.Height) / 2))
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
    Stroke-Rounded $g $x $y $w $h $r ([System.Drawing.Color]::FromArgb(90, 255, 255, 255)) 2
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
    Draw-Text $g $url $urlFont ([System.Drawing.Color]::FromArgb(255, 125, 211, 252)) ([single]($rightEdge - $usz.Width)) $y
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
    $bg = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
        $rect,
        [System.Drawing.Color]::FromArgb(255, 7, 14, 30),
        [System.Drawing.Color]::FromArgb(255, 15, 32, 66),
        35.0)
    $g.FillRectangle($bg, $rect)
    $bg.Dispose()
    Draw-Glow $g ([single]($W * 0.82)) ([single]($H * 0.18)) ([single]([math]::Max($W, $H) * 0.58)) ([System.Drawing.Color]::FromArgb(88, 45, 212, 191))
    Draw-Glow $g ([single]($W * 0.18)) ([single]($H * 0.92)) ([single]([math]::Max($W, $H) * 0.54)) ([System.Drawing.Color]::FromArgb(96, 59, 130, 246))
    Draw-Glow $g ([single]($W * 0.66)) ([single]($H * 0.70)) ([single]([math]::Max($W, $H) * 0.46)) ([System.Drawing.Color]::FromArgb(66, 139, 92, 246))
    return @($bmp, $g)
}

$script:Version = "0.9.3"
$cargoToml = Get-Content (Join-Path $root "Cargo.toml") -Raw
if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
    $script:Version = $Matches[1]
}

# ---------- 1920x1080 landscape ----------
function Draw-PosterWide([string]$eyebrow, [string[]]$accentLines, [string[]]$headlineLines, [string]$desc, [string[]]$pills, [string]$caption, $shot, $logo, [string]$outPath) {
    $W = 1920
    $H = 1080
    $canvas = New-PosterCanvas $W $H
    $bmp = $canvas[0]
    $g = $canvas[1]
    try {
        Draw-Brand $g $logo $script:Version 96 76 64 36 16 ($W - 96)
        $left = 96
        $colW = 600
        Draw-Eyebrow $g $eyebrow $left 218 17 38
        $y = 288
        $accentFont = New-Font "Microsoft YaHei UI" 76 $true
        foreach ($line in $accentLines) {
            Draw-Text $g $line $accentFont ([System.Drawing.Color]::FromArgb(255, 125, 211, 252)) $left $y
            $y += 92
        }
        $accentFont.Dispose()
        $headFont = New-Font "Microsoft YaHei UI" 64 $true
        foreach ($line in $headlineLines) {
            Draw-Text $g $line $headFont ([System.Drawing.Color]::FromArgb(255, 248, 250, 252)) $left $y
            $y += 78
        }
        $headFont.Dispose()
        $y += 10
        $descFont = New-Font "Microsoft YaHei UI" 22 $false
        Draw-Paragraph $g $desc $descFont ([System.Drawing.Color]::FromArgb(225, 148, 163, 184)) $left $y $colW 120
        $y += 96
        $descFont.Dispose()
        $pillFont = New-Font "Microsoft YaHei UI" 18 $false
        $null = Draw-Pills $g $pills $pillFont $left ($y + 12) $colW 42 12
        $pillFont.Dispose()

        $shotW = 1120
        $shotH = [single]($shotW * $shot.Height / $shot.Width)
        $shotX = $W - $shotW - 76
        $shotY = [single](($H - $shotH) / 2 + 8)
        $drawnH = Draw-CardWithCaption $g $shot $caption $shotX $shotY $shotW 22 15
        if ($shotY + $drawnH -gt $H - 40) {
            throw "wide screenshot card overflows the canvas bottom (y=$($shotY + $drawnH))"
        }
        Draw-Footer $g $left ($H - 70) 18 "免费 · MIT 开源 · 无账号 · 无遥测 · 不请求管理员权限" ($W - 96)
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
            Draw-Text $g $line $accentFont ([System.Drawing.Color]::FromArgb(255, 125, 211, 252)) $pad $y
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
            Draw-Text $g $line $accentFont ([System.Drawing.Color]::FromArgb(255, 125, 211, 252)) $pad $y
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
        $pillFont = New-Font "Microsoft YaHei UI" 15.5 $false
        $pillsBottom = Draw-Pills $g $pills $pillFont $pad $y ($W - 2 * $pad) 36 8 0.55
        $pillFont.Dispose()

        $shotW = [single]($W - 2 * 96)
        $shotH = [single]($shotW * $shot.Height / $shot.Width)
        $shotX = 96
        $shotY = [single]($H - 66 - $shotH)
        if ($shotY - $pillsBottom -lt 22) {
            throw "square layout overlap: pills end at $pillsBottom, card starts at $shotY"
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
        try {
            $mainDesc = "输入关键词即搜即得，选中结果按 Tab 直接预览；`n截图标注、屏幕录屏、视频剪辑与 OCR 取字一站完成。"
            $mainDescCompact = "输入关键词即搜即得，按 Tab 直接预览；`n截图、录屏、视频剪辑与 OCR 取字一站完成。"
            $mainPills = @("文件秒搜", "快速预览", "截图标注", "录屏剪辑", "OCR 取字", "二维码识别", "LocalSend 互传", "保持唤醒", "深色 / 浅色主题")
            $settingsDesc = "搜索索引、截图录屏、视频编辑、LocalSend、`n保持唤醒、组件包、快捷键与主题外观统一管理，`n修改即时保存。"
            $settingsDescCompact = "搜索索引、截图录屏、视频编辑、LocalSend、`n保持唤醒、组件包、快捷键与主题外观统一管理。"
            $settingsPills = @("搜索索引", "截图与录屏", "视频编辑", "LocalSend", "保持唤醒", "组件包", "快捷键", "主题外观")

            if ($Preset -in @("all", "wide")) {
                Draw-PosterWide "离线优先 · 本地索引 · 毫秒响应" @("Alt + Space") @("秒搜电脑里的一切") $mainDesc $mainPills "启动器 · 搜索结果" $launcherImg $logo (Join-Path $OutDir "craftools-store-poster-main-1920x1080.png")
                Draw-PosterWide "原生设置中心 · 全部本机生效" @() @("所有功能，", "一个设置页搞定") $settingsDesc $settingsPills "设置 · 搜索索引" $settingsImg $logo (Join-Path $OutDir "craftools-store-poster-settings-1920x1080.png")
            }
            if ($Preset -in @("all", "portrait")) {
                Draw-PosterPortrait "离线优先 · 本地索引 · 毫秒响应" @("Alt + Space") @("秒搜电脑里的一切") $mainDescCompact $mainPills "启动器 · 搜索结果" $launcherImg $logo (Join-Path $OutDir "craftools-store-poster-main-720x1080.png")
            }
            if ($Preset -in @("all", "square")) {
                Draw-PosterSquare "原生设置中心 · 全部本机生效" @() @("所有功能，", "一个设置页搞定") $settingsDescCompact $settingsPills "设置 · 搜索索引" $settingsImg $logo (Join-Path $OutDir "craftools-store-poster-settings-1080x1080.png")
            }
        }
        finally {
            $launcherImg.Dispose(); $launcherMs.Dispose()
            $settingsImg.Dispose(); $settingsMs.Dispose()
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
