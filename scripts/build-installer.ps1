param(
    [string]$OutDir = "Output",
    [switch]$SkipBuild,
    [switch]$Mirror
)
# 构建 Release 产物并用 NSIS 生成单用户安装包 exe。
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    if (-not $SkipBuild) {
        & (Join-Path $PSScriptRoot "build.ps1") -Release -Mirror:$Mirror
        if ($LASTEXITCODE -ne 0) { throw "release build failed ($LASTEXITCODE)" }
    }
    $makensisPath = (Get-Command makensis -ErrorAction SilentlyContinue).Source
    if (-not $makensisPath) {
        foreach ($p in @('C:\Program Files (x86)\NSIS\makensis.exe', 'C:\Program Files\NSIS\makensis.exe')) {
            if (Test-Path $p) { $makensisPath = $p; break }
        }
    }
    if (-not $makensisPath) { throw "makensis.exe not found; please install NSIS 3+" }

    $cargoToml = Get-Content (Join-Path $root "Cargo.toml") -Raw
    $m = [regex]::Match($cargoToml, 'version\s*=\s*"([^"]+)"')
    if (-not $m.Success) { throw "cannot read version from Cargo.toml" }
    $version = $m.Groups[1].Value

    New-Item -ItemType Directory -Force -Path (Join-Path $root $OutDir) | Out-Null
    $exe = Join-Path $root "$OutDir\Craftools-v$version-win-x64-setup.exe"
    $nsisLog = & $makensisPath "/DVERSION=$version" (Join-Path $PSScriptRoot "installer.nsi") 2>&1
    if ($LASTEXITCODE -ne 0) {
        $nsisLog | Write-Host
        throw "makensis failed ($LASTEXITCODE)"
    }
    # 防护：卸载段必须编译进卸载器，否则会被当作安装段执行并删掉刚装的文件。
    $uninstallLine = $nsisLog | Where-Object { "$_" -match '^Uninstall:' } | Select-Object -First 1
    if (-not "$uninstallLine" -or "$uninstallLine" -notmatch '1 section') {
        $nsisLog | Write-Host
        throw "uninstall section was not compiled into the uninstaller"
    }
    Write-Host "Installer: $exe"
    Write-Host "SHA256:    $((Get-FileHash $exe -Algorithm SHA256).Hash.ToLower())"
}
finally {
    Pop-Location
}
