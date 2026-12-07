[CmdletBinding()]
param(
    [string]$ModelsDir = (Join-Path $env:LOCALAPPDATA "Dictator\models"),
    [switch]$Force
)

$ErrorActionPreference = "Stop"

$models = @(
    @{
        Name = "en-ru-uk.tzf"
        Url  = "https://raw.githubusercontent.com/dkaraush/tinyasr/main/models/en-ru-uk.tzf.gz"
    },
    @{
        Name = "silero_vad.onnx"
        Url  = "https://raw.githubusercontent.com/dkaraush/tinyasr/main/models/silero_vad.onnx.gz"
    }
)

if (-not (Test-Path -LiteralPath $ModelsDir)) {
    New-Item -ItemType Directory -Path $ModelsDir -Force | Out-Null
}

$resolvedDir = (Resolve-Path -LiteralPath $ModelsDir).Path
Write-Host "Models directory: $resolvedDir"

# Ensure TLS 1.2+ for GitHub raw downloads
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12 -bor [Net.SecurityProtocolType]::Tls13

foreach ($item in $models) {
    $destPath = Join-Path $resolvedDir $item.Name
    if ((Test-Path -LiteralPath $destPath) -and (-not $Force)) {
        $existingSize = (Get-Item -LiteralPath $destPath).Length
        if ($existingSize -gt 0) {
            Write-Host "Skipping $($item.Name) (already exists, $existingSize bytes). Use -Force to re-download."
            continue
        }
    }

    $gzTmp = "$destPath.gz.tmp"
    $unpackedTmp = "$destPath.tmp"

    try {
        Remove-Item -LiteralPath $gzTmp -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $unpackedTmp -Force -ErrorAction SilentlyContinue

        Write-Host "Downloading $($item.Url)..."
        $ProgressPreference = "SilentlyContinue"
        Invoke-WebRequest -Uri $item.Url -OutFile $gzTmp -UseBasicParsing

        Write-Host "Decompressing $($item.Name)..."
        $inStream = [System.IO.File]::OpenRead($gzTmp)
        try {
            $gzipStream = New-Object System.IO.Compression.GZipStream($inStream, [System.IO.Compression.CompressionMode]::Decompress)
            try {
                $outStream = [System.IO.File]::Create($unpackedTmp)
                try {
                    $gzipStream.CopyTo($outStream)
                } finally {
                    $outStream.Dispose()
                }
            } finally {
                $gzipStream.Dispose()
            }
        } finally {
            $inStream.Dispose()
        }

        $unpackedSize = (Get-Item -LiteralPath $unpackedTmp).Length
        if ($unpackedSize -le 0) {
            throw "Decompressed file '$unpackedTmp' is empty."
        }

        Move-Item -LiteralPath $unpackedTmp -Destination $destPath -Force
        Write-Host "Ready: $destPath ($unpackedSize bytes)"
    } finally {
        Remove-Item -LiteralPath $gzTmp -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $unpackedTmp -Force -ErrorAction SilentlyContinue
    }
}
