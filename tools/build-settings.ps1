# Build the standalone WPF client using the Windows .NET Framework toolchain.
[CmdletBinding()]
param([string]$OutputDir, [switch]$Preview, [string]$SmokeConfig)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (!$OutputDir) {
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
    $OutputDir = Join-Path $target 'release'
}
$fw = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319'
$csc = Join-Path $fw 'csc.exe'
if (!(Test-Path -LiteralPath $csc)) { throw 'The Windows .NET Framework compiler is required.' }
New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
$OutputDir = (Resolve-Path -LiteralPath $OutputDir).Path
$source = Join-Path $root 'settings'
$flags = @('/nologo','/optimize+','/platform:x64','/codepage:65001','/r:System.dll','/r:System.Core.dll','/r:System.Xaml.dll','/r:System.Web.Extensions.dll',
    "/r:$fw\WPF\WindowsBase.dll","/r:$fw\WPF\PresentationCore.dll","/r:$fw\WPF\PresentationFramework.dll","/resource:$source\Panel.xaml,Panel.xaml",
    "/win32icon:$source\SayHand.ico","/resource:$source\SayHand.ico,SayHand.ico")
if ($Preview) {
    $out = Join-Path $OutputDir 'sayhand-settings-test.exe'
    $flags += @('/target:exe','/define:PREVIEW',"/resource:$root\defaults\settings.toml,defaults.toml")
} else {
    $out = Join-Path $OutputDir 'sayhand-settings.exe'
    $flags += '/target:winexe'
}
& $csc @flags "/out:$out" "$source\Panel.cs"
if ($LASTEXITCODE -ne 0) { throw 'Compiling settings failed' }
if ($Preview) {
    $images = Join-Path $OutputDir 'panel-preview'
    & $out $images
    if ($LASTEXITCODE -ne 0) { throw 'Panel layout checks failed' }
    if ($SmokeConfig) {
        & $out --save-test $images
        if ($LASTEXITCODE -ne 0) { throw 'Saving temporary preferences failed' }
        & $out --smoke (Resolve-Path -LiteralPath $SmokeConfig).Path $images
        if ($LASTEXITCODE -ne 0) { throw 'Backend integration failed' }
    }
}
Write-Output $out
