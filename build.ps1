param(
    [switch]$SkipTests,
    [switch]$SkipMsi,
    [switch]$Install,
    [switch]$Mirror,
    [string]$OutDir = "Output"
)
# Craftools 根目录一键打包脚本：
#   1. 运行工作区测试（可 -SkipTests 跳过）
#   2. 构建 Release 并生成发布 zip + SHA256SUMS.txt
#   3. 生成 NSIS 单用户安装包 Craftools-v<version>-win-x64-setup.exe
#   4. 生成 MSI 单用户安装包 Craftools-v<version>-win-x64.msi（需 WiX 7，可 -SkipMsi 跳过）
#   5. 指定 -Install 时静默安装 NSIS 安装包并启动
# 用法：pwsh -NoProfile -File .\build.ps1 [-SkipTests] [-SkipMsi] [-Install] [-Mirror]
$ErrorActionPreference = "Stop"
$root = $PSScriptRoot
Push-Location $root
try {
    $scripts = Join-Path $root "scripts"
    if (-not $SkipTests) {
        & (Join-Path $scripts "test.ps1") -Mirror:$Mirror
        if ($LASTEXITCODE -ne 0) { throw "tests failed ($LASTEXITCODE)" }
    }

    & (Join-Path $scripts "package-release.ps1") -OutDir $OutDir -Mirror:$Mirror
    if ($LASTEXITCODE -ne 0) { throw "package-release failed ($LASTEXITCODE)" }

    & (Join-Path $scripts "build-installer.ps1") -OutDir $OutDir -SkipBuild
    if ($LASTEXITCODE -ne 0) { throw "build-installer failed ($LASTEXITCODE)" }

    if (-not $SkipMsi) {
        & (Join-Path $scripts "build-msi.ps1") -OutDir $OutDir -SkipBuild
        if ($LASTEXITCODE -ne 0) { throw "build-msi failed ($LASTEXITCODE)" }
    }

    $cargoToml = Get-Content (Join-Path $root "Cargo.toml") -Raw
    $m = [regex]::Match($cargoToml, 'version\s*=\s*"([^"]+)"')
    if (-not $m.Success) { throw "cannot read version from Cargo.toml" }
    $version = $m.Groups[1].Value
    $installer = Join-Path $root (Join-Path $OutDir "Craftools-v$version-win-x64-setup.exe")
    if (-not (Test-Path $installer)) { throw "installer not found: $installer" }
    $msi = Join-Path $root (Join-Path $OutDir "Craftools-v$version-win-x64.msi")
    if (-not $SkipMsi -and -not (Test-Path $msi)) { throw "msi not found: $msi" }

    Write-Host ""
    Write-Host "打包完成（v$version）："
    Write-Host "  安装包: $installer"
    Write-Host "  SHA256: $((Get-FileHash $installer -Algorithm SHA256).Hash.ToLower())"
    if (-not $SkipMsi) {
        Write-Host "  MSI 包: $msi"
        Write-Host "  MSI SHA256: $((Get-FileHash $msi -Algorithm SHA256).Hash.ToLower())"
    }
    Write-Host "  发布目录: $(Join-Path $root $OutDir)"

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
