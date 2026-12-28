# Regenerate Craftools interface screenshots from the app's off-screen renderer.
# Usage (from repo root):
#   pwsh -NoProfile -File tools/make_site_images/scripts/make_site_images.ps1
#   pwsh -NoProfile -File tools/make_site_images/scripts/make_site_images.ps1 -Build
#   pwsh -NoProfile -File tools/make_site_images/scripts/make_site_images.ps1 -Set site
#   pwsh -NoProfile -File tools/make_site_images/scripts/make_site_images.ps1 -Scale 2 -Width 1100 -Height 720
[CmdletBinding()]
param(
    [switch]$Build,
    [double]$Scale = 1.5,
    [int]$Width = 1100,
    [int]$Height = 720,
    [string]$OutDir = "site_images",
    [ValidateSet("all", "site")]
    [string]$Set = "all"
)

$ErrorActionPreference = "Stop"

if ($Scale -lt 1 -or $Scale -gt 4) {
    throw "-Scale must be between 1 and 4 (got $Scale)"
}
if ($Width -lt 320 -or $Width -gt 4096) {
    throw "-Width must be between 320 and 4096 (got $Width)"
}
if ($Height -lt 240 -or $Height -gt 4096) {
    throw "-Height must be between 240 and 4096 (got $Height)"
}

$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path
$exe = Join-Path $root "target\debug\Craftools.exe"
$outDir = if ([IO.Path]::IsPathRooted($OutDir)) { $OutDir } else { Join-Path $root $OutDir }
$scaleText = $Scale.ToString([Globalization.CultureInfo]::InvariantCulture)

if ($Build -or -not (Test-Path $exe)) {
    Write-Host "building Craftools with the render feature..."
    Push-Location $root
    try {
        & cargo build -p craftools-app --bin Craftools --features render
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build failed (exit $LASTEXITCODE)"
        }
    }
    finally {
        Pop-Location
    }
}

if (-not (Test-Path $exe)) {
    throw "$exe is missing. Run this script with -Build first."
}

New-Item -ItemType Directory -Path $outDir -Force | Out-Null

$themes = @("dark", "light")
$tabs = @(
    "appearance", "launcher", "index", "capture", "video-editor",
    "drop", "awake", "packs", "shortcuts", "about"
)

$shots = @()
if ($Set -eq "site") {
    # 官网 /craftools/ 直接引用的 4 张图，保持历史文件名不变。
    $shots += @{ Name = "craftools-screenshot-launcher-dark.png"; View = "launcher"; Theme = "dark"; Width = $Width; Height = $Height }
    $shots += @{ Name = "craftools-screenshot-launcher-light.png"; View = "launcher"; Theme = "light"; Width = $Width; Height = $Height }
    $shots += @{ Name = "craftools-screenshot-settings-dark.png"; View = "settings"; Tab = "index"; Theme = "dark"; Width = $Width; Height = $Height }
    $shots += @{ Name = "craftools-screenshot-settings-light.png"; View = "settings"; Tab = "index"; Theme = "light"; Width = $Width; Height = $Height }
}
else {
    foreach ($theme in $themes) {
        $shots += @{ Name = "craftools-screenshot-launcher-$theme.png"; View = "launcher"; Theme = $theme; Width = $Width; Height = $Height }
    }
    foreach ($tab in $tabs) {
        foreach ($theme in $themes) {
            $shots += @{
                Name   = "craftools-screenshot-settings-$tab-$theme.png"
                View   = "settings"
                Tab    = $tab
                Theme  = $theme
                Width  = $Width
                Height = $Height
            }
        }
    }
    foreach ($theme in $themes) {
        foreach ($content in @("markdown", "image", "text")) {
            $shots += @{
                Name    = "craftools-screenshot-preview-$content-$theme.png"
                View    = "preview"
                Content = $content
                Theme   = $theme
                Width   = 640
                Height  = 560
            }
        }
        foreach ($content in @("ocr", "qr")) {
            $shots += @{
                Name    = "craftools-screenshot-recognize-$content-$theme.png"
                View    = "recognize"
                Content = $content
                Theme   = $theme
                Width   = 660
                Height  = 580
            }
        }
    }
}

Write-Host "set: $Set, scale: ${scaleText}x, viewport: ${Width}x${Height}"
foreach ($shot in $shots) {
    $out = Join-Path $outDir $shot.Name
    if (Test-Path $out) {
        Remove-Item $out -Force
    }
    $renderArgs = @(
        "--render", $out,
        "--view", $shot.View,
        "--theme", $shot.Theme,
        "--width", $shot.Width,
        "--height", $shot.Height,
        "--scale", $scaleText
    )
    if ($shot.Tab) {
        $renderArgs += @("--tab", $shot.Tab)
    }
    if ($shot.Content) {
        $renderArgs += @("--content", $shot.Content)
    }
    & $exe @renderArgs
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path $out)) {
        throw "render failed: $($shot.Name)"
    }
    Write-Host "  $($shot.Name)"
}

if ($Set -eq "all") {
    # 保留官网历史文件名：settings-dark/light 即「搜索索引」页签。
    foreach ($theme in $themes) {
        $src = Join-Path $outDir "craftools-screenshot-settings-index-$theme.png"
        $dst = Join-Path $outDir "craftools-screenshot-settings-$theme.png"
        Copy-Item $src $dst -Force
    }
}

Write-Host "done: $outDir"
