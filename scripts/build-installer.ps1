param(
    [string]$OutDir = "Output",
    [ValidateSet("x64", "arm64")]
    [string]$Arch = "x64",
    [string]$ExeSource = "",
    [switch]$SkipBuild,
    [switch]$Mirror
)
# 构建 Release 产物并用 NSIS 生成单用户安装包 exe。
# x64 默认读取 dist\Craftools.exe；arm64 仅作 CI 尝试，需 -SkipBuild 并传入 -ExeSource。
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    if (-not $SkipBuild) {
        if ($Arch -ne "x64") {
            throw "-SkipBuild is required for $Arch; pass a prebuilt -ExeSource"
        }
        & (Join-Path $PSScriptRoot "build.ps1") -Release -Mirror:$Mirror
        if ($LASTEXITCODE -ne 0) { throw "release build failed ($LASTEXITCODE)" }
    }
    if (-not $ExeSource) {
        $ExeSource = Join-Path $root "dist\Craftools.exe"
    } elseif (-not [System.IO.Path]::IsPathRooted($ExeSource)) {
        $ExeSource = Join-Path $root $ExeSource
    }
    if (-not (Test-Path -LiteralPath $ExeSource)) { throw "source exe not found: $ExeSource" }
    $ExeSource = [System.IO.Path]::GetFullPath($ExeSource)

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

    $out = Join-Path $root $OutDir
    New-Item -ItemType Directory -Force -Path $out | Out-Null
    $exe = Join-Path $out "Craftools-v$version-win-$Arch-setup.exe"
    $nsisLog = & $makensisPath `
        "/DVERSION=$version" `
        "/DARCH=$Arch" `
        "/DEXE_SOURCE=$ExeSource" `
        "/DOUT_DIR=$out" `
        (Join-Path $PSScriptRoot "installer.nsi") 2>&1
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

    $hash = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLower()
    $sumsName = if ($Arch -eq "x64") { "SHA256SUMS.txt" } else { "SHA256SUMS-$Arch.txt" }
    $sumsPath = Join-Path $out $sumsName
    $existing = @()
    if (Test-Path -LiteralPath $sumsPath) {
        $existing = Get-Content -LiteralPath $sumsPath | Where-Object { $_ -notmatch [regex]::Escape((Split-Path $exe -Leaf)) }
    }
    Set-Content -LiteralPath $sumsPath -Value (@($existing) + @("$hash  $(Split-Path $exe -Leaf)")) -Encoding ASCII

    Write-Host "Installer: $exe"
    Write-Host "SHA256:    $hash"
}
finally {
    Pop-Location
}
