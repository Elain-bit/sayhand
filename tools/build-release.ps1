# One-click Windows x64 Release packager (and optional GitHub Releases publisher) for SayHand.
# Usage:
#   .\tools\build-release.ps1                           # Build & create release zip + SHA256SUMS.txt
#   .\tools\build-release.ps1 -Publish -Notes "..."     # Also publish to GitHub Releases via `gh`
[CmdletBinding()]
param(
    [string]$Version,
    [string]$OutDir,
    [string]$Repo,
    [switch]$Publish,
    [string]$Notes = "SayHand Aurora 版本更新：支持设置界面一键自动更新。"
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

if (-not $Version) {
    $cargo = Get-Content -Raw (Join-Path $root 'Cargo.toml')
    if ($cargo -match 'version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw 'Cannot parse version from Cargo.toml'
    }
}
$tag = if ($Version.StartsWith('v')) { $Version } else { "v$Version" }
$verClean = $tag.TrimStart('v')

if (-not $env:CARGO_TARGET_DIR) {
    $env:CARGO_TARGET_DIR = 'D:\sayhand-build'
}
$cmake = 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin'
if (Test-Path $cmake) { $env:PATH = "$env:USERPROFILE\.cargo\bin;$cmake;" + $env:PATH }
else { $env:PATH = "$env:USERPROFILE\.cargo\bin;" + $env:PATH }

Push-Location $root
try {
    Write-Host "=== 1/4 Building Rust release binaries ($tag) ===" -ForegroundColor Cyan
    cargo build --release --bins
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }

    $binDir = Join-Path $env:CARGO_TARGET_DIR 'release'
    Write-Host "=== 2/4 Building WPF Settings UI ===" -ForegroundColor Cyan
    & (Join-Path $root 'tools\build-settings.ps1') -OutputDir $binDir

    if (-not $OutDir) { $OutDir = Join-Path $binDir 'dist' }
    $stageName = "sayhand-$tag-windows-x64"
    $stage = Join-Path $OutDir $stageName
    $zipPath = Join-Path $OutDir "$stageName.zip"
    $shaPath = Join-Path $OutDir 'SHA256SUMS.txt'

    if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
    if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
    New-Item -ItemType Directory -Force -Path $stage | Out-Null

    Write-Host "=== 3/4 Packaging $zipPath ===" -ForegroundColor Cyan
    Copy-Item (Join-Path $binDir 'sayhand.exe') $stage -Force
    Copy-Item (Join-Path $binDir 'sayhand-app.exe') $stage -Force
    Copy-Item (Join-Path $binDir 'sayhand-settings.exe') $stage -Force
    Copy-Item (Join-Path $root 'settings\SayHand.ico') (Join-Path $stage 'sayhand.ico') -Force
    Copy-Item (Join-Path $root 'defaults') $stage -Recurse -Force
    Copy-Item (Join-Path $root 'LICENSE') $stage -Force
    Copy-Item (Join-Path $root 'README.zh-CN.md') $stage -Force

    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zipPath -CompressionLevel Optimal
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $zipPath).Hash.ToLowerInvariant()
    "$hash  $stageName.zip" | Set-Content -Encoding ASCII -Path $shaPath

    Write-Host "Packaged: $zipPath" -ForegroundColor Green
    Write-Host "SHA-256 : $hash" -ForegroundColor Green

    if ($Publish) {
        if (-not $Repo) {
            $originUrl = (git remote get-url origin 2>$null)
            if ($originUrl -match 'github\.com[:/]([^/]+/[^/.]+?)(?:\.git)?$') {
                $Repo = $Matches[1]
            } else {
                $Repo = 'Elain-bit/sayhand'
            }
        }
        Write-Host "=== 4/4 Publishing GitHub Release $tag to $Repo ===" -ForegroundColor Cyan
        gh release create $tag $zipPath $shaPath --repo $Repo --title "SayHand $tag" --notes $Notes
        if ($LASTEXITCODE -ne 0) { throw 'gh release create failed' }
        Write-Host "Published $tag to https://github.com/$Repo/releases/tag/$tag" -ForegroundColor Green
    }
} finally {
    Pop-Location
}
