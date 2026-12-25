<#
.SYNOPSIS
    Hermes-RS Uninstaller for Windows (PowerShell 5.1+ compatible).
.DESCRIPTION
    Stops and removes the Hermes background service, deletes installed binaries,
    and cleans the User PATH entry. Preserves user data (state.db, MEMORY.md, .env,
    config.yaml) unless -PurgeData is explicitly specified.
#>
[CmdletBinding()]
param(
    [string]$InstallDir = "",
    [string]$HomeDir = "",
    [switch]$PurgeData,
    [switch]$SkipPath,
    [switch]$NonInteractive
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$Binaries = @("hermes.exe", "hermes-acp.exe", "hermes-batch.exe", "hermes-compress.exe")

if ([string]::IsNullOrWhiteSpace($InstallDir)) {
    $InstallDir = Join-Path $env:LOCALAPPDATA "hermes\bin"
}
if ([string]::IsNullOrWhiteSpace($HomeDir)) {
    $HomeDir = Join-Path $env:LOCALAPPDATA "hermes"
}

function Write-Info {
    param([string]$Message)
    Write-Host "[hermes-rs] $Message" -ForegroundColor Cyan
}

function Write-Ok {
    param([string]$Message)
    Write-Host "[hermes-rs] $Message" -ForegroundColor Green
}

function Remove-UserPathEntry {
    param([string]$Dir)
    $normalized = $Dir.TrimEnd('\')
    $current = [Environment]::GetEnvironmentVariable("Path", "User")
    if ([string]::IsNullOrEmpty($current)) {
        return
    }
    $kept = @()
    $removed = $false
    foreach ($entry in ($current -split ';')) {
        $trimmed = $entry.Trim()
        if ($trimmed.Length -eq 0) { continue }
        if ($trimmed.TrimEnd('\').Equals($normalized, [System.StringComparison]::OrdinalIgnoreCase)) {
            $removed = $true
        } else {
            $kept += $trimmed
        }
    }
    if ($removed) {
        [Environment]::SetEnvironmentVariable("Path", ($kept -join ';'), "User")
        Write-Ok "Removed '$normalized' from User PATH."
    }
}

$hermesExe = Join-Path $InstallDir "hermes.exe"
if (Test-Path -LiteralPath $hermesExe) {
    Write-Info "Stopping/removing background service (if installed)..."
    try {
        & $hermesExe service stop 2>$null | Out-Null
        & $hermesExe service uninstall 2>$null | Out-Null
    } catch {
        # Service may not be installed; continue cleanly.
    }
}

foreach ($bin in $Binaries) {
    $target = Join-Path $InstallDir $bin
    if (Test-Path -LiteralPath $target) {
        Remove-Item -LiteralPath $target -Force
        Write-Info "Removed $target"
    }
}

if (Test-Path -LiteralPath $InstallDir) {
    $remaining = @(Get-ChildItem -LiteralPath $InstallDir -Force -ErrorAction SilentlyContinue)
    if ($remaining.Count -eq 0) {
        Remove-Item -LiteralPath $InstallDir -Force
    }
}

if (-not $SkipPath) {
    Remove-UserPathEntry -Dir $InstallDir
} else {
    Write-Info "Skipping User PATH cleanup (-SkipPath)."
}

if ($PurgeData) {
    if (-not $NonInteractive) {
        $confirm = Read-Host "Purge all user data in '$HomeDir' (state.db, MEMORY.md, .env, config.yaml)? [y/N]"
        if ($confirm -ne "y" -and $confirm -ne "Y") {
            Write-Info "Aborted data purge. User data preserved at '$HomeDir'."
            exit 0
        }
    }
    if (Test-Path -LiteralPath $HomeDir) {
        Remove-Item -LiteralPath $HomeDir -Recurse -Force
        Write-Ok "Purged user data directory '$HomeDir'."
    }
} else {
    Write-Ok "Preserved user data (state.db, MEMORY.md, .env, config.yaml) at '$HomeDir'."
}

Write-Ok "Hermes-RS uninstall complete."
