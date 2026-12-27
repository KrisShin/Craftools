param(
    [string]$OutDir = "Output",
    [ValidateSet("x64", "arm64")]
    [string]$Arch = "x64",
    [string]$ExePath = "",
    [switch]$SkipBuild,
    [switch]$Mirror
)
# 构建 Microsoft Store 之外的 MSI 安装包：Craftools-v<version>-win-<arch>.msi。
# x64 默认读取 dist\Craftools.exe；arm64 仅作 CI 尝试，需 -SkipBuild 并传入 -ExePath。
# 设计约束（与 NSIS 版一致，见 AGENTS.md「不可动」）：
#   * 纯 per-user 安装（Scope="perUser"）：不请求管理员权限、不写 HKLM、不注册服务；
#     默认目录 %LOCALAPPDATA%\Programs\Craftools，与 NSIS 版一致。
#   * 打包文件只取 dist 中的 Craftools.exe / README.md / LICENSE，避免把旧版本残留
#     （例如 dist\Tools10.exe）带进安装包。
#   * 安装前结束运行中的 Craftools.exe；卸载只移除程序、快捷方式与卸载项，
#     不触碰 %LOCALAPPDATA%\Craftools 下的用户配置/笔记/索引/组件包。
#   * 从旧 NSIS 版直接覆盖安装时，清理默认目录遗留的 Uninstall.exe、开始菜单卸载
#     快捷方式与 HKCU 卸载项，避免「已安装的应用」出现重复条目。
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    if (-not $SkipBuild) {
        if ($Arch -ne "x64") {
            throw "-SkipBuild is required for $Arch; pass a prebuilt -ExePath"
        }
        & (Join-Path $PSScriptRoot "build.ps1") -Release -Mirror:$Mirror
        if ($LASTEXITCODE -ne 0) { throw "release build failed ($LASTEXITCODE)" }
    }

    $dist = Join-Path $root "dist"
    foreach ($name in @("README.md", "LICENSE")) {
        if (-not (Test-Path -LiteralPath (Join-Path $dist $name))) {
            throw "dist\$name not found; run scripts\package-release.ps1 or omit -SkipBuild"
        }
    }
    if (-not $ExePath) {
        $ExePath = Join-Path $dist "Craftools.exe"
    } elseif (-not [System.IO.Path]::IsPathRooted($ExePath)) {
        $ExePath = Join-Path $root $ExePath
    }
    if (-not (Test-Path -LiteralPath $ExePath)) {
        throw "source exe not found: $ExePath; run scripts\package-release.ps1 or omit -SkipBuild"
    }
    $ExePath = [System.IO.Path]::GetFullPath($ExePath)

    $cargoToml = Get-Content (Join-Path $root "Cargo.toml") -Raw
    $m = [regex]::Match($cargoToml, 'version\s*=\s*"([^"]+)"')
    if (-not $m.Success) { throw "cannot read version from Cargo.toml" }
    $version = $m.Groups[1].Value
    if ($version -notmatch '^\d+\.\d+\.\d+$') {
        throw "MSI ProductVersion must be three-part X.Y.Z: $version"
    }

    $wix = $null
    $found = Get-Command wix.exe -ErrorAction SilentlyContinue
    if (-not $found) { $found = Get-Command wix -ErrorAction SilentlyContinue }
    if ($found) { $wix = $found.Source }
    if (-not $wix) {
        foreach ($candidate in @(
            (Join-Path $env:USERPROFILE '.dotnet\tools\wix.exe'),
            (Join-Path ${env:ProgramFiles} 'WiX Toolset v7\bin\wix.exe'),
            (Join-Path ${env:ProgramFiles} 'WiX Toolset v4\bin\wix.exe')
        )) {
            if (Test-Path -LiteralPath $candidate) { $wix = $candidate; break }
        }
    }
    if (-not $wix) {
        throw "wix.exe not found; install WiX 7 with: dotnet tool install --global wix --version 7.0.0"
    }

    $utilExtension = 'WixToolset.Util.wixext/7.0.0'
    $utilCache = Join-Path $env:USERPROFILE '.wix\extensions\WixToolset.Util.wixext\7.0.0'
    & $wix eula accept wix7 2>$null | Out-Null
    $installed = (& $wix extension list --global 2>$null) -join "`n"
    if ($installed -notmatch 'WixToolset\.Util\.wixext' -and -not (Test-Path -LiteralPath $utilCache)) {
        & $wix extension add --global $utilExtension
        if ($LASTEXITCODE -ne 0) {
            throw "failed to install WiX Util extension; run: wix extension add --global $utilExtension"
        }
        $installed = (& $wix extension list --global 2>$null) -join "`n"
    }
    if ($installed -notmatch 'WixToolset\.Util\.wixext' -and -not (Test-Path -LiteralPath $utilCache)) {
        throw "WiX Util extension not available; run: wix extension add --global $utilExtension"
    }

    $stageName = if ($Arch -eq "x64") { "msi-stage" } else { "msi-stage-$Arch" }
    $stage = Join-Path $root "target\$stageName"
    if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $stage | Out-Null
    Copy-Item -LiteralPath $ExePath -Destination (Join-Path $stage "Craftools.exe") -Force
    foreach ($name in @("README.md", "LICENSE")) {
        Copy-Item -LiteralPath (Join-Path $dist $name) -Destination (Join-Path $stage $name) -Force
    }

    $iconPath = Join-Path $root "assets\icons\craftools.ico"
    if (-not (Test-Path -LiteralPath $iconPath)) { throw "icon not found: $iconPath" }

    # UpgradeCode 决定后续版本能否作为同一产品的升级；Component GUID 与文件路径绑定，
    # 一经发布不要改动，否则升级会留下孤立组件/重复文件。
    $upgradeCode = 'e82d8c1e-16e8-47de-a6e2-800535d3fb62'
    $mainGuid = '2f623183-364b-4f9d-9086-9d938eca3c5a'
    $readmeGuid = '97b746a2-8c39-4da4-a7eb-db8a47521d23'
    $licenseGuid = '63c33aa9-0c57-427d-8017-72820c013484'
    $markerGuid = 'ccad94c6-f03e-434a-837b-30f9e3fe2213'
    # WiX 7 的 Util 扩展只提供 X64 自定义动作二进制（无 Wix4UtilCA_ARM64）；
    # 在 ARM64 Windows 上 x64 进程由系统仿真运行，因此 arm64 包同样引用该二进制。
    $utilBinary = 'Wix4UtilCA_X64'

    $wxs = @"
