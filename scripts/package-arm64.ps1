param(
    [string]$OutDir = "Output",
    [string]$ExePath = "",
    [switch]$SkipBuild
)
# 尽力而为的 Windows ARM64 打包（CI 使用）：
#   * 只接受真实的 ARM64 PE（Machine=0xAA64），避免把 x64 exe 误装进 arm64 安装包。
#   * ZIP / NSIS / MSI / MSIX 各自独立尝试；任一格式失败只记录到 ARM64-REPORT.txt，
#     不中断其他格式，也不让脚本以非零退出码结束——ARM64 是附加产物，不能阻塞 x64 发布。
#   * 默认读取 target\aarch64-pc-windows-msvc\release\Craftools.exe；
#     未传 -SkipBuild 时先尝试 cargo 交叉编译，失败同样只记入报告并返回 0。
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    $cargoToml = Get-Content (Join-Path $root "Cargo.toml") -Raw
    $m = [regex]::Match($cargoToml, 'version\s*=\s*"([^"]+)"')
    if (-not $m.Success) { throw "cannot read version from Cargo.toml" }
    $version = $m.Groups[1].Value

    $out = Join-Path $root $OutDir
    New-Item -ItemType Directory -Force -Path $out | Out-Null
    $report = New-Object System.Collections.Generic.List[string]
    $report.Add("Craftools ARM64 best-effort packaging report")
    $report.Add("Version: $version")
    $report.Add("Time (UTC): $([DateTime]::UtcNow.ToString('yyyy-MM-dd HH:mm:ss'))")

    if (-not $ExePath) {
        $ExePath = Join-Path $root "target\aarch64-pc-windows-msvc\release\Craftools.exe"
    } elseif (-not [System.IO.Path]::IsPathRooted($ExePath)) {
        $ExePath = Join-Path $root $ExePath
    }
    $ExePath = [System.IO.Path]::GetFullPath($ExePath)

    if (-not (Test-Path -LiteralPath $ExePath) -and -not $SkipBuild) {
        $mirrorArgs = @()
        if ($env:CRAFTOOLS_CARGO_MIRROR -eq '1') {
            $mirrorArgs = @(
                '--config', "source.crates-io.replace-with='rsproxy-sparse'",
                '--config', "source.rsproxy-sparse.registry='sparse+https://rsproxy.cn/index/'"
            )
        }
        & rustup target add aarch64-pc-windows-msvc 2>&1 | ForEach-Object { Write-Host $_ }
        if ($LASTEXITCODE -eq 0) {
            & cargo @mirrorArgs build --release --locked --target aarch64-pc-windows-msvc -p craftools-app 2>&1 |
                ForEach-Object { Write-Host $_ }
            if ($LASTEXITCODE -ne 0) {
                $report.Add("BUILD: cargo build --target aarch64-pc-windows-msvc failed ($LASTEXITCODE); ARM64 packages skipped")
            }
        } else {
            $report.Add("BUILD: rustup target add aarch64-pc-windows-msvc failed ($LASTEXITCODE); ARM64 packages skipped")
        }
    }

    $exeOk = $false
    if (-not (Test-Path -LiteralPath $ExePath)) {
        $report.Add("EXE: ARM64 Craftools.exe not found at $ExePath; ARM64 packages skipped")
    } else {
        try {
            $fs = [System.IO.File]::OpenRead($ExePath)
            try {
                $reader = New-Object System.IO.BinaryReader($fs)
                $fs.Position = 0x3C
                $peOffset = $reader.ReadInt32()
                $fs.Position = $peOffset + 4
                $machine = $reader.ReadUInt16()
            } finally { $fs.Dispose() }
            if ($machine -ne 0xAA64) {
                $report.Add(("EXE: architecture check failed (Machine=0x{0:X4}, expected 0xAA64); ARM64 packages skipped" -f $machine))
            } else {
                $exeOk = $true
                $report.Add("EXE: OK ($ExePath)")
            }
        } catch {
            $report.Add("EXE: failed to inspect PE header: $($_.Exception.Message)")
        }
    }

    $zipName = "Craftools-v$version-win-arm64.zip"
    $setupName = "Craftools-v$version-win-arm64-setup.exe"
    $msiName = "Craftools-v$version-win-arm64.msi"
    $msixName = "Craftools-v$version-win-arm64.msix"

    if ($exeOk) {
        # ZIP
        try {
            $dist = Join-Path $root "target\release-arm64-dist"
            if (Test-Path -LiteralPath $dist) { Remove-Item -LiteralPath $dist -Recurse -Force }
            New-Item -ItemType Directory -Force -Path $dist | Out-Null
            Copy-Item -LiteralPath $ExePath -Destination (Join-Path $dist "Craftools.exe") -Force
            foreach ($doc in @("LICENSE", "README.md")) {
                $src = Join-Path $root $doc
                if (Test-Path -LiteralPath $src) { Copy-Item -LiteralPath $src -Destination (Join-Path $dist $doc) -Force }
            }
            $zipPath = Join-Path $out $zipName
            if (Test-Path -LiteralPath $zipPath) { Remove-Item -LiteralPath $zipPath -Force }
            Compress-Archive -Path @(
                (Join-Path $dist "Craftools.exe"),
                (Join-Path $dist "LICENSE"),
                (Join-Path $dist "README.md")
            ) -DestinationPath $zipPath -Force
            if (-not (Test-Path -LiteralPath $zipPath)) { throw "zip output missing" }
            $report.Add("ZIP: OK ($zipName)")
        } catch {
            $report.Add("ZIP: FAILED ($($_.Exception.Message))")
        }

        # NSIS
        try {
            $global:LASTEXITCODE = 0
            & (Join-Path $PSScriptRoot "build-installer.ps1") -OutDir $OutDir -Arch arm64 -ExeSource $ExePath -SkipBuild | ForEach-Object { Write-Host $_ }
            if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath (Join-Path $out $setupName))) {
                throw "build-installer failed (exit $LASTEXITCODE)"
            }
            $report.Add("NSIS: OK ($setupName)")
        } catch {
            $report.Add("NSIS: FAILED ($($_.Exception.Message))")
        }

        # MSI
        try {
            $global:LASTEXITCODE = 0
            & (Join-Path $PSScriptRoot "build-msi.ps1") -OutDir $OutDir -Arch arm64 -ExePath $ExePath -SkipBuild | ForEach-Object { Write-Host $_ }
            if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath (Join-Path $out $msiName))) {
                throw "build-msi failed (exit $LASTEXITCODE)"
            }
            $report.Add("MSI: OK ($msiName)")
        } catch {
            $report.Add("MSI: FAILED ($($_.Exception.Message))")
        }

        # MSIX
        try {
            $msixParams = @{ OutDir = $OutDir; Arch = "arm64"; ExePath = $ExePath; SkipBuild = $true }
            if ($env:CRAFTOOLS_MSIX_IDENTITY) { $msixParams.IdentityName = $env:CRAFTOOLS_MSIX_IDENTITY }
            if ($env:CRAFTOOLS_MSIX_PUBLISHER) { $msixParams.Publisher = $env:CRAFTOOLS_MSIX_PUBLISHER }
            if ($env:CRAFTOOLS_MSIX_PUBLISHER_DISPLAY_NAME) { $msixParams.PublisherDisplayName = $env:CRAFTOOLS_MSIX_PUBLISHER_DISPLAY_NAME }
            $global:LASTEXITCODE = 0
            & (Join-Path $PSScriptRoot "build-msix.ps1") @msixParams | ForEach-Object { Write-Host $_ }
            if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath (Join-Path $out $msixName))) {
                throw "build-msix failed (exit $LASTEXITCODE)"
            }
            $report.Add("MSIX: OK ($msixName)")
        } catch {
            $report.Add("MSIX: FAILED ($($_.Exception.Message))")
        }
    }

    # 校验和只覆盖实际生成的 ARM64 文件；即便一个都没生成也写出报告和空校验和，便于 CI 统一上传。
    $sumsPath = Join-Path $out "SHA256SUMS-arm64.txt"
    $sumLines = @()
    foreach ($name in @($zipName, $setupName, $msiName, $msixName)) {
        $path = Join-Path $out $name
        if (Test-Path -LiteralPath $path) {
            $hash = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLower()
            $sumLines += "$hash  $name"
        }
    }
    Set-Content -LiteralPath $sumsPath -Value $sumLines -Encoding ASCII
    $report.Add("Assets generated: $($sumLines.Count) / 4")
    $reportPath = Join-Path $out "ARM64-REPORT.txt"
    Set-Content -LiteralPath $reportPath -Value $report -Encoding UTF8

    Write-Host ""
    $report | ForEach-Object { Write-Host "ARM64: $_" }
    Write-Host "ARM64 report: $reportPath"
    exit 0
}
catch {
    # 任何意外异常都降级为报告，不让 ARM64 尝试影响 x64 发布链路。
    try {
        $out = Join-Path $root $OutDir
        New-Item -ItemType Directory -Force -Path $out | Out-Null
        Set-Content -LiteralPath (Join-Path $out "ARM64-REPORT.txt") -Encoding UTF8 -Value @(
            "Craftools ARM64 best-effort packaging report",
            "ERROR: $($_.Exception.Message)",
            "ARM64 packages skipped"
        )
        Write-Host "ARM64: ERROR: $($_.Exception.Message) (ignored)"
    } catch { }
    exit 0
}
finally {
    Pop-Location
}
