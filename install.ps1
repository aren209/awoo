[CmdletBinding()]
param(
    [string]$Repo = "aren209/awoo",
    [string]$Version = "latest",
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "Programs\awoo"),
    [string]$ArchivePath = "",
    [switch]$NoLaunch,
    [switch]$NoPath,
    [switch]$NoStartMenu,
    [switch]$NoUninstallReg
)

$ErrorActionPreference = "Stop"

if (-not [Environment]::Is64BitOperatingSystem) {
    throw "awoo requires 64-bit Windows 10 or Windows 11."
}

# Ensure TLS 1.2 / 1.3 for GitHub downloads on Windows PowerShell 5.1
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12 -bor [Net.SecurityProtocolType]::Tls13
} catch {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
}

$assetName = "awoo-windows-x64.zip"
$tmpRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("awoo-install-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tmpRoot -Force | Out-Null

try {
    $zipFile = ""
    if (-not [string]::IsNullOrWhiteSpace($ArchivePath)) {
        if (-not (Test-Path -LiteralPath $ArchivePath)) {
            throw "Archive not found: $ArchivePath"
        }
        $zipFile = (Resolve-Path -LiteralPath $ArchivePath).Path
        Write-Host "Installing awoo from local archive: $zipFile"
    } else {
        if ($Version -eq "latest") {
            $baseUrl = "https://github.com/$Repo/releases/latest/download"
        } else {
            $baseUrl = "https://github.com/$Repo/releases/download/$Version"
        }
        $zipUrl = "$baseUrl/$assetName"
        $sumsUrl = "$baseUrl/SHA256SUMS.txt"
        $zipFile = Join-Path $tmpRoot $assetName
        $sumsFile = Join-Path $tmpRoot "SHA256SUMS.txt"

        Write-Host "Downloading $zipUrl ..."
        $ProgressPreference = "SilentlyContinue"
        Invoke-WebRequest -Uri $zipUrl -OutFile $zipFile -UseBasicParsing

        $expectedHash = $null
        try {
            Invoke-WebRequest -Uri $sumsUrl -OutFile $sumsFile -UseBasicParsing
            $lines = Get-Content -LiteralPath $sumsFile -ErrorAction SilentlyContinue
            foreach ($line in $lines) {
                if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
                    if ($Matches[2] -eq $assetName) {
                        $expectedHash = $Matches[1].ToLowerInvariant()
                        break
                    }
                }
            }
        } catch {
            Write-Warning "SHA256SUMS.txt not found on release; skipping checksum verification."
        }

        if ($expectedHash) {
            $actualHash = (Get-FileHash -LiteralPath $zipFile -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($actualHash -ne $expectedHash) {
                throw "SHA-256 checksum mismatch for $assetName (expected $expectedHash, got $actualHash)."
            }
            Write-Host "SHA-256 verified: $actualHash"
        }
    }

    # Stop any running instance so binaries can be replaced cleanly
    $running = Get-Process -Name "awoo", "dictator-app" -ErrorAction SilentlyContinue
    if ($running) {
        Write-Host "Stopping running awoo instance..."
        $running | Stop-Process -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 400
    }

    if (-not (Test-Path -LiteralPath $InstallDir)) {
        New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    }
    $resolvedInstallDir = (Resolve-Path -LiteralPath $InstallDir).Path

    Write-Host "Extracting to $resolvedInstallDir ..."
    Expand-Archive -LiteralPath $zipFile -DestinationPath $resolvedInstallDir -Force

    $appExe = Join-Path $resolvedInstallDir "awoo.exe"
    if (-not (Test-Path -LiteralPath $appExe)) {
        throw "Installation failed: awoo.exe was not found in $resolvedInstallDir"
    }

    # Save local uninstaller alongside binaries
    $destUninstaller = Join-Path $resolvedInstallDir "uninstall.ps1"
    $localUninstaller = if ($PSScriptRoot) { Join-Path $PSScriptRoot "uninstall.ps1" } else { "" }
    if ($localUninstaller -and (Test-Path -LiteralPath $localUninstaller)) {
        Copy-Item -LiteralPath $localUninstaller -Destination $destUninstaller -Force
    } else {
        $downloadedUninstaller = $false
        if ([string]::IsNullOrWhiteSpace($ArchivePath)) {
            try {
                $rawBranch = if ($Version -eq "latest") { "main" } else { $Version }
                $uninstUrl = "https://raw.githubusercontent.com/$Repo/$rawBranch/uninstall.ps1"
                $ProgressPreference = "SilentlyContinue"
                Invoke-WebRequest -Uri $uninstUrl -OutFile $destUninstaller -UseBasicParsing
                $downloadedUninstaller = $true
            } catch {
                $downloadedUninstaller = $false
            }
        }
        if (-not $downloadedUninstaller) {
            $fallbackUninstall = @'
param(
    [string]$InstallDir = $PSScriptRoot,
    [switch]$PurgeData,
    [switch]$KeepAutostart
)
$ErrorActionPreference = "SilentlyContinue"
Get-Process -Name "awoo", "dictator-app" | Stop-Process -Force
Start-Sleep -Milliseconds 350
$lnk = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\awoo.lnk"
if (Test-Path -LiteralPath $lnk) { Remove-Item -LiteralPath $lnk -Force }
$regUninst = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\awoo"
if (Test-Path -LiteralPath $regUninst) { Remove-Item -LiteralPath $regUninst -Recurse -Force }
if (-not $KeepAutostart) {
    Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "Dictator" -ErrorAction SilentlyContinue
}
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
if ($userPath) {
    $normTarget = $InstallDir.TrimEnd('\').ToLowerInvariant()
    $kept = @($userPath -split ';' | Where-Object { $_ -and ($_.Trim().TrimEnd('\').ToLowerInvariant() -ne $normTarget) })
    [Environment]::SetEnvironmentVariable("Path", ($kept -join ';'), "User")
}
if ($PurgeData) {
    $dataDir = Join-Path $env:LOCALAPPDATA "Dictator"
    if (Test-Path -LiteralPath $dataDir) { Remove-Item -LiteralPath $dataDir -Recurse -Force }
}
if (Test-Path -LiteralPath $InstallDir) {
    $selfDir = [System.IO.Path]::GetFullPath($InstallDir).TrimEnd('\')
    Start-Process -FilePath "powershell.exe" -WindowStyle Hidden -ArgumentList @("-NoProfile", "-Command", "Start-Sleep -Milliseconds 600; Remove-Item -LiteralPath '$selfDir' -Recurse -Force -ErrorAction SilentlyContinue")
}
'@
            Set-Content -LiteralPath $destUninstaller -Value $fallbackUninstall -Encoding ascii
        }
    }

    # Add install folder to user PATH (and current session)
    if (-not $NoPath) {
        $normInstall = $resolvedInstallDir.TrimEnd('\').ToLowerInvariant()
        $currentUserPath = [Environment]::GetEnvironmentVariable("Path", "User")
        $entries = @()
        if ($currentUserPath) {
            $entries = @($currentUserPath -split ';' | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
        }
        $alreadyInPath = $false
        foreach ($entry in $entries) {
            if ($entry.Trim().TrimEnd('\').ToLowerInvariant() -eq $normInstall) {
                $alreadyInPath = $true
                break
            }
        }
        if (-not $alreadyInPath) {
            $newUserPath = (@($entries + $resolvedInstallDir)) -join ';'
            [Environment]::SetEnvironmentVariable("Path", $newUserPath, "User")
            Write-Host "Added $resolvedInstallDir to user PATH."
        }
        if (($env:PATH -split ';') -notcontains $resolvedInstallDir) {
            $env:PATH = "$resolvedInstallDir;$env:PATH"
        }
    }

    # Create Start Menu shortcut
    if (-not $NoStartMenu) {
        try {
            $startPrograms = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
            if (-not (Test-Path -LiteralPath $startPrograms)) {
                New-Item -ItemType Directory -Path $startPrograms -Force | Out-Null
            }
            $shortcutPath = Join-Path $startPrograms "awoo.lnk"
            $wshell = New-Object -ComObject WScript.Shell
            $shortcut = $wshell.CreateShortcut($shortcutPath)
            $shortcut.TargetPath = $appExe
            $shortcut.WorkingDirectory = $resolvedInstallDir
            $shortcut.IconLocation = "$appExe,0"
            $shortcut.Description = "awoo - Offline Voice Dictation for Windows"
            $shortcut.Save()
        } catch {
            Write-Warning "Could not create Start Menu shortcut: $_"
        }
    }

    # Register Windows per-user Uninstall entry
    if (-not $NoUninstallReg) {
        $regKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\awoo"
        New-Item -Path $regKey -Force | Out-Null
        Set-ItemProperty -Path $regKey -Name "DisplayName" -Value "awoo"
        Set-ItemProperty -Path $regKey -Name "DisplayIcon" -Value $appExe
        Set-ItemProperty -Path $regKey -Name "InstallLocation" -Value $resolvedInstallDir
        Set-ItemProperty -Path $regKey -Name "Publisher" -Value "awoo"
        Set-ItemProperty -Path $regKey -Name "UninstallString" -Value "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$destUninstaller`""
        Set-ItemProperty -Path $regKey -Name "NoModify" -Type DWord -Value 1
        Set-ItemProperty -Path $regKey -Name "NoRepair" -Type DWord -Value 1
        if ($Version -ne "latest") {
            Set-ItemProperty -Path $regKey -Name "DisplayVersion" -Value ($Version.TrimStart('v'))
        }
    }

    Write-Host ""
    Write-Host "awoo installed to: $resolvedInstallDir" -ForegroundColor Green

    if (-not $NoLaunch) {
        Write-Host "Starting awoo..."
        Start-Process -FilePath $appExe -WorkingDirectory $resolvedInstallDir
    }
} finally {
    if (Test-Path -LiteralPath $tmpRoot) {
        Remove-Item -LiteralPath $tmpRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}