<Wix xmlns="http://wixtoolset.org/schemas/v4/wxs"
     xmlns:util="http://wixtoolset.org/schemas/v4/wxs/util">
  <Package Name="Craftools" Manufacturer="Kris" Version="$version" Language="0"
           UpgradeCode="$upgradeCode" Scope="perUser">
    <!-- AllowDowngrades 同时覆盖同版本重打；WiX 不允许与 AllowSameVersionUpgrades 并用。 -->
    <MajorUpgrade Schedule="afterInstallInitialize" AllowDowngrades="yes" />
    <MediaTemplate EmbedCab="yes" />
    <Property Id="MSIRMSHUTDOWN" Value="1" />
    <Property Id="ARPNOMODIFY" Value="1" />
    <Property Id="ARPNOREPAIR" Value="1" />
    <Property Id="ARPPRODUCTICON" Value="AppIcon" />
    <Property Id="ARPURLINFOABOUT" Value="https://toputils.top" />
    <!-- 静默部署可传 AUTOLAUNCH=0 跳过安装完成后的自动启动。 -->
    <Property Id="AUTOLAUNCH" Value="1" />
    <Icon Id="AppIcon" SourceFile="$iconPath" />

    <!-- 安装/卸载前结束当前用户正在运行的实例，避免覆盖或删除被占用的 exe。
         WixQuietExec 静默执行 taskkill，不弹出控制台窗口；Return="ignore" 兼容未运行场景。 -->
    <CustomAction Id="SetKillCraftools" Property="KillCraftools"
                  Value="&quot;[SystemFolder]taskkill.exe&quot; /f /im Craftools.exe"
                  Execute="immediate" />
    <CustomAction Id="KillCraftools" BinaryRef="$utilBinary"
                  DllEntry="WixQuietExec" Execute="deferred" Impersonate="yes" Return="ignore" />

    <!-- 卸载时只清理开机自启 Run 值；用户配置、笔记、索引、组件包与日志全部保留。 -->
    <CustomAction Id="SetCleanupRunKey" Property="CleanupRunKey"
                  Value="&quot;[SystemFolder]reg.exe&quot; delete &quot;HKCU\Software\Microsoft\Windows\CurrentVersion\Run&quot; /v Craftools /f"
                  Execute="immediate" />
    <CustomAction Id="CleanupRunKey" BinaryRef="$utilBinary"
                  DllEntry="WixQuietExec" Execute="deferred" Impersonate="yes" Return="ignore" />
    <InstallExecuteSequence>
      <Custom Action="SetKillCraftools" Before="KillCraftools" />
      <Custom Action="KillCraftools" After="InstallInitialize" />
      <Custom Action="SetCleanupRunKey" Before="CleanupRunKey" Condition="REMOVE=&quot;ALL&quot;" />
      <Custom Action="CleanupRunKey" Before="RemoveFiles" Condition="REMOVE=&quot;ALL&quot;" />
    </InstallExecuteSequence>

    <!-- 安装完成后自动启动（与 NSIS 版一致；AUTOLAUNCH=0 可关闭）。 -->
    <CustomAction Id="LaunchCraftools" FileRef="fMainExe" ExeCommand=""
                  Execute="immediate" Impersonate="yes" Return="asyncNoWait" />
    <InstallExecuteSequence>
      <Custom Action="LaunchCraftools" After="InstallFinalize"
              Condition="NOT REMOVE AND AUTOLAUNCH = &quot;1&quot;" />
    </InstallExecuteSequence>

    <ComponentGroup Id="AppComponents">
      <Component Id="cProductMarker" Guid="$markerGuid" Directory="INSTALLFOLDER">
        <RegistryKey Root="HKCU" Key="SOFTWARE\Craftools">
          <RegistryValue Name="InstallKind" Type="string" Value="MSI" KeyPath="yes" />
          <RegistryValue Name="Version" Type="string" Value="$version" />
          <RegistryValue Name="InstallLocation" Type="string" Value="[INSTALLFOLDER]" />
          <RegistryValue Name="ProductCode" Type="string" Value="[ProductCode]" />
        </RegistryKey>
        <!-- 覆盖旧 NSIS 默认安装时清理其卸载器、开始菜单旧快捷方式与 HKCU 卸载项。
             ProgramMenuDir 是 Craftools 专属文件夹；RemoveFile 先于 InstallFiles 执行，
             清掉旧版「卸载 Craftools.lnk」后再由 MSI 写回新的开始菜单快捷方式。 -->
        <RemoveFile Id="RemoveNsisUninstaller" Name="Uninstall.exe" On="install" />
        <RemoveFile Id="RemoveStaleMenuLinks" Directory="ProgramMenuDir"
                    Name="*.lnk" On="install" />
        <RemoveRegistryKey Id="RemoveNsisUninstallKey" Root="HKCU"
                           Key="Software\Microsoft\Windows\CurrentVersion\Uninstall\Craftools"
                           Action="removeOnInstall" />
        <RemoveFolder Id="RemoveInstallFolder" Directory="INSTALLFOLDER" On="uninstall" />
        <RemoveFolder Id="RemoveProgramMenuDir" Directory="ProgramMenuDir" On="uninstall" />
      </Component>
      <Component Id="cMainExe" Guid="$mainGuid" Directory="INSTALLFOLDER">
        <File Id="fMainExe" Source="$stage\Craftools.exe" KeyPath="yes">
          <Shortcut Id="StartMenuShortcut" Directory="ProgramMenuDir" Name="Craftools"
                    WorkingDirectory="INSTALLFOLDER" Icon="AppIcon" />
          <Shortcut Id="DesktopShortcut" Directory="DesktopFolder" Name="Craftools"
                    WorkingDirectory="INSTALLFOLDER" Icon="AppIcon" />
        </File>
      </Component>
      <Component Id="cReadme" Guid="$readmeGuid" Directory="INSTALLFOLDER">
        <File Id="fReadme" Source="$stage\README.md" KeyPath="yes" />
      </Component>
      <Component Id="cLicense" Guid="$licenseGuid" Directory="INSTALLFOLDER">
        <File Id="fLicense" Source="$stage\LICENSE" KeyPath="yes" />
      </Component>
    </ComponentGroup>
    <Feature Id="Main" Title="Craftools" Level="1">
      <ComponentGroupRef Id="AppComponents" />
    </Feature>

    <StandardDirectory Id="LocalAppDataFolder">
      <Directory Id="ProgramsFolder" Name="Programs">
        <Directory Id="INSTALLFOLDER" Name="Craftools" />
      </Directory>
    </StandardDirectory>
    <StandardDirectory Id="ProgramMenuFolder">
      <Directory Id="ProgramMenuDir" Name="Craftools" />
    </StandardDirectory>
    <StandardDirectory Id="DesktopFolder" />
  </Package>
