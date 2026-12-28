# Optional local voice models for a runtime that already contains Sherpa-ONNX, Silero and Zipformer.
param([string]$ModelDir = (Join-Path $PSScriptRoot '..\..\runtime\models'))
$ErrorActionPreference = 'Stop'
$root = (New-Item -ItemType Directory -Path $ModelDir -Force).FullName
$releases = 'https://github.com/k2-fsa/sherpa-onnx/releases/download'

function Install-VoiceAsset([string]$Name, [string]$Url, [string]$Sha256) {
    $target = Join-Path $root $Name
    if (Test-Path -LiteralPath $target) {
        if ((Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash -ne $Sha256) {
            throw "Checksum mismatch for $target. Existing file preserved."
        }
    } else {
        $temp = Join-Path $root ([System.IO.Path]::GetRandomFileName())
        try {
            Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile $temp
            if ((Get-FileHash -LiteralPath $temp -Algorithm SHA256).Hash -ne $Sha256) {
                throw "Unexpected download for $Name"
            }
            Move-Item -LiteralPath $temp -Destination $target
        } finally {
            if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp }
        }
    }
    Write-Output "Verified $Name"
}

Install-VoiceAsset 'GTCRN-LICENSE.txt' 'https://raw.githubusercontent.com/Xiaobin-Rong/gtcrn/main/LICENSE' 'C467165E5860B4A7494EF4A6E2788E4115D95B5B8989BB5F86287089ADDDF794'
Install-VoiceAsset '3D-Speaker-LICENSE.txt' 'https://raw.githubusercontent.com/modelscope/3D-Speaker/main/LICENSE' 'C71D239DF91726FC519C6EB72D318EC65820627232B2F796219E87DCF35D0AB4'
Install-VoiceAsset 'gtcrn_simple.onnx' "$releases/speech-enhancement-models/gtcrn_simple.onnx" 'E77603AC0C23DAC3227DD2D7135B3A585CBEE2679048AECFA886657D3AE1B534'
$speaker = '3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx'
Install-VoiceAsset $speaker "$releases/speaker-recongition-models/$speaker" 'E6AF4D4C444F3DAB01D991BB9B7D5AF98EB979E329F6C8880A19D5553561ED25'
