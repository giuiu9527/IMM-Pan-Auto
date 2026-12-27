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

function Get-OnlineManifest {
    # Windows PowerShell 5.1 may decode curl stdout as GBK, losing the quote
    # after a Chinese release note. Parse the original UTF-8 bytes instead.
    $tempFile = [IO.Path]::GetTempFileName()
    try {
        & curl.exe -fsSL --max-time 30 -o $tempFile $manifestUrl
        if ($LASTEXITCODE -ne 0) { throw "读取线上清单失败：$manifestUrl" }
        return ((Read-Utf8 $tempFile) | ConvertFrom-Json)
    } finally {
        Remove-Item -LiteralPath $tempFile -Force -ErrorAction SilentlyContinue
    }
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

$localSha = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
if ((Read-Utf8 "$archive.sha256").Trim() -cne "$localSha  $packageName.zip") {
    throw "打包后的 SHA-256 或文件名不符，已取消发布"
}
if ([version]$version -ge [version]'4.0.0') {
    # 旧版安装器只复制顶层目录的内容。发布前拦截平铺压缩包、旧 Python 包和额外文件。
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($archive)
    try {
        $expected = @('IMM-Pan-Auto.exe','IMM-Core.exe','IMM-Login.exe','update.exe') |
            ForEach-Object { "$packageName/$_" }
        $actual = @($zip.Entries | ForEach-Object { $_.FullName.Replace('\','/') })
        if ($actual.Count -ne 4 -or (Compare-Object $expected $actual -CaseSensitive)) {
            throw "原生安装包必须包含一层同名目录和四个程序"
        }
    } finally {
        $zip.Dispose()
    }
}

if (-not $Notes) {
    $Notes = Get-LatestReleaseNotes (Join-Path $root 'RELEASE_NOTES.md')
}

if (-not $New) {
    $previous = (Get-OnlineManifest).version.TrimStart('v','V')
    if ([version]$previous -ge [version]$version) {
        throw "线上版本已经是 $previous，不允许重复发布或降级到 $version"
    }
    Write-Host "==> 线上版本 $previous -> $version" -ForegroundColor Cyan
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
$manifest = Get-OnlineManifest
if ($manifest.version -ne $version) {
    throw "清单直链版本号不对：期望 $version，实际 $($manifest.version)"
}
Write-Host "  [OK] update.json -> v$($manifest.version)" -ForegroundColor Green

$headerFile = [IO.Path]::GetTempFileName()
try {
    & curl.exe -fsSL --max-time 30 -r 0-3 -o $headerFile $manifest.archive_url
    if ($LASTEXITCODE -ne 0) { throw "读取压缩包头失败" }
    $hdrBytes = [IO.File]::ReadAllBytes($headerFile)
} finally {
    Remove-Item -LiteralPath $headerFile -Force -ErrorAction SilentlyContinue
}
if ($hdrBytes.Length -lt 2 -or $hdrBytes[0] -ne 0x50 -or $hdrBytes[1] -ne 0x4B) {
    throw "archive_url 前两字节不是 PK（不是有效 zip）：$($manifest.archive_url)"
}
Write-Host "  [OK] archive_url -> PK zip 头正常" -ForegroundColor Green

$remoteShaRaw = ((& curl.exe -fsSL --max-time 30 $manifest.checksum_url) -join '').Trim()
$remoteSha = ($remoteShaRaw -split '\s+')[0].ToLowerInvariant()
if ($remoteSha -ne $localSha) {
    throw "checksum_url 与本地包 SHA-256 不一致：远端 $remoteSha vs 本地 $localSha"
}
Write-Host "  [OK] checksum_url -> SHA256 一致 ($localSha)" -ForegroundColor Green
