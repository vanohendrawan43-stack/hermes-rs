<#
.SYNOPSIS
    Hermes-RS Installer for Windows (PowerShell 5.1+ compatible).
.DESCRIPTION
    Installs hermes.exe, hermes-acp.exe, hermes-batch.exe, and hermes-compress.exe
    either from a local release build (-FromLocal) or from GitHub Releases (-Version)
    with mandatory SHA-256 verification. Never overwrites existing .env or config.yaml.
#>
[CmdletBinding()]
param(
    [switch]$FromLocal,
    [string]$Version = "latest",
    [string]$Repo = "vanohendrawan43-stack/hermes-rs",
    [string]$InstallDir = "",
    [string]$HomeDir = "",
    [switch]$InstallService,
    [switch]$NonInteractive,
    [switch]$SkipPath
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

function Write-Warn {
    param([string]$Message)
    Write-Host "[hermes-rs] $Message" -ForegroundColor Yellow
}

function Ensure-Directory {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path)) {
        New-Item -ItemType Directory -Path $Path -Force | Out-Null
    }
}

function Add-UserPathEntry {
    param([string]$Dir)
    $normalized = $Dir.TrimEnd('\')
    $current = [Environment]::GetEnvironmentVariable("Path", "User")
    if ($null -eq $current) {
        $current = ""
    }
    $parts = @()
    foreach ($entry in ($current -split ';')) {
        $trimmed = $entry.Trim()
        if ($trimmed.Length -gt 0) {
            $parts += $trimmed
        }
    }
    $exists = $false
    foreach ($p in $parts) {
        if ($p.TrimEnd('\').Equals($normalized, [System.StringComparison]::OrdinalIgnoreCase)) {
            $exists = $true
            break
        }
    }
    if (-not $exists) {
        $parts += $normalized
        $newPath = ($parts -join ';')
        [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
        if (-not ($env:Path -like "*$normalized*")) {
            $env:Path = "$normalized;$env:Path"
        }
        Write-Ok "Added '$normalized' to User PATH."
    } else {
        Write-Info "'$normalized' is already in User PATH."
    }
}

function Verify-Sha256 {
    param(
        [string]$FilePath,
        [string]$SumsPath,
        [string]$AssetName
    )
    $expected = $null
    foreach ($line in (Get-Content -LiteralPath $SumsPath)) {
        $trimmed = $line.Trim()
        if ($trimmed.Length -eq 0) { continue }
        if ($trimmed -match '^([0-9a-fA-F]{64})\s+\*?(.+)$') {
            $hash = $Matches[1].ToLowerInvariant()
            $name = $Matches[2].Trim()
            if ($name -eq $AssetName) {
                $expected = $hash
                break
            }
        }
    }
    if ($null -eq $expected) {
        throw "SHA256 entry for '$AssetName' not found in SHA256SUMS.txt"
    }
    $actual = (Get-FileHash -LiteralPath $FilePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
        throw "SHA256 mismatch for '$AssetName'! Expected: $expected, Actual: $actual"
    }
    Write-Ok "SHA-256 verified for $AssetName."
}

function Initialize-StarterConfig {
    param(
        [string]$TargetHome,
        [bool]$Interactive
    )
    Ensure-Directory -Path $TargetHome
    $envPath = Join-Path $TargetHome ".env"
    $cfgPath = Join-Path $TargetHome "config.yaml"

    if (-not (Test-Path -LiteralPath $envPath)) {
        $providerKeyLine = "# OPENROUTER_API_KEY=sk-or-..."
        $selectedProvider = "openrouter"
        if ($Interactive) {
            Write-Host ""
            Write-Host "Select default LLM provider (press Enter to skip):" -ForegroundColor White
            Write-Host "  1) OpenRouter (OPENROUTER_API_KEY)"
            Write-Host "  2) OpenAI     (OPENAI_API_KEY)"
            Write-Host "  3) Anthropic  (ANTHROPIC_API_KEY)"
            Write-Host "  4) Ollama     (local, no API key required)"
            $choice = Read-Host "Provider [1-4]"
            switch ($choice) {
                "2" {
                    $selectedProvider = "openai"
                    $k = Read-Host "OPENAI_API_KEY (leave blank to set later)"
                    if (-not [string]::IsNullOrWhiteSpace($k)) { $providerKeyLine = "OPENAI_API_KEY=$k" } else { $providerKeyLine = "# OPENAI_API_KEY=sk-..." }
                }
                "3" {
                    $selectedProvider = "anthropic"
                    $k = Read-Host "ANTHROPIC_API_KEY (leave blank to set later)"
                    if (-not [string]::IsNullOrWhiteSpace($k)) { $providerKeyLine = "ANTHROPIC_API_KEY=$k" } else { $providerKeyLine = "# ANTHROPIC_API_KEY=sk-ant-..." }
                }
                "4" {
                    $selectedProvider = "ollama"
                    $providerKeyLine = "OLLAMA_BASE_URL=http://127.0.0.1:11434/v1"
                }
                default {
                    $selectedProvider = "openrouter"
                    $k = Read-Host "OPENROUTER_API_KEY (leave blank to set later)"
                    if (-not [string]::IsNullOrWhiteSpace($k)) { $providerKeyLine = "OPENROUTER_API_KEY=$k" }
                }
            }
        }
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        $envContent = @(
            "# Hermes-RS environment secrets (created by install.ps1)"
            "# Existing .env files are never overwritten on upgrade."
            $providerKeyLine
        ) -join "`r`n"
        [System.IO.File]::WriteAllText($envPath, $envContent + "`r`n", $utf8NoBom)
        Write-Ok "Created starter .env at $envPath"

        if (-not (Test-Path -LiteralPath $cfgPath)) {
            $cfgContent = @(
                "_config_version: 61"
                "model:"
                "  provider: $selectedProvider"
            ) -join "`r`n"
            [System.IO.File]::WriteAllText($cfgPath, $cfgContent + "`r`n", $utf8NoBom)
            Write-Ok "Created starter config.yaml at $cfgPath"
        }
    } else {
        Write-Info "Preserving existing .env at $envPath"
        if (-not (Test-Path -LiteralPath $cfgPath)) {
            $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
            $cfgContent = "_config_version: 61`r`n"
            [System.IO.File]::WriteAllText($cfgPath, $cfgContent, $utf8NoBom)
            Write-Ok "Created starter config.yaml at $cfgPath"
        } else {
            Write-Info "Preserving existing config.yaml at $cfgPath"
        }
    }
}

Write-Info "Installing Hermes-RS to '$InstallDir' (home: '$HomeDir')..."
Ensure-Directory -Path $InstallDir

if ($FromLocal) {
    $scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
    $repoRoot = Split-Path -Parent $scriptDir
    $releaseDir = Join-Path $repoRoot "target\release"
    if (-not (Test-Path -LiteralPath $releaseDir)) {
        throw "Local release directory not found at '$releaseDir'. Run 'cargo build --workspace --release' first."
    }
    foreach ($bin in $Binaries) {
        $src = Join-Path $releaseDir $bin
        if (-not (Test-Path -LiteralPath $src)) {
            throw "Expected binary '$src' not found."
        }
        Copy-Item -LiteralPath $src -Destination (Join-Path $InstallDir $bin) -Force
    }
    Write-Ok "Copied 4 release binaries from '$releaseDir'."
} else {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $tag = $Version
    if ($tag -eq "latest") {
        $apiUrl = "https://api.github.com/repos/$Repo/releases/latest"
        Write-Info "Resolving latest release from $apiUrl ..."
        $release = Invoke-RestMethod -Uri $apiUrl -Headers @{ "User-Agent" = "hermes-rs-installer" }
        $tag = $release.tag_name
    }
    if ([string]::IsNullOrWhiteSpace($tag)) {
        throw "Could not determine release tag."
    }
    $assetName = "hermes-rs-$tag-x86_64-pc-windows-msvc.zip"
    $baseUrl = "https://github.com/$Repo/releases/download/$tag"
    $tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("hermes-rs-install-" + [Guid]::NewGuid().ToString("N"))
    Ensure-Directory -Path $tmpDir
    try {
        $zipPath = Join-Path $tmpDir $assetName
        $sumsPath = Join-Path $tmpDir "SHA256SUMS.txt"
        Write-Info "Downloading $assetName ..."
        Invoke-WebRequest -Uri "$baseUrl/$assetName" -OutFile $zipPath -UseBasicParsing
        Invoke-WebRequest -Uri "$baseUrl/SHA256SUMS.txt" -OutFile $sumsPath -UseBasicParsing
        Verify-Sha256 -FilePath $zipPath -SumsPath $sumsPath -AssetName $assetName

        $extractDir = Join-Path $tmpDir "extract"
        Expand-Archive -LiteralPath $zipPath -DestinationPath $extractDir -Force
        foreach ($bin in $Binaries) {
            $found = Get-ChildItem -Path $extractDir -Filter $bin -Recurse | Select-Object -First 1
            if ($null -eq $found) {
                throw "Binary '$bin' missing from release archive '$assetName'."
            }
            Copy-Item -LiteralPath $found.FullName -Destination (Join-Path $InstallDir $bin) -Force
        }
        Write-Ok "Installed Hermes-RS $tag to '$InstallDir'."
    } finally {
        if (Test-Path -LiteralPath $tmpDir) {
            Remove-Item -LiteralPath $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

if (-not $SkipPath) {
    Add-UserPathEntry -Dir $InstallDir
} else {
    Write-Info "Skipping User PATH modification (-SkipPath)."
}

Initialize-StarterConfig -TargetHome $HomeDir -Interactive (-not $NonInteractive)

if ($InstallService) {
    $hermesExe = Join-Path $InstallDir "hermes.exe"
    Write-Info "Installing user-level background service (OnLogon, no UAC)..."
    & $hermesExe service install
    if ($LASTEXITCODE -ne 0) {
        Write-Warn "hermes service install exited with code $LASTEXITCODE."
    } else {
        Write-Ok "Background service installed."
    }
}

Write-Ok "Hermes-RS installation complete! Run 'hermes --help' or 'hermes dashboard' to begin."
