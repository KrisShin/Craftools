# Regenerate Craftools website images from the app's off-screen renderer.
# Usage (from repo root):
#   pwsh -NoProfile -File tools/make_site_images/scripts/make_site_images.ps1
#   pwsh -NoProfile -File tools/make_site_images/scripts/make_site_images.ps1 -Build
#   pwsh -NoProfile -File tools/make_site_images/scripts/make_site_images.ps1 -Scale 2 -Width 1100 -Height 720
[CmdletBinding()]
param(
    [switch]$Build,
    [double]$Scale = 1.5,
    [int]$Width = 1100,
    [int]$Height = 720,
    [string]$OutDir = "site_images"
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

$shots = @(
    @{ Name = "craftools-screenshot-launcher-dark.png"; View = "launcher"; Theme = "dark" },
    @{ Name = "craftools-screenshot-launcher-light.png"; View = "launcher"; Theme = "light" },
    @{ Name = "craftools-screenshot-settings-dark.png"; View = "settings"; Theme = "dark" },
    @{ Name = "craftools-screenshot-settings-light.png"; View = "settings"; Theme = "light" }
)

Write-Host "scale: ${scaleText}x, viewport: ${Width}x${Height}"
foreach ($shot in $shots) {
    $out = Join-Path $outDir $shot.Name
    if (Test-Path $out) {
        Remove-Item $out -Force
    }
    & $exe --render $out --view $shot.View --theme $shot.Theme `
        --width $Width --height $Height --scale $scaleText
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path $out)) {
        throw "render failed: $($shot.Name)"
    }
    Write-Host "  $($shot.Name)"
}

Write-Host "done: $outDir"
