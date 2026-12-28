# send-release-summary.ps1 — 发布工作流结束后发送结果邮件（参照 StatViewer 的 send-release-summary.ps1）。
#
# 只在 release workflow 的 notify-email job 中调用；SMTP 凭据来自仓库 Secrets，
# 不写入代码或日志（日志中也不打印密码）。
# 成功时发送简短摘要；失败时附带失败步骤日志尾部，便于直接定位。
#
# 环境变量：
#   ZOHO_MAIL_USER / ZOHO_MAIL_SECRET   发信账号（GitHub Secrets，必填）
#   RELEASE_TAG / RELEASE_URL / RUN_ID / RUN_URL / REPOSITORY
#   TEST_RESULT / PACKAGE_RESULT / PUBLISH_RESULT
#   ARM_HAS_ARTIFACTS / ARM_PACKAGE_RESULT / ARM_PUBLISH_RESULT
#
# 用法：
#   ./send-release-summary.ps1                        # CI：全部从环境变量读取
#   ./send-release-summary.ps1 -To a@x.com,b@y.com    # 手动覆盖收件人
param(
    [string[]] $To = @('krisshin@qq.com')
)
$ErrorActionPreference = 'Stop'

$user = $env:ZOHO_MAIL_USER
$secret = $env:ZOHO_MAIL_SECRET
if (-not $user -or -not $secret) {
    Write-Host '::warning::ZOHO_MAIL_USER / ZOHO_MAIL_SECRET 未配置，跳过发布结果邮件'
    exit 0
}

if ($To.Count -eq 0) { throw '没有收件人：请传 -To' }

$tag = if ($env:RELEASE_TAG) { $env:RELEASE_TAG } else { '(unknown)' }
$releaseUrl = if ($env:RELEASE_URL) { $env:RELEASE_URL } else { '' }
$runUrl = if ($env:RUN_URL) { $env:RUN_URL } else { '' }
$repo = if ($env:REPOSITORY) { $env:REPOSITORY } else { '' }
$runId = if ($env:RUN_ID) { $env:RUN_ID } else { '' }
$testResult = if ($env:TEST_RESULT) { $env:TEST_RESULT } else { 'skipped' }
$packageResult = if ($env:PACKAGE_RESULT) { $env:PACKAGE_RESULT } else { 'skipped' }
$publishResult = if ($env:PUBLISH_RESULT) { $env:PUBLISH_RESULT } else { 'skipped' }
$armHasArtifacts = if ($env:ARM_HAS_ARTIFACTS) { $env:ARM_HAS_ARTIFACTS } else { 'false' }
$armPackageResult = if ($env:ARM_PACKAGE_RESULT) { $env:ARM_PACKAGE_RESULT } else { 'skipped' }
$armPublishResult = if ($env:ARM_PUBLISH_RESULT) { $env:ARM_PUBLISH_RESULT } else { 'skipped' }

$ok = ($testResult -eq 'success') -and ($packageResult -eq 'success') -and ($publishResult -eq 'success')
$armOk = ($armHasArtifacts -eq 'true') -and ($armPublishResult -eq 'success')
$stamp = ([DateTime]::UtcNow.AddHours(8)).ToString('yyyy-MM-dd HH:mm:ss') + ' (北京时间)'
$toHeader = $To -join ', '

function Get-FailedLogTail {
    param([int]$MaxLines = 200, [int]$MaxChars = 30000)
    if (-not $repo -or -not $runId) { return '' }
    $out = & gh run view $runId --repo $repo --log-failed 2>&1
    if ($LASTEXITCODE -ne 0 -or -not $out) { return '' }
    $lines = @($out) -replace "\x1b\[[0-9;]*[A-Za-z]", ''
    if ($lines.Count -gt $MaxLines) { $lines = $lines[($lines.Count - $MaxLines)..($lines.Count - 1)] }
    $text = $lines -join "`n"
    if ($text.Length -gt $MaxChars) { $text = $text.Substring($text.Length - $MaxChars) }
    return $text
}

