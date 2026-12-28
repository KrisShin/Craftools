# install-msix-local.ps1 — 本地侧载（或卸载）Craftools 的 MSIX，仅用于测试。
#
# 参照 StatViewer 的 install-msix-local.ps1。包标识已与合作伙伴中心预占一致：
#   Identity Name        : KrisLyu.Craftools
#   Publisher            : CN=D44F6A28-BCAA-40EF-93B9-FBAE1E05C929
#   PublisherDisplayName : Kris Lyu
#   Package Family Name  : KrisLyu.Craftools_d4vhe0bzxpxjg
#   Store ID             : 9PLV1LQT52HN
#
# 商店上架由 Microsoft Store 重新签名；本地侧载未签名 MSIX 需要自签名证书信任
# （管理员 PowerShell 写入本机信任存储）或开启开发者模式后直接安装。
#
# 用法：
#   .\scripts\install-msix-local.ps1                 # 签名并安装 Output\ 下最新的 MSIX
#   .\scripts\install-msix-local.ps1 -Build          # 先构建当前代码的 MSIX 再安装
#   .\scripts\install-msix-local.ps1 -Path D:\a.msix # 安装指定包
#   .\scripts\install-msix-local.ps1 -DeveloperMode  # 不签名直接安装（需开发者模式）
#   .\scripts\install-msix-local.ps1 -Launch         # 安装后启动（AUMID 激活）
#   .\scripts\install-msix-local.ps1 -Uninstall      # 移除已安装的 Craftools 包
param(
    [string] $Path = '',
    [switch] $DeveloperMode,
    [switch] $Uninstall,
    [switch] $Build,
    [switch] $Launch,
    [switch] $Mirror,
    [string] $PackageName = 'KrisLyu.Craftools',
    [string] $ExpectedPublisher = 'CN=D44F6A28-BCAA-40EF-93B9-FBAE1E05C929',
    [string] $ExpectedPublisherDisplayName = 'Kris Lyu',
    [string] $ExpectedPackageFamilyName = 'KrisLyu.Craftools_d4vhe0bzxpxjg'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

function Find-SignTool {
    $kits = @(
        (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots' -ErrorAction SilentlyContinue),
        (Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows Kits\Installed Roots' -ErrorAction SilentlyContinue)
    )
    foreach ($kit in $kits) {
        if (-not $kit -or -not $kit.KitsRoot10) { continue }
        $bin = Join-Path $kit.KitsRoot10 'bin'
        if (-not (Test-Path -LiteralPath $bin)) { continue }
        $tool = Get-ChildItem -LiteralPath $bin -Directory |
            Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
            Sort-Object { [version]$_.Name } -Descending |
            ForEach-Object { Join-Path $_.FullName 'x64\signtool.exe' } |
            Where-Object { Test-Path -LiteralPath $_ } |
            Select-Object -First 1
        if ($tool) { return $tool }
    }
    $found = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($found) { return $found.Source }
    return $null
}

function Get-ManifestInfo {
    param([string]$MsixPath)
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [System.IO.Compression.ZipFile]::OpenRead($MsixPath)
    try {
        $entry = $zip.Entries | Where-Object { $_.FullName -eq 'AppxManifest.xml' } | Select-Object -First 1
        if (-not $entry) { throw "not an MSIX (no AppxManifest.xml): $MsixPath" }
        $reader = New-Object System.IO.StreamReader($entry.Open())
        try { $xml = [xml]$reader.ReadToEnd() } finally { $reader.Dispose() }
        $app = @($xml.Package.Applications.Application) | Select-Object -First 1
        return [pscustomobject]@{
            Name                 = [string]$xml.Package.Identity.Name
            Publisher            = [string]$xml.Package.Identity.Publisher
            PublisherDisplayName = [string]$xml.Package.Properties.PublisherDisplayName
            ApplicationId        = if ($app) { [string]$app.Id } else { '' }
        }
    } finally { $zip.Dispose() }
}

function Test-Admin {
    $id = [System.Security.Principal.WindowsIdentity]::GetCurrent()
    return (New-Object System.Security.Principal.WindowsPrincipal($id)).IsInRole(
        [System.Security.Principal.WindowsBuiltInRole]::Administrator)
}

if ($Uninstall) {
    $pkg = Get-AppxPackage -Name $PackageName -ErrorAction SilentlyContinue
    if (-not $pkg) {
        $pkg = Get-AppxPackage -Name '*Craftools*' -ErrorAction SilentlyContinue | Select-Object -First 1
    }
    if (-not $pkg) { Write-Host "No $PackageName package is installed." -ForegroundColor Yellow; exit 0 }
    Write-Host "Removing $($pkg.PackageFullName) ..." -ForegroundColor Cyan
    Remove-AppxPackage -Package $pkg.PackageFullName
    Write-Host "Removed." -ForegroundColor Green
    exit 0
}

if ($Build) {
    Write-Host 'Building the MSIX from the current source...' -ForegroundColor Cyan
    $buildParams = @{}
    if ($Mirror) { $buildParams.Mirror = $true }
    & (Join-Path $PSScriptRoot 'build-msix.ps1') @buildParams
    if ($LASTEXITCODE -ne 0) { throw "build-msix failed ($LASTEXITCODE)" }
}

if (-not $Path) {
    foreach ($dir in @((Join-Path $root 'Output'), (Join-Path $root 'target'))) {
        if (-not (Test-Path -LiteralPath $dir)) { continue }
        $Path = Get-ChildItem -LiteralPath $dir -Filter 'Craftools-*.msix' -File -ErrorAction SilentlyContinue |
            Sort-Object LastWriteTime -Descending | Select-Object -First 1 -ExpandProperty FullName
        if ($Path) { break }
    }
    if (-not $Path) {
        throw 'No MSIX found; run .\scripts\build-msix.ps1 first, pass -Build, or pass -Path.'
    }
}
$Path = [System.IO.Path]::GetFullPath($Path)
if (-not (Test-Path -LiteralPath $Path)) { throw "MSIX not found: $Path" }
Write-Host "MSIX: $Path" -ForegroundColor Cyan

$info = Get-ManifestInfo $Path
if ($PackageName -and $info.Name -ne $PackageName) {
    throw "Identity Name mismatch: manifest '$($info.Name)', expected '$PackageName'. Rebuild with scripts\build-msix.ps1 or pass -PackageName '' to skip."
}
if ($ExpectedPublisher -and $info.Publisher -ne $ExpectedPublisher) {
    throw "Publisher mismatch: manifest '$($info.Publisher)', expected '$ExpectedPublisher'. Rebuild with scripts\build-msix.ps1 -Publisher '<CN=...>' or pass -ExpectedPublisher '' to skip."
}
if ($ExpectedPublisherDisplayName -and $info.PublisherDisplayName -ne $ExpectedPublisherDisplayName) {
    Write-Host "Warning: PublisherDisplayName is '$($info.PublisherDisplayName)', Partner Center reserved '$ExpectedPublisherDisplayName'." -ForegroundColor Yellow
}

$existing = Get-AppxPackage -Name $info.Name -ErrorAction SilentlyContinue
if ($existing) {
    Write-Host "Removing the installed $($existing.PackageFullName) first ..." -ForegroundColor Yellow
    Remove-AppxPackage -Package $existing.PackageFullName
}

if ($DeveloperMode) {
    Write-Host 'Developer mode: installing without signing (it must be turned on in Settings).' -ForegroundColor Cyan
    Add-AppxPackage -Path $Path
} else {
    $signTool = Find-SignTool
    if (-not $signTool) { throw 'signtool.exe not found (install the Windows SDK), or use -DeveloperMode.' }

    Write-Host "Identity: $($info.Name)  Publisher: $($info.Publisher)" -ForegroundColor Cyan

    $cert = Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert |
        Where-Object {
            $_.Subject -eq $info.Publisher -and $_.HasPrivateKey -and $_.NotAfter -gt (Get-Date)
        } |
        Sort-Object NotAfter -Descending |
        Select-Object -First 1
    if (-not $cert) {
        Write-Host "Creating a self-signed code-signing certificate for $($info.Publisher) ..." -ForegroundColor Cyan
        $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject $info.Publisher `
            -CertStoreLocation Cert:\CurrentUser\My -NotAfter (Get-Date).AddMonths(24)
    }
    Write-Host "Using certificate $($cert.Thumbprint)" -ForegroundColor DarkGray

    $cer = Join-Path $env:TEMP "$($cert.Thumbprint).cer"
    Export-Certificate -Cert $cert -FilePath $cer -Force | Out-Null
    $isAdmin = Test-Admin
    $stores = if ($isAdmin) { @('LocalMachine\Root', 'LocalMachine\TrustedPeople') }
              else { @('CurrentUser\Root', 'CurrentUser\TrustedPeople') }
    foreach ($store in $stores) {
        try {
            Import-Certificate -FilePath $cer -CertStoreLocation "Cert:\$store" -ErrorAction Stop | Out-Null
            Write-Host "  trusted in $store" -ForegroundColor DarkGray
        } catch {
            Write-Host "  could not trust in $store`: $($_.Exception.Message)" -ForegroundColor Yellow
        }
    }
    Remove-Item -LiteralPath $cer -Force -ErrorAction SilentlyContinue
    if (-not $isAdmin) {
        Write-Host 'Hint: deployment usually wants the machine trust store; run this script as administrator.' -ForegroundColor Yellow
    }

    & $signTool verify /pa $Path 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) {
        Write-Host 'Signing the MSIX ...' -ForegroundColor Cyan
        & $signTool sign /fd SHA256 /sha1 $cert.Thumbprint $Path
        if ($LASTEXITCODE -ne 0) { throw "signing failed (signtool exit=$LASTEXITCODE)" }
    } else {
        Write-Host 'The MSIX is already signed; skipping the signing step.' -ForegroundColor DarkGray
    }

    try {
        Add-AppxPackage -Path $Path
    } catch {
        $message = $_.Exception.Message
        Write-Host "Install failed: $message" -ForegroundColor Red
        if ($message -match '0x800B0109') {
            Write-Host 'The root certificate is not trusted. Either:' -ForegroundColor Yellow
            Write-Host '  1) run this script from an administrator PowerShell, or' -ForegroundColor Yellow
            Write-Host '  2) turn on developer mode and use -DeveloperMode.' -ForegroundColor Yellow
        }
        exit 1
    }
}

$installed = Get-AppxPackage -Name $info.Name -ErrorAction SilentlyContinue
if ($installed) {
    $aumid = if ($info.ApplicationId) { "$($installed.PackageFamilyName)!$($info.ApplicationId)" } else { '' }
    Write-Host ''
    Write-Host "Installed: $($installed.PackageFullName)" -ForegroundColor Green
    Write-Host "  location: $($installed.InstallLocation)" -ForegroundColor DarkGray
    if ($aumid) { Write-Host "  AUMID:    $aumid" -ForegroundColor DarkGray }
    if ($ExpectedPackageFamilyName -and $installed.PackageFamilyName -ne $ExpectedPackageFamilyName) {
        Write-Host "Warning: PackageFamilyName is '$($installed.PackageFamilyName)', expected '$ExpectedPackageFamilyName'." -ForegroundColor Yellow
    }
    Write-Host "  remove with -Uninstall, or from Settings > Apps" -ForegroundColor DarkGray

    $running = Get-Process -Name 'Craftools' -ErrorAction SilentlyContinue
    if ($running) {
        Write-Host 'Note: Craftools.exe is already running. The MSIX and unpackaged builds share the same single-instance mutex; exit the existing tray instance before launching the MSIX build.' -ForegroundColor Yellow
    }

    if ($Launch -and $aumid) {
        Write-Host "Launching $aumid ..." -ForegroundColor Cyan
        Start-Process "shell:AppsFolder\$aumid"
    }
} else {
    Write-Host 'No package found after installing; see the output above.' -ForegroundColor Yellow
    exit 1
}
