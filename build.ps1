param(
    [switch]$SkipTests,
    [switch]$SkipMsi,
    [switch]$SkipMsix,
    [switch]$Install,
    [switch]$Mirror,
    [string]$OutDir = "Output"
)
# Craftools 根目录一键打包脚本（默认生成 x64 的 MSI + MSIX + ZIP + NSIS EXE 四种产物）：
#   1. 运行工作区测试（可 -SkipTests 跳过）
#   2. 清空输出目录，构建 Release 并生成发布 zip + SHA256SUMS.txt
#   3. 生成 NSIS 单用户安装包 Craftools-v<version>-win-x64-setup.exe
#   4. 生成 MSI 单用户安装包 Craftools-v<version>-win-x64.msi（需 WiX 7，可 -SkipMsi 跳过）
#   5. 生成 MSIX 商店/侧载包 Craftools-v<version>-win-x64.msix（需 Windows SDK MakeAppx，可 -SkipMsix 跳过）
#   6. 指定 -Install 时静默安装 NSIS 安装包并启动
# ARM64 不在本机默认打包范围；由 GitHub Actions 尽力尝试，见 .github/workflows/release.yml。
# 用法：pwsh -NoProfile -File .\build.ps1 [-SkipTests] [-SkipMsi] [-SkipMsix] [-Install] [-Mirror]
$ErrorActionPreference = "Stop"
$root = $PSScriptRoot
Push-Location $root
try {
    $scripts = Join-Path $root "scripts"
    if (-not $SkipTests) {
        & (Join-Path $scripts "test.ps1") -Mirror:$Mirror
        if ($LASTEXITCODE -ne 0) { throw "tests failed ($LASTEXITCODE)" }
    }

    $artifactDir = [System.IO.Path]::GetFullPath((Join-Path $root $OutDir))
    $rootFull = [System.IO.Path]::GetFullPath($root).TrimEnd('\', '/')
    $artifactTrimmed = $artifactDir.TrimEnd('\', '/')
    $sep = [System.IO.Path]::DirectorySeparatorChar
    if (
        $artifactTrimmed -ieq $rootFull -or
        $rootFull.StartsWith($artifactTrimmed + $sep, [System.StringComparison]::OrdinalIgnoreCase)
    ) {
        throw "refuse to clear unsafe OutDir: $artifactDir"
    }
    # 每次打包前清空输出目录，避免旧版本产物混入本次结果。
    if (Test-Path -LiteralPath $artifactDir) {
        Remove-Item -LiteralPath $artifactDir -Recurse -Force
    }
    New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null

    & (Join-Path $scripts "package-release.ps1") -OutDir $OutDir -Mirror:$Mirror
    if ($LASTEXITCODE -ne 0) { throw "package-release failed ($LASTEXITCODE)" }

    & (Join-Path $scripts "build-installer.ps1") -OutDir $OutDir -SkipBuild
    if ($LASTEXITCODE -ne 0) { throw "build-installer failed ($LASTEXITCODE)" }

    if (-not $SkipMsi) {
        & (Join-Path $scripts "build-msi.ps1") -OutDir $OutDir -SkipBuild
        if ($LASTEXITCODE -ne 0) { throw "build-msi failed ($LASTEXITCODE)" }
    }

    if (-not $SkipMsix) {
        & (Join-Path $scripts "build-msix.ps1") -OutDir $OutDir -SkipBuild
        if ($LASTEXITCODE -ne 0) { throw "build-msix failed ($LASTEXITCODE)" }
    }

    $cargoToml = Get-Content (Join-Path $root "Cargo.toml") -Raw
    $m = [regex]::Match($cargoToml, 'version\s*=\s*"([^"]+)"')
    if (-not $m.Success) { throw "cannot read version from Cargo.toml" }
    $version = $m.Groups[1].Value
    $zip = Join-Path $artifactDir "Craftools-v$version-win-x64.zip"
    $installer = Join-Path $artifactDir "Craftools-v$version-win-x64-setup.exe"
    $msi = Join-Path $artifactDir "Craftools-v$version-win-x64.msi"
    $msix = Join-Path $artifactDir "Craftools-v$version-win-x64.msix"
    $expected = @($zip, $installer)
    if (-not $SkipMsi) { $expected += $msi }
    if (-not $SkipMsix) { $expected += $msix }
    foreach ($path in $expected) {
        if (-not (Test-Path -LiteralPath $path)) { throw "package not found: $path" }
    }

    Write-Host ""
    Write-Host "打包完成（v$version）："
    Write-Host "  发布目录: $artifactDir"
    foreach ($path in $expected) {
        $item = Get-Item -LiteralPath $path
        $hash = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLower()
        Write-Host ("  {0} ({1:N1} MB)  SHA256: {2}" -f $item.Name, ($item.Length / 1MB), $hash)
    }

    if ($Install) {
        Write-Host "静默安装: $installer"
        # 用 .NET Process 只等待安装器本身退出；PowerShell Start-Process -Wait 会连带等待
        # 安装完成后自动启动的 Craftools 子进程，导致脚本一直不返回。
        $proc = [System.Diagnostics.Process]::Start($installer, "/S")
        $proc.WaitForExit()
        if ($proc.ExitCode -ne 0) { throw "installer failed ($($proc.ExitCode))" }
        Write-Host "安装完成，安装程序已自动启动 Craftools。"
    }
}
finally {
    Pop-Location
}