$lines = New-Object System.Collections.Generic.List[string]
if ($ok) {
    $lines.Add("Craftools $tag 发布完成")
    $lines.Add('')
    $lines.Add("版本: $tag")
    $lines.Add("时间: $stamp")
    if ($releaseUrl) { $lines.Add("Release: $releaseUrl") }
    if ($runUrl) { $lines.Add("运行日志: $runUrl") }
    $lines.Add('')
    $lines.Add('- 测试(test): 成功')
    $lines.Add('- 构建(package): 成功')
    $lines.Add('- 发布(publish): 成功')
    if ($armOk) {
        $lines.Add("- ARM64（附加，尽力而为）: 成功（已上传 arm64 产物）")
    } elseif ($armHasArtifacts -eq 'true') {
        $lines.Add("- ARM64（附加，尽力而为）: 产物已生成但上传未成功（publish-arm64: $armPublishResult）")
    } else {
        $lines.Add("- ARM64（附加，尽力而为）: 未生成，已跳过（package-arm64: $armPackageResult），不影响 x64 发布")
    }
    $lines.Add('- x64 产物: ZIP（便携）/ NSIS（setup.exe）/ MSI（per-user）/ MSIX（Store/侧载）/ SHA256SUMS.txt')
    if ($armOk) {
        $lines.Add('- ARM64 产物: ZIP / NSIS（setup.exe）/ MSI / MSIX / SHA256SUMS-arm64.txt（可能只包含其中成功生成的格式）')
    }
    $lines.Add("")
    $lines.Add("下载: $releaseUrl")
} else {
    $lines.Add("Craftools $tag 发布未完成（需要处理）")
    $lines.Add('')
    $lines.Add("版本: $tag")
    $lines.Add("时间: $stamp")
    if ($releaseUrl) { $lines.Add("Release: $releaseUrl") }
    if ($runUrl) { $lines.Add("运行日志: $runUrl") }
    $lines.Add('')
    $lines.Add("- 测试(test): $testResult")
    $lines.Add("- 构建(package): $packageResult")
    $lines.Add("- 发布(publish): $publishResult")
    if ($armOk) {
        $lines.Add("- ARM64（附加，尽力而为）: 成功")
    } elseif ($armHasArtifacts -eq 'true') {
        $lines.Add("- ARM64（附加，尽力而为）: 产物已生成但上传未成功（publish-arm64: $armPublishResult）")
    } else {
        $lines.Add("- ARM64（附加，尽力而为）: 未生成，已跳过（package-arm64: $armPackageResult）")
    }
    $lines.Add('')
    $lines.Add('说明: x64 的测试、打包或上传失败时 Release 资产不完整；ARM64 失败不影响 x64 发布，可忽略或后续单独重试。')
    $tail = Get-FailedLogTail
    if ($tail) {
        $lines.Add('')
        $lines.Add('失败步骤日志（最近 200 行摘要，完整日志见上方运行日志）:')
        $lines.Add('----------------------------------------')
        $lines.Add($tail)
        $lines.Add('----------------------------------------')
    } else {
        $lines.Add('')
        $lines.Add('（未能自动抓取失败日志；请打开上方运行日志查看失败原因）')
    }
}
$body = ($lines -join "`r`n") + "`r`n"

$subject = if ($ok) { "Craftools $tag 发布完成" } else { "[失败] Craftools $tag 发布未完成" }
if ($ok -and -not $armOk) { $subject += "（ARM64 未生成）" }
$encodedSubject = '=?UTF-8?B?' + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($subject)) + '?='
$message = "From: Craftools Release <$user>`r`nTo: $toHeader`r`nSubject: $encodedSubject`r`n" +
    "Date: $([DateTime]::UtcNow.ToString('r'))`r`nMIME-Version: 1.0`r`n" +
    'Content-Type: text/plain; charset=UTF-8' + "`r`nContent-Transfer-Encoding: 8bit`r`n`r`n" + $body
$messageFile = Join-Path ([System.IO.Path]::GetTempPath()) ('craftools-mail-' + [guid]::NewGuid().ToString('N') + '.eml')
try {
    [System.IO.File]::WriteAllText($messageFile, $message, (New-Object System.Text.UTF8Encoding($false)))
    $curl = if ($IsWindows) { 'curl.exe' } else { 'curl' }
    # 与 SV 相同：Zoho 不响应 AUTH PLAIN（curl 默认），必须显式 AUTH=LOGIN；
    # 先试隐式 TLS 465，失败再试 STARTTLS 587，短超时 + 单次重试，避免拖住通知任务。
    $targets = @(
        @{ Url = 'smtps://smtp.zoho.com:465'; Extra = @('--login-options', 'AUTH=LOGIN') },
        @{ Url = 'smtp://smtp.zoho.com:587'; Extra = @('--ssl-reqd', '--login-options', 'AUTH=LOGIN') }
    )
    $sent = $false
    $lastDetail = ''
    foreach ($target in $targets) {
        $curlArgs = @(
            '-sS',
            '--connect-timeout', '10',
            '--max-time', '60',
            '--retry', '1',
            '--retry-delay', '2',
            '--retry-all-errors',
            '--url', $target.Url,
            '--user', ($user + ':' + $secret),
            '--mail-from', $user
        )
        foreach ($recipient in $To) {
            $curlArgs += @('--mail-rcpt', $recipient)
        }
        $curlArgs += @('--upload-file', $messageFile)
        $curlArgs += $target.Extra
        $output = & $curl $curlArgs 2>&1
        if ($LASTEXITCODE -eq 0) { $sent = $true; break }
        $lastDetail = ($output -join ' ')
        if ($lastDetail.Length -gt 500) { $lastDetail = $lastDetail.Substring($lastDetail.Length - 500) }
        Write-Warning "SMTP send via $($target.Url) failed (exit $LASTEXITCODE): $lastDetail"
    }
    if (-not $sent) {
        Write-Host "::warning::Release mail could not be sent: $lastDetail"
        throw "SMTP send failed on all targets: $lastDetail"
    }
} finally {
    Remove-Item -LiteralPath $messageFile -Force -ErrorAction SilentlyContinue
}
Write-Host "Release mail sent to $toHeader (state: $(if ($ok) { 'success' } else { 'failure report' }))"
