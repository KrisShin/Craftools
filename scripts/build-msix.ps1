param(
    [string]$OutDir = "Output",
    [ValidateSet("x64", "arm64")]
    [string]$Arch = "x64",
    [string]$ExePath = "",
    [switch]$SkipBuild,
    [switch]$Mirror,
    # MSIX 默认把内置组件包（ONNX Runtime + PP-OCRv6 + MI-GAN）打包进 Packs\ 目录，
    # 运行期由应用只读加载，不再联网下载可执行 DLL。仅用于本地调试/特殊构建时可跳过。
    [switch]$SkipRuntime,
    # 可选：直接从已解压的组件包目录复制（例如 %LOCALAPPDATA%\Craftools\packs）；
    # 不传时从魔搭社区下载到缓存目录并按内嵌 SHA-256 校验后解压。
    [string]$PacksDir = "",
    [string]$PacksCacheDir = "",
    # 微软合作伙伴中心预占的包标识（Store ID 9PLV1LQT52HN，PFN KrisLyu.Craftools_d4vhe0bzxpxjg）；
    # 默认值与预占一致，如未来重新预占可用参数或 CI Variables 覆盖。
    [string]$IdentityName = "KrisLyu.Craftools",
    [string]$Publisher = "CN=D44F6A28-BCAA-40EF-93B9-FBAE1E05C929",
    [string]$PublisherDisplayName = "Kris Lyu",
    [string]$DisplayName = "Craftools",
    [string]$Description = "Windows native efficiency toolkit"
)
# 构建 Microsoft Store（MSIX）安装包：Craftools-v<version>-win-<arch>.msix。
# x64 默认读取 target\release\Craftools.exe，并把运行时组件包打进 Packs/（-SkipRuntime 可跳过）；
# arm64 需 -SkipBuild 并传入 -ExePath，同样内置运行时组件包：模型来自魔搭组件包，ONNX Runtime
# 改用官方 ARM64 二进制（魔搭 onnxruntime-cpu 包仅含 x64 DLL，ARM64 进程无法加载）。
# 说明：
#   * 包清单声明 windows.startupTask（TaskId=CraftoolsStartup，与 craftools-core
#     autostart.rs 的 MSIX_TASK_ID 一致），商店版开机自启只能走系统启动任务。
#   * Identity Name / Publisher 必须与合作伙伴中心预占一致，否则商店拒收；
#     本地侧载用 scripts/install-msix-local.ps1（自签名或开发者模式）。
#   * 商店上架由商店重新签名，本脚本不打签名。
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot

# 与 crates/craftools-packs/src/lib.rs 的 PackManager::builtin_manifest 保持一致（id/version/sha256/url）。
$script:RuntimePacks = @(
    @{
        Id = "onnxruntime-cpu"; Version = "1.20.1"
        Sha256 = "8e99cc8d1f4be7e8ae9492df370c85cf22688cc872df73edc77ef52ff57342b0"
        Url = "https://modelscope.cn/models/KrisShin/Craftools-Packs/resolve/master/onnxruntime-cpu-1.20.1.zip"
        Files = @("onnxruntime.dll")
        # 魔搭组件包仅含 x64 DLL；ARM64 包改用 NuGet 官方 Microsoft.ML.OnnxRuntime 1.20.1 的
        # win-arm64 原生二进制，按同样的 Packs/onnxruntime-cpu/<version>/ 结构摊平并附许可证。
        Arm64 = @{
            Sha256 = "9c32108e9a1c78b090a95c2a219f244dd5f067d4caf68fb0f967103f3f20839c"
            Url = "https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime/1.20.1/microsoft.ml.onnxruntime.1.20.1.nupkg"
            Entries = @{
                "runtimes/win-arm64/native/onnxruntime.dll" = "onnxruntime.dll"
                "runtimes/win-arm64/native/onnxruntime_providers_shared.dll" = "onnxruntime_providers_shared.dll"
                "LICENSE" = "LICENSE"
                "ThirdPartyNotices.txt" = "ThirdPartyNotices.txt"
            }
        }
    },
    @{
        Id = "ppocr-mobile"; Version = "6.0.0"
        Sha256 = "03f2b2ad1dff36eaa8656967d60ce11421d31e42cfc0f90f07bedae01051b356"
        Url = "https://modelscope.cn/models/KrisShin/Craftools-Packs/resolve/master/ppocr-mobile-6.0.0.zip"
        Files = @("PP-OCRv6_det_small.onnx", "PP-OCRv6_rec_small.onnx")
    },
    @{
        Id = "mi-gan-inpaint"; Version = "1.0.0"
        Sha256 = "f87e4934248e057277a4a548586de6808eaa0101e7b7e3032565b3272879dc86"
        Url = "https://modelscope.cn/models/KrisShin/Craftools-Packs/resolve/master/mi-gan-inpaint-1.0.0.zip"
        Files = @("migan_pipeline_v2.onnx")
    }
)

