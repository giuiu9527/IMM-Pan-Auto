<#
IMM-Pan-Auto 发布薄壳（123 云盘直链方案，见 D:\Test Code\软件包更新方式.md）

不自带上传逻辑，统一调用 D:\Test Code\123pan-更新工具\publish_123pan.js。
网盘目录固定写死为 IMM-软件/IMM-Pan-Auto。

用法（项目根目录）：
  .\ci\win\publish.ps1                 # 发布当前 VERSION 对应的 dist\IMM-Pan-Auto-v<版本>-portable.zip
  .\ci\win\publish.ps1 -New            # 首次发布新软件（允许在网盘建目录）
  .\ci\win\publish.ps1 -Check          # 只看不改：检查账号、目录、文件列表、有无错位目录
  .\ci\win\publish.ps1 -Notes "说明"   # 自定义更新说明（默认取 RELEASE_NOTES.md 最上面一节）
  .\ci\win\publish.ps1 -Force          # 在 update.json 里写 "force": true
  .\ci\win\publish.ps1 -Keep 3         # 保留最近 N 个旧包（默认 3，0=不清理）
#>
[CmdletBinding()]
param(
    [string]$Notes = '',
    [switch]$New,
    [switch]$Check,
    [switch]$Force,
    [int]$Keep = 3
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
Set-Location $root

$appName = 'IMM-Pan-Auto'
$commonScript = 'D:\Test Code\123pan-更新工具\publish_123pan.js'
$manifestUrl = "https://1836258598.cdn.123clouddisk.com/1836258598/IMM-%E8%BD%AF%E4%BB%B6/$appName/update.json"

if (-not (Test-Path $commonScript)) {
    throw "找不到通用发布脚本：$commonScript"
}

function Read-Utf8($path) {
    return [IO.File]::ReadAllText($path, (New-Object System.Text.UTF8Encoding($false)))
}

function Get-LatestReleaseNotes($notesPath) {
    if (-not (Test-Path $notesPath)) { return '' }
    $lines = (Read-Utf8 $notesPath) -split "`r?`n"
    $buf = New-Object System.Collections.Generic.List[string]
    $inFirst = $false
    foreach ($line in $lines) {
        if ($line -match '^##\s+') {
            if ($inFirst) { break }
            $inFirst = $true
            continue
        }
        if ($inFirst) { $buf.Add($line) }
    }
    return ($buf -join "`n").Trim()
}

if ($Check) {
    & node $commonScript --app $appName --check
    exit $LASTEXITCODE
}

$version = (Read-Utf8 (Join-Path $root 'VERSION')).Trim().TrimStart('v', 'V')
if ($version -notmatch '^\d+\.\d+\.\d+$') {
    throw "VERSION 文件内容不是 x.y.z 形式：$version"
}

$packageName = "IMM-Pan-Auto-v$version-portable"
$archive = Join-Path $root "dist\$packageName.zip"
if (-not (Test-Path $archive)) {
    throw "找不到安装包：$archive（请先运行 .\ci\win\package.ps1）"
}

if (-not $Notes) {
    $Notes = Get-LatestReleaseNotes (Join-Path $root 'RELEASE_NOTES.md')
}

$nodeArgs = @(
    $commonScript,
    '--app', $appName,
    '--file', $archive,
    '--version', $version,
    '--keep', "$Keep"
)
if ($Notes) { $nodeArgs += @('--notes', $Notes) }
if ($New) { $nodeArgs += '--new' }
if ($Force) { $nodeArgs += '--force' }

Write-Host "==> 调用通用脚本发布 $appName v$version 到 123 云盘" -ForegroundColor Cyan
& node @nodeArgs
if ($LASTEXITCODE -ne 0) {
    throw "通用发布脚本失败（退出码 $LASTEXITCODE）"
}

# ---- 发布后自检（软件包更新方式.md 第 6 节三条验证）----
Write-Host "`n==> 发布后直链自检" -ForegroundColor Cyan
$manifestRaw = (& curl.exe -sS $manifestUrl) -join "`n"
$manifest = $manifestRaw | ConvertFrom-Json
if ($manifest.version -ne $version) {
    throw "清单直链版本号不对：期望 $version，实际 $($manifest.version)"
}
Write-Host "  [OK] update.json -> v$($manifest.version)" -ForegroundColor Green

$headerFile = Join-Path ([IO.Path]::GetTempPath()) "imm-pan-auto-pk-check.bin"
& curl.exe -sS -r 0-3 -o $headerFile $manifest.archive_url
$hdrBytes = [IO.File]::ReadAllBytes($headerFile)
Remove-Item $headerFile -Force -ErrorAction SilentlyContinue
if ($hdrBytes.Length -lt 2 -or $hdrBytes[0] -ne 0x50 -or $hdrBytes[1] -ne 0x4B) {
    throw "archive_url 前两字节不是 PK（不是有效 zip）：$($manifest.archive_url)"
}
Write-Host "  [OK] archive_url -> PK zip 头正常" -ForegroundColor Green

$remoteShaRaw = ((& curl.exe -sS $manifest.checksum_url) -join '').Trim()
$remoteSha = ($remoteShaRaw -split '\s+')[0].ToLowerInvariant()
$localSha = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
if ($remoteSha -ne $localSha) {
    throw "checksum_url 与本地包 SHA-256 不一致：远端 $remoteSha vs 本地 $localSha"
}
Write-Host "  [OK] checksum_url -> SHA256 一致 ($localSha)" -ForegroundColor Green
