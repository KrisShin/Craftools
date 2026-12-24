param(
    [switch]$Release,
    [string]$OutDir = "dist",
    [switch]$Mirror
)
# Build Craftools and copy the exe and docs into the output directory.
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    # Optional per-command rsproxy mirror (nothing is written to cargo config files).
    $mirrorArgs = @()
    if ($Mirror) {
        $mirrorArgs = @(
            '--config', "source.crates-io.replace-with='rsproxy-sparse'",
            '--config', "source.rsproxy-sparse.registry='sparse+https://rsproxy.cn/index/'"
        )
    }
    if ($Release) {
        & cargo @mirrorArgs build --release -p craftools-app
        $prof = "release"
    } else {
        & cargo @mirrorArgs build -p craftools-app
        $prof = "debug"
    }
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
    $exe = Join-Path $root "target\$prof\Craftools.exe"
    $out = Join-Path $root $OutDir
    New-Item -ItemType Directory -Force -Path $out | Out-Null
    Copy-Item $exe (Join-Path $out "Craftools.exe") -Force
    Copy-Item (Join-Path $root "LICENSE") (Join-Path $out "LICENSE") -Force
    Copy-Item (Join-Path $root "README.md") (Join-Path $out "README.md") -Force
    $size = [math]::Round((Get-Item $exe).Length / 1MB, 2)
    Write-Host "Built: $exe ($size MB) -> copied to $out"
}
finally {
    Pop-Location
}
