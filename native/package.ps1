[CmdletBinding()]
param([switch]$SkipTests, [switch]$SkipBuild)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$version = [IO.File]::ReadAllText((Join-Path $repo 'VERSION')).Trim()
if ($version -notmatch '^\d+\.\d+\.\d+$' -or [version]$version -lt [version]'4.0.0') {
    throw "Expected a native release version (4.0.0 or newer), got: $version"
}
$package = "IMM-Pan-Auto-v$version-portable"
$dest = Join-Path $repo "dist\$package"
$zip = "$dest.zip"
foreach ($path in @($dest, $zip, "$zip.sha256")) {
    if (Test-Path -LiteralPath $path) { throw "Release output already exists: $path. Use a new version." }
}
$stage = Join-Path $repo ("dist\.native-" + [guid]::NewGuid().ToString("N"))
$folder = Join-Path $stage $package
Push-Location $PSScriptRoot
try {
    # Cargo picks up .cargo/config.toml here, including the static MSVC runtime.
    if (-not $SkipTests) {
        cargo test --release --locked
        if ($LASTEXITCODE) { throw "Cargo tests failed" }
    }
    if (-not $SkipBuild) {
        cargo build --release --bins --locked
        if ($LASTEXITCODE) { throw "Cargo build failed" }
    }
    New-Item -Path $folder -ItemType Directory -Force | Out-Null
    foreach ($name in @("IMM-Pan-Auto.exe","IMM-Core.exe","IMM-Login.exe","update.exe")) {
        $file = Get-Item -LiteralPath (Join-Path $PSScriptRoot "target\release\$name")
        $v = $file.VersionInfo
        $numeric = "$($v.FileMajorPart).$($v.FileMinorPart).$($v.FileBuildPart)"
        if ($v.FileVersion -ne $version -or $numeric -ne $version -or $v.FilePrivatePart -ne 0) {
            throw "Wrong file version: $name"
        }
        Copy-Item -LiteralPath $file.FullName -Destination $folder
    }
    # V3's installer copies the contents of each top-level directory. A flat ZIP
    # makes it silently restart the old application without installing any files.
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = Join-Path $stage "$package.zip"
    [IO.Compression.ZipFile]::CreateFromDirectory($folder, $archive, [IO.Compression.CompressionLevel]::Optimal, $true)
    $hash = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText("$archive.sha256", "$hash  $package.zip", [Text.Encoding]::ASCII)
    [IO.Directory]::Move($folder, $dest)
    [IO.File]::Move($archive, $zip)
    [IO.File]::Move("$archive.sha256", "$zip.sha256")
    Write-Host "$zip  $hash"
} finally {
    Pop-Location
    if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
}