</Wix>
"@
    $wxsPath = Join-Path $stage 'Craftools.wxs'
    $wxs | Out-File -LiteralPath $wxsPath -Encoding utf8

    $out = Join-Path $root $OutDir
    New-Item -ItemType Directory -Force -Path $out | Out-Null
    $msiName = "Craftools-v$version-win-$Arch.msi"
    $msiPath = Join-Path $out $msiName
    if (Test-Path -LiteralPath $msiPath) { Remove-Item -LiteralPath $msiPath -Force }

    & $wix build $wxsPath -o $msiPath -arch $Arch -ext $utilExtension
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $msiPath)) {
        throw "wix build failed ($LASTEXITCODE)"
    }

    $hash = (Get-FileHash -LiteralPath $msiPath -Algorithm SHA256).Hash.ToLower()
    $sumsName = if ($Arch -eq "x64") { 'SHA256SUMS.txt' } else { "SHA256SUMS-$Arch.txt" }
    $sumsPath = Join-Path $out $sumsName
    $existing = @()
    if (Test-Path -LiteralPath $sumsPath) {
        $existing = Get-Content -LiteralPath $sumsPath | Where-Object { $_ -notmatch [regex]::Escape($msiName) }
    }
    $lines = @($existing) + @("$hash  $msiName")
    Set-Content -LiteralPath $sumsPath -Value $lines -Encoding ASCII

    $item = Get-Item -LiteralPath $msiPath
    Write-Host ("MSI:   {0} ({1:N1} MB)" -f $item.FullName, ($item.Length / 1MB))
    Write-Host "SHA256: $hash"
}
finally {
    Pop-Location
}
