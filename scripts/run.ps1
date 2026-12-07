[CmdletBinding()]
param(
    [switch]$Rebuild
)

$ErrorActionPreference = "Stop"

$modelsDir = Join-Path $env:LOCALAPPDATA "Dictator\models"
$asrModel = Join-Path $modelsDir "en-ru-uk.tzf"
$vadModel = Join-Path $modelsDir "silero_vad.onnx"

$modelsReady = (Test-Path -LiteralPath $asrModel) -and ((Get-Item -LiteralPath $asrModel).Length -gt 0) `
    -and (Test-Path -LiteralPath $vadModel) -and ((Get-Item -LiteralPath $vadModel).Length -gt 0)

if (-not $modelsReady) {
    Write-Host "Models not found in `"$modelsDir`". Running setup-models.ps1..."
    & "$PSScriptRoot\setup-models.ps1"
}

$targetDir = Join-Path $env:LOCALAPPDATA "dictator-target"
$appExe = Join-Path $targetDir "release\awoo.exe"

if ($Rebuild -or (-not (Test-Path -LiteralPath $appExe))) {
    & "$PSScriptRoot\build.ps1"
}

if (-not (Test-Path -LiteralPath $appExe)) {
    throw "awoo.exe not found at `"$appExe`""
}

Write-Host "Starting `"$appExe`"..."
Start-Process -FilePath "$appExe"
