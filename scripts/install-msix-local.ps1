# install-msix-local.ps1 — 本地侧载（或卸载）Craftools 的 MSIX，仅用于测试。
#
# 商店上架由 Microsoft Store 签名；本地侧载未签名 MSIX 需要自签名证书信任
# （管理员时可写入本机信任存储）或开启开发者模式后直接安装。
#
# 用法：
#   .\scripts\install-msix-local.ps1                 # 签名并安装 Output\ 下最新的 MSIX
#   .\scripts\install-msix-local.ps1 -Path D:\a.msix # 安装指定包
#   .\scripts\install-msix-local.ps1 -DeveloperMode  # 不签名直接安装（需开发者模式）
#   .\scripts\install-msix-local.ps1 -Uninstall      # 移除已安装的 Craftools 包
param(
    [string] $Path = '',
    [switch] $DeveloperMode,
    [switch] $Uninstall,
    [string] $PackageName = 'KrisLyu.Craftools'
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

function Get-ManifestField {
    param([string]$MsixPath, [string]$Field)
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [System.IO.Compression.ZipFile]::OpenRead($MsixPath)
    try {
        $entry = $zip.Entries | Where-Object { $_.FullName -eq 'AppxManifest.xml' } | Select-Object -First 1
        if (-not $entry) { throw "not an MSIX (no AppxManifest.xml): $MsixPath" }
        $reader = New-Object System.IO.StreamReader($entry.Open())
        try { $xml = [xml]$reader.ReadToEnd() } finally { $reader.Dispose() }
        return $xml.Package.Identity.$Field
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

if (-not $Path) {
    foreach ($dir in @((Join-Path $root 'Output'), (Join-Path $root 'target'))) {
        if (-not (Test-Path -LiteralPath $dir)) { continue }
        $Path = Get-ChildItem -LiteralPath $dir -Filter 'Craftools-*.msix' -File -ErrorAction SilentlyContinue |
            Sort-Object LastWriteTime -Descending | Select-Object -First 1 -ExpandProperty FullName
        if ($Path) { break }
    }
    if (-not $Path) { throw 'No MSIX found; run .\scripts\build-msix.ps1 first, or pass -Path.' }
}
$Path = [System.IO.Path]::GetFullPath($Path)
if (-not (Test-Path -LiteralPath $Path)) { throw "MSIX not found: $Path" }
Write-Host "MSIX: $Path" -ForegroundColor Cyan

$name = Get-ManifestField $Path 'Name'
$publisher = Get-ManifestField $Path 'Publisher'
if ($PackageName -eq 'KrisLyu.Craftools') { $PackageName = $name }

$existing = Get-AppxPackage -Name $PackageName -ErrorAction SilentlyContinue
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

    Write-Host "Identity: $name  Publisher: $publisher" -ForegroundColor Cyan

    $cert = Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert |
        Where-Object { $_.Subject -eq $publisher } | Select-Object -First 1
    if (-not $cert) {
        Write-Host "Creating a self-signed code-signing certificate for $publisher ..." -ForegroundColor Cyan
        $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject $publisher `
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
        Write-Host 'Hint: deployment usually wants the machine trust store; run this as administrator.' -ForegroundColor Yellow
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

$installed = Get-AppxPackage -Name $PackageName -ErrorAction SilentlyContinue
if ($installed) {
    Write-Host ''
    Write-Host "Installed: $($installed.PackageFullName)" -ForegroundColor Green
    Write-Host "  location: $($installed.InstallLocation)" -ForegroundColor DarkGray
    Write-Host '  remove with -Uninstall, or from Settings > Apps' -ForegroundColor DarkGray
} else {
    Write-Host 'No package found after installing; see the output above.' -ForegroundColor Yellow
    exit 1
}
