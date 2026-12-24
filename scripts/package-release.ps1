param(
    [string]$OutDir = "Output",
    [switch]$Mirror
)
# 打包发布资产：Craftools-v<version>-win-x64.zip 与 SHA256SUMS.txt
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    $cargoToml = Get-Content (Join-Path $root "Cargo.toml") -Raw
    $m = [regex]::Match($cargoToml, 'version\s*=\s*"([^"]+)"')
    if (-not $m.Success) { throw "cannot read version from Cargo.toml" }
    $version = $m.Groups[1].Value

    & (Join-Path $PSScriptRoot "build.ps1") -Release -Mirror:$Mirror
    $dist = Join-Path $root "dist"
    $out = Join-Path $root $OutDir
    New-Item -ItemType Directory -Force -Path $out | Out-Null

    $zipName = "Craftools-v$version-win-x64.zip"
    $zipPath = Join-Path $out $zipName
    if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
    Compress-Archive -Path (Join-Path $dist "*") -DestinationPath $zipPath -Force

    $hash = (Get-FileHash $zipPath -Algorithm SHA256).Hash.ToLower()
    $sumsName = "SHA256SUMS.txt"
    $sumsPath = Join-Path $out $sumsName
    $existing = @()
    if (Test-Path $sumsPath) {
        $existing = Get-Content $sumsPath | Where-Object { $_ -notmatch [regex]::Escape($zipName) }
    }
    $lines = @($existing) + @("$hash  $zipName")
    Set-Content -Path $sumsPath -Value $lines -Encoding ASCII
    Write-Host "Packaged: $zipPath"
    Write-Host "SHA256:   $hash"
}
finally {
    Pop-Location
}
