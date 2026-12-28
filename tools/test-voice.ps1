# Offline integration check. Synthesizes test speech into a temporary folder, never opens a microphone.
param(
    [switch]$DebugBuild,
    [switch]$Punctuated,
    [ValidateSet('Default', 'Array', 'DJI')][string]$Device = 'Default',
    [ValidateRange(0,100)][int]$Sensitivity,
    [ValidateRange(0,100)][int]$NoiseReduction
)
$ErrorActionPreference = 'Stop'
if ($PSBoundParameters.ContainsKey('Sensitivity') -ne $PSBoundParameters.ContainsKey('NoiseReduction')) {
    throw "Specify both -Sensitivity and -NoiseReduction, or neither for device defaults."
}
$dir = Join-Path ([IO.Path]::GetTempPath()) ("sayhand-voice-test-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $dir | Out-Null
$previous = $env:SAYHAND_VOICE_FIXTURES
$oldPunct = $env:SAYHAND_TEST_PUNCT
$oldMic = $env:SAYHAND_TEST_MIC
$oldTuning = $env:SAYHAND_TEST_TUNING
Push-Location (Join-Path $PSScriptRoot '..')
try {
    $env:SAYHAND_VOICE_FIXTURES = $dir
    $env:SAYHAND_TEST_PUNCT = if ($Punctuated) { "1" } else { $null }
    $env:SAYHAND_TEST_MIC = @{ Default = "test"; Array = "麦克风阵列"; DJI = "DJI Mic Mini" }[$Device]
    $env:SAYHAND_TEST_TUNING = if ($PSBoundParameters.ContainsKey('Sensitivity')) { "$Sensitivity,$NoiseReduction" } else { $null }
    $sp = New-Object -ComObject SAPI.SpVoice
    $sp.Voice = $sp.GetVoices("Language=804").Item(0)
    function Write-TestSpeech([string]$Name, [string]$Phrase) {
        $stream = New-Object -ComObject SAPI.SpFileStream
        $stream.Format.Type = 18
        $stream.Open((Join-Path $dir "$Name.wav"), 3, $false)
        try {
            $sp.AudioOutputStream = $stream
            [void]$sp.Speak($Phrase)
        } finally { $stream.Close() }
    }
    $prompts = @("今天我会用自己的声音来操作电脑。","请帮我找一下昨天保存的文件和图片。","现在停止输入，取消并返回桌面。")
    for ($i = 0; $i -lt 3; $i++) { Write-TestSpeech "enroll$i" $prompts[$i] }
    $commands = @("打开计算器","帮我打开记事本","打开浏览器","停","停止","取消","返回","确认","把这个窗口最小化","下一页","不要发送","现在几点了")
    for ($i = 0; $i -lt 12; $i++) { Write-TestSpeech "owner$i" $commands[$i] }
    $guarded = @("小手打开计算器", "小手，帮我打开记事本", "小手确认", "小手下一页", "我和同事正在说话", "他说打开计算器", "小手停止")
    for ($i = 0; $i -lt $guarded.Count; $i++) { Write-TestSpeech "wake$i" $guarded[$i] }
    $other = New-Object -ComObject SAPI.SpObjectToken
    $other.SetId("HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Speech_OneCore\Voices\Tokens\MSTTS_V110_zhCN_KangkangM")
    $sp.Voice = $other
    for ($i = 0; $i -lt 12; $i++) { Write-TestSpeech "other$i" $commands[$i] }
    for ($i = 0; $i -lt $guarded.Count; $i++) { Write-TestSpeech "stranger$i" $guarded[$i] }
    if ((Get-FileHash "$dir\owner0.wav").Hash -eq (Get-FileHash "$dir\other0.wav").Hash) {
        throw "Two distinct Chinese Windows TTS voices are required."
    }
    $secondVoice = "HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Speech_OneCore\Voices\Tokens\MSTTS_V110_zhCN_YaoyaoM"
    if (Test-Path ("Registry::" + $secondVoice)) {
        $second = New-Object -ComObject SAPI.SpObjectToken
        $second.SetId($secondVoice)
        $sp.Voice = $second
        for ($i = 0; $i -lt 12; $i++) { Write-TestSpeech "second$i" $commands[$i] }
    }
    $buildFlags = @('--locked', '--offline', '--lib')
    if (-not $DebugBuild) { $buildFlags += '--release' }
    cargo test @buildFlags voice_owner_offline -- --ignored --nocapture
    if ($LASTEXITCODE -ne 0) { throw "Voice test failed" }
} finally {
    $env:SAYHAND_VOICE_FIXTURES = $previous
    $env:SAYHAND_TEST_PUNCT = $oldPunct
    $env:SAYHAND_TEST_MIC = $oldMic
    $env:SAYHAND_TEST_TUNING = $oldTuning
    Pop-Location
    Get-ChildItem -LiteralPath $dir -File | Remove-Item
    Remove-Item -LiteralPath $dir
}
