[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "Programs\awoo"),
    [switch]$PurgeData,
    [switch]$KeepAutostart
)

$ErrorActionPreference = "Stop"

# Stop running processes first so executable files are unlocked
$running = Get-Process -Name "awoo", "dictator-app" -ErrorAction SilentlyContinue
if ($running) {
    Write-Host "Stopping running awoo process..."
    $running | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 400
}

# Remove Start Menu shortcut
$shortcutPath = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\awoo.lnk"
if (Test-Path -LiteralPath $shortcutPath) {
    Remove-Item -LiteralPath $shortcutPath -Force -ErrorAction SilentlyContinue
    Write-Host "Removed Start Menu shortcut."
}

# Remove Windows Uninstall registry entry
$uninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\awoo"
if (Test-Path -LiteralPath $uninstallKey) {
    Remove-Item -LiteralPath $uninstallKey -Recurse -Force -ErrorAction SilentlyContinue
    Write-Host "Removed Uninstall registry entry."
}

# Remove Windows Run autostart entry unless kept
if (-not $KeepAutostart) {
    $runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
    if (Test-Path -LiteralPath $runKey) {
        $prop = Get-ItemProperty -Path $runKey -Name "Dictator" -ErrorAction SilentlyContinue
        if ($null -ne $prop) {
            Remove-ItemProperty -Path $runKey -Name "Dictator" -ErrorAction SilentlyContinue
            Write-Host "Removed Windows autostart entry."
        }
    }
}

# Remove install folder from user PATH
if (-not [string]::IsNullOrWhiteSpace($InstallDir)) {
    $normTarget = $InstallDir.Trim().TrimEnd('\').ToLowerInvariant()
    $currentUserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if ($currentUserPath) {
        $kept = @($currentUserPath -split ';' | Where-Object {
            (-not [string]::IsNullOrWhiteSpace($_)) -and ($_.Trim().TrimEnd('\').ToLowerInvariant() -ne $normTarget)
        })
        $newPath = $kept -join ';'
        if ($newPath -ne $currentUserPath) {
            [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
            Write-Host "Removed $InstallDir from user PATH."
        }
    }
}

# Remove installation directory (handle self-removal if running from inside $InstallDir)
if ((-not [string]::IsNullOrWhiteSpace($InstallDir)) -and (Test-Path -LiteralPath $InstallDir)) {
    $fullInstall = [System.IO.Path]::GetFullPath($InstallDir).TrimEnd('\')
    $runningFromInstallDir = $false
    if ($PSCommandPath) {
        $fullSelf = [System.IO.Path]::GetFullPath($PSCommandPath)
        if ($fullSelf.StartsWith($fullInstall + "\", [System.StringComparison]::OrdinalIgnoreCase)) {
            $runningFromInstallDir = $true
        }
    }

    if ($runningFromInstallDir) {
        Get-ChildItem -LiteralPath $fullInstall -Force | Where-Object {
            [System.IO.Path]::GetFullPath($_.FullName) -ine [System.IO.Path]::GetFullPath($PSCommandPath)
        } | Remove-Item -Recurse -Force -ErrorAction SilentlyContinue

        $escapedDir = $fullInstall.Replace("'", "''")
        Start-Process -FilePath "powershell.exe" -WindowStyle Hidden -ArgumentList @(
            "-NoProfile",
            "-Command",
            "Start-Sleep -Milliseconds 600; Remove-Item -LiteralPath '$escapedDir' -Recurse -Force -ErrorAction SilentlyContinue"
        ) | Out-Null
    } else {
        Remove-Item -LiteralPath $fullInstall -Recurse -Force
    }
    Write-Host "Removed install directory: $fullInstall"
}

$dataDir = Join-Path $env:LOCALAPPDATA "Dictator"
if ($PurgeData) {
    if (Test-Path -LiteralPath $dataDir) {
        Remove-Item -LiteralPath $dataDir -Recurse -Force
        Write-Host "Removed user data directory: $dataDir"
    }
} elseif (Test-Path -LiteralPath $dataDir) {
    Write-Host "User config and models kept at: $dataDir (pass -PurgeData to delete)."
}

Write-Host "awoo has been uninstalled." -ForegroundColor Green
