param(
    [string]$OutDir = "Output",
    [switch]$SkipBuild,
    [switch]$Mirror,
    # 微软合作伙伴中心预占的包标识。未预占前为占位值，提交商店前用参数覆盖。
    [string]$IdentityName = "KrisLyu.Craftools",
    [string]$Publisher = "CN=D44F6A28-BCAA-40EF-93B9-FBAE1E05C929",
    [string]$PublisherDisplayName = "Kris Lyu",
    [string]$DisplayName = "Craftools",
    [string]$Description = "Windows native efficiency toolkit"
)
# 构建 Microsoft Store（MSIX）安装包：Craftools-v<version>-win-x64.msix。
# 说明：
#   * 包清单声明 windows.startupTask（TaskId=CraftoolsStartup，与 craftools-core
#     autostart.rs 的 MSIX_TASK_ID 一致），商店版开机自启只能走系统启动任务。
#   * Identity Name / Publisher 必须与合作伙伴中心预占一致，否则商店拒收；
#     本地侧载用 scripts/install-msix-local.ps1（自签名或开发者模式）。
#   * 商店上架由商店重新签名，本脚本不打签名。
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    if (-not $SkipBuild) {
        $mirrorArgs = @()
        if ($Mirror) {
            $mirrorArgs = @(
                '--config', "source.crates-io.replace-with='rsproxy-sparse'",
                '--config', "source.rsproxy-sparse.registry='sparse+https://rsproxy.cn/index/'"
            )
        }
        & cargo @mirrorArgs build --release -p craftools-app
        if ($LASTEXITCODE -ne 0) { throw "release build failed ($LASTEXITCODE)" }
    }
    $exe = Join-Path $root "target\release\Craftools.exe"
    if (-not (Test-Path -LiteralPath $exe)) { throw "Craftools.exe not found: $exe; build first or omit -SkipBuild" }

    $makeappx = $null
    $kits = @(
        (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots' -ErrorAction SilentlyContinue),
        (Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows Kits\Installed Roots' -ErrorAction SilentlyContinue)
    )
    foreach ($kit in $kits) {
        if (-not $kit -or -not $kit.KitsRoot10) { continue }
        $bin = Join-Path $kit.KitsRoot10 'bin'
        if (-not (Test-Path -LiteralPath $bin)) { continue }
        $makeappx = Get-ChildItem -LiteralPath $bin -Directory |
            Where-Object { $_.Name -match '^\d+\.\d+\.\d+(?:\.\d+)?\.\d+$' } |
            Sort-Object { [version]$_.Name } -Descending |
            ForEach-Object { Join-Path $_.FullName 'x64\MakeAppx.exe' } |
            Where-Object { Test-Path -LiteralPath $_ } |
            Select-Object -First 1
        if ($makeappx) { break }
    }
    if (-not $makeappx) {
        $found = Get-Command makeappx.exe -ErrorAction SilentlyContinue
        if ($found) { $makeappx = $found.Source }
    }
    if (-not $makeappx) { throw "MakeAppx.exe not found; please install the Windows SDK" }

    $cargoToml = Get-Content (Join-Path $root "Cargo.toml") -Raw
    $m = [regex]::Match($cargoToml, 'version\s*=\s*"([^"]+)"')
    if (-not $m.Success) { throw "cannot read version from Cargo.toml" }
    $version = $m.Groups[1].Value
    # MSIX 清单版本必须为四段，缺一段补 0。
    $parts = $version.Split('.')
    if ($parts.Count -eq 3) { $manifestVersion = "$version.0" }
    elseif ($parts.Count -eq 4) { $manifestVersion = $version }
    else { throw "unexpected version format: $version" }

    $stage = Join-Path $root "target\msix-stage"
    if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $stage | Out-Null
    Copy-Item $exe (Join-Path $stage "Craftools.exe") -Force
    Copy-Item (Join-Path $root "LICENSE") (Join-Path $stage "LICENSE") -Force

    $assets = Join-Path $stage "Assets"
    New-Item -ItemType Directory -Path $assets -Force | Out-Null
    $logoSrc = Join-Path $root "assets\icons\craftools-1024.png"
    if (-not (Test-Path -LiteralPath $logoSrc)) { throw "logo source not found: $logoSrc" }
    Add-Type -AssemblyName System.Drawing
    foreach ($spec in @(
        @{ Out = 'StoreLogo.png';         Size = 50 },
        @{ Out = 'Square150x150Logo.png'; Size = 150 },
        @{ Out = 'Square44x44Logo.png';   Size = 44 }
    )) {
        $image = [System.Drawing.Image]::FromFile($logoSrc)
        $bitmap = New-Object System.Drawing.Bitmap($spec.Size, $spec.Size)
        $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
        $graphics.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $graphics.DrawImage($image, 0, 0, $spec.Size, $spec.Size)
        $graphics.Dispose()
        $bitmap.Save((Join-Path $assets $spec.Out), [System.Drawing.Imaging.ImageFormat]::Png)
        $bitmap.Dispose()
        $image.Dispose()
    }

    $manifest = @"
<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
         xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
         xmlns:uap5="http://schemas.microsoft.com/appx/manifest/uap/windows10/5"
         xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
         IgnorableNamespaces="uap5">
  <Identity Name="$IdentityName" Publisher="$Publisher"
            Version="$manifestVersion" ProcessorArchitecture="x64" />
  <Properties>
    <DisplayName>$DisplayName</DisplayName>
    <PublisherDisplayName>$PublisherDisplayName</PublisherDisplayName>
    <Description>$Description</Description>
    <Logo>Assets\StoreLogo.png</Logo>
  </Properties>
  <Resources>
    <Resource Language="zh-CN" />
    <Resource Language="en-US" />
  </Resources>
  <Dependencies>
    <TargetDeviceFamily Name="Windows.Desktop" MinVersion="10.0.17763.0" MaxVersionTested="10.0.22621.0" />
  </Dependencies>
  <Capabilities>
    <rescap:Capability Name="runFullTrust" />
  </Capabilities>
  <Applications>
    <Application Id="Craftools" Executable="Craftools.exe" EntryPoint="Windows.FullTrustApplication">
      <uap:VisualElements DisplayName="$DisplayName" Description="$Description"
                          Square150x150Logo="Assets\Square150x150Logo.png"
                          Square44x44Logo="Assets\Square44x44Logo.png"
                          BackgroundColor="transparent">
        <uap:DefaultTile ShortName="$DisplayName" />
      </uap:VisualElements>
      <Extensions>
        <uap5:Extension Category="windows.startupTask" Executable="Craftools.exe"
                         EntryPoint="Windows.FullTrustApplication">
          <uap5:StartupTask TaskId="CraftoolsStartup" Enabled="false" DisplayName="$DisplayName" />
        </uap5:Extension>
      </Extensions>
    </Application>
  </Applications>
</Package>
"@
    $manifestPath = Join-Path $stage 'AppxManifest.xml'
    $manifest | Out-File -LiteralPath $manifestPath -Encoding utf8
    # 打包前先校验清单是合法 XML，避免把错误拖到 MakeAppx 阶段。
    [xml]$parsed = Get-Content -LiteralPath $manifestPath -Raw
    if (-not $parsed.Package.Identity.Name) { throw "manifest Identity missing" }

    $out = Join-Path $root $OutDir
    New-Item -ItemType Directory -Force -Path $out | Out-Null
    $msixName = "Craftools-v$version-win-x64.msix"
    $msixPath = Join-Path $out $msixName
    if (Test-Path -LiteralPath $msixPath) { Remove-Item -LiteralPath $msixPath -Force }
    & $makeappx pack /d $stage /p $msixPath /o
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $msixPath)) { throw "MakeAppx failed ($LASTEXITCODE)" }

    $hash = (Get-FileHash -LiteralPath $msixPath -Algorithm SHA256).Hash.ToLower()
    $sumsPath = Join-Path $out 'SHA256SUMS.txt'
    $existing = @()
    if (Test-Path -LiteralPath $sumsPath) {
        $existing = Get-Content -LiteralPath $sumsPath | Where-Object { $_ -notmatch [regex]::Escape($msixName) }
    }
    $lines = @($existing) + @("$hash  $msixName")
    Set-Content -LiteralPath $sumsPath -Value $lines -Encoding ASCII

    $item = Get-Item -LiteralPath $msixPath
    Write-Host ("MSIX:   {0} ({1:N1} MB)" -f $item.FullName, ($item.Length / 1MB))
    Write-Host "SHA256: $hash"
    Write-Host "Identity: $IdentityName  Publisher: $Publisher"
}
finally {
    Pop-Location
}
