[CmdletBinding()]
param()

$ErrorActionPreference = "Stop"

$cargoBin = Join-Path $env:USERPROFILE ".cargo\bin"
if (Test-Path -LiteralPath $cargoBin) {
    $env:PATH = "$cargoBin;$env:PATH"
}

$targetDir = Join-Path $env:LOCALAPPDATA "dictator-target"
$env:CARGO_TARGET_DIR = $targetDir

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $repoRoot
try {
    & cargo build --release -p dictator-app -p tinyasr-cli
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
}

$appExe = Join-Path $targetDir "release\awoo.exe"
$cliExe = Join-Path $targetDir "release\tinyasr-cli.exe"

if (-not (Test-Path -LiteralPath $appExe)) {
    throw "Expected binary not found: $appExe"
}

Write-Host "Built awoo.exe: $appExe"
if (Test-Path -LiteralPath $cliExe) {
    Write-Host "Built tinyasr-cli.exe:  $cliExe"
}