function Resolve-PackArchive {
    param([hashtable]$Pack, [string]$Url, [string]$Sha256, [string]$CacheName, [string]$CacheDir)
    $cachePath = Join-Path $CacheDir $CacheName
    if (Test-Path -LiteralPath $cachePath) {
        $cachedHash = (Get-FileHash -LiteralPath $cachePath -Algorithm SHA256).Hash.ToLower()
        if ($cachedHash -eq $Sha256.ToLower()) { return $cachePath }
        Remove-Item -LiteralPath $cachePath -Force
    }
    New-Item -ItemType Directory -Force -Path $CacheDir | Out-Null
    $tmp = "$cachePath.download"
    if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Force }
    Write-Host "Downloading component pack $($Pack.Id) $($Pack.Version) ..."
    $curl = if (Get-Command curl.exe -ErrorAction SilentlyContinue) { "curl.exe" } else { "curl" }
    & $curl -sS -L --fail --connect-timeout 20 --max-time 600 --retry 2 --retry-delay 2 -o $tmp $Url
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $tmp)) {
        if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Force }
        throw "failed to download component pack $($Pack.Id): $Url (curl exit $LASTEXITCODE)"
    }
    $hash = (Get-FileHash -LiteralPath $tmp -Algorithm SHA256).Hash.ToLower()
    if ($hash -ne $Sha256.ToLower()) {
        Remove-Item -LiteralPath $tmp -Force
        throw "SHA-256 mismatch for component pack $($Pack.Id): expected $Sha256, got $hash"
    }
    Move-Item -LiteralPath $tmp -Destination $cachePath -Force
    return $cachePath
}

# 从压缩包中只取出映射指定的条目并按目标名摊平到组件包目录（ARM64 ONNX Runtime 走 NuGet 包）。
function Extract-PackEntries {
    param([string]$Archive, [hashtable]$Entries, [string]$Dest)
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    New-Item -ItemType Directory -Force -Path $Dest | Out-Null
    $zip = [System.IO.Compression.ZipFile]::OpenRead($Archive)
    try {
        foreach ($entryPath in $Entries.Keys) {
            $entry = $zip.GetEntry($entryPath)
            if (-not $entry) { throw "archive $Archive is missing required entry: $entryPath" }
            $outPath = Join-Path $Dest $Entries[$entryPath]
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $outPath, $true)
        }
    }
    finally { $zip.Dispose() }
}

# 读取 PE 头的 Machine 字段（0x8664 = x64，0xAA64 = ARM64），防止错误架构的 DLL 被打进包。
function Get-PeMachine {
    param([string]$Path)
    $stream = [System.IO.File]::OpenRead($Path)
    try {
        $reader = New-Object System.IO.BinaryReader($stream)
        $stream.Position = 0x3c
        $peOffset = $reader.ReadInt32()
        $stream.Position = $peOffset + 4
        return $reader.ReadUInt16()
    }
    finally { $stream.Dispose() }
}

function Get-PackSource {
    param([hashtable]$Pack, [string]$Arch)
    if ($Arch -eq "arm64" -and $Pack.ContainsKey("Arm64")) { return $Pack.Arm64 }
    return $Pack
}
Push-Location $root
try {
    if (-not $SkipBuild) {
        if ($Arch -ne "x64") {
            throw "-SkipBuild is required for $Arch; pass a prebuilt -ExePath"
        }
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
    if (-not $ExePath) {
        $ExePath = Join-Path $root "target\release\Craftools.exe"
    } elseif (-not [System.IO.Path]::IsPathRooted($ExePath)) {
        $ExePath = Join-Path $root $ExePath
    }
    if (-not (Test-Path -LiteralPath $ExePath)) { throw "Craftools.exe not found: $ExePath; build first or omit -SkipBuild" }
    $exe = [System.IO.Path]::GetFullPath($ExePath)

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

    $stageName = if ($Arch -eq "x64") { "msix-stage" } else { "msix-stage-$Arch" }
    $stage = Join-Path $root "target\$stageName"
    if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $stage | Out-Null
    Copy-Item $exe (Join-Path $stage "Craftools.exe") -Force
    Copy-Item (Join-Path $root "LICENSE") (Join-Path $stage "LICENSE") -Force

    # MSIX 内置运行时组件包（Packs/<id>/<version>/...），运行期由 craftools-packs 以只读方式发现。
    $bundleRuntime = -not $SkipRuntime
    if ($SkipRuntime) {
        Write-Host "Runtime packs: skipped (-SkipRuntime)"
    } elseif ($bundleRuntime) {
        $packsStage = Join-Path $stage "Packs"
        $localPacks = $null
        $cacheDir = $null
        if ($PacksDir) {
            $localPacks = if ([System.IO.Path]::IsPathRooted($PacksDir)) { $PacksDir } else { Join-Path $root $PacksDir }
            if (-not (Test-Path -LiteralPath $localPacks)) { throw "PacksDir not found: $localPacks" }
        } else {
            $cacheDir = if ($PacksCacheDir) {
                if ([System.IO.Path]::IsPathRooted($PacksCacheDir)) { $PacksCacheDir } else { Join-Path $root $PacksCacheDir }
            } else {
                Join-Path $root "target\packs-cache"
            }
        }
        foreach ($pack in $script:RuntimePacks) {
            $dest = Join-Path $packsStage "$($pack.Id)\$($pack.Version)"
            if ($localPacks) {
                $src = Join-Path $localPacks "$($pack.Id)\$($pack.Version)"
                if (-not (Test-Path -LiteralPath $src -PathType Container)) { throw "component pack directory not found: $src" }
                New-Item -ItemType Directory -Force -Path $dest | Out-Null
                Copy-Item -Path (Join-Path $src "*") -Destination $dest -Recurse -Force
            } else {
                $source = Get-PackSource -Pack $pack -Arch $Arch
                $isArm64Override = ($Arch -eq "arm64") -and $pack.ContainsKey("Arm64")
                $cacheName = if ($isArm64Override) { "$($pack.Id)-$($pack.Version)-arm64.nupkg" } else { "$($pack.Id)-$($pack.Version).zip" }
                $archive = Resolve-PackArchive -Pack $pack -Url $source.Url -Sha256 $source.Sha256 -CacheName $cacheName -CacheDir $cacheDir
                if ($isArm64Override) {
                    Extract-PackEntries -Archive $archive -Entries $source.Entries -Dest $dest
                } else {
                    Expand-Archive -LiteralPath $archive -DestinationPath $dest -Force
                }
            }
            foreach ($required in $pack.Files) {
                if (-not (Test-Path -LiteralPath (Join-Path $dest $required))) {
                    throw "component pack $($pack.Id) is missing required file: $required"
                }
            }
            if ($Arch -eq "arm64" -and $pack.Id -eq "onnxruntime-cpu") {
                $machine = Get-PeMachine -Path (Join-Path $dest "onnxruntime.dll")
                if ($machine -ne 0xAA64) {
                    throw ("component pack {0} contains a non-ARM64 onnxruntime.dll (Machine=0x{1:X4})" -f $pack.Id, $machine)
                }
            }
        }
        $packBytes = (Get-ChildItem -LiteralPath $packsStage -Recurse -File | Measure-Object -Property Length -Sum).Sum
        Write-Host ("Bundled packs: {0} ({1:N1} MB unpacked)" -f (($script:RuntimePacks | ForEach-Object { $_.Id }) -join ", "), ($packBytes / 1MB))
    }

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
            Version="$manifestVersion" ProcessorArchitecture="$Arch" />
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
    $msixName = "Craftools-v$version-win-$Arch.msix"
    $msixPath = Join-Path $out $msixName
    if (Test-Path -LiteralPath $msixPath) { Remove-Item -LiteralPath $msixPath -Force }
    & $makeappx pack /d $stage /p $msixPath /o
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $msixPath)) { throw "MakeAppx failed ($LASTEXITCODE)" }

    $hash = (Get-FileHash -LiteralPath $msixPath -Algorithm SHA256).Hash.ToLower()
    $sumsName = if ($Arch -eq "x64") { 'SHA256SUMS.txt' } else { "SHA256SUMS-$Arch.txt" }
    $sumsPath = Join-Path $out $sumsName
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
