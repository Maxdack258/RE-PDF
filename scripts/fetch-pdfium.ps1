<#
.SYNOPSIS
    Downloads the official prebuilt Windows x64 pdfium.dll from bblanchon/pdfium-binaries.

.DESCRIPTION
    Fetches `pdfium-win-x64.tgz`, extracts `bin/pdfium.dll` into `vendor/pdfium/pdfium.dll`
    (gitignored), and optionally copies it next to Cargo's debug/release binaries.

.PARAMETER Version
    PDFium release tag to download (for example, `chromium/8179`), or `latest`.

.PARAMETER Destination
    Output directory for `pdfium.dll`. Defaults to `<repo-root>\vendor\pdfium`.

.PARAMETER CopyToDebug
    Copies `pdfium.dll` into `<repo-root>\target\debug`.

.PARAMETER CopyToRelease
    Copies `pdfium.dll` into `<repo-root>\target\release`.

.PARAMETER Force
    Overwrites an existing `pdfium.dll` at the destination.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts/fetch-pdfium.ps1 -CopyToDebug
#>
[CmdletBinding()]
param(
    [string]$Version = "latest",
    [string]$Destination = "",
    [switch]$CopyToDebug,
    [switch]$CopyToRelease,
    [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

# Ensure TLS 1.2 is enabled on Windows PowerShell 5.1.
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$repoRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($Destination)) {
    $Destination = Join-Path $repoRoot "vendor\pdfium"
}

$targetDll = Join-Path $Destination "pdfium.dll"
if ((Test-Path -LiteralPath $targetDll) -and (-not $Force)) {
    Write-Host "pdfium.dll already exists at '$targetDll'. Use -Force to re-download."
} else {
    if ($Version -eq "latest") {
        $downloadUrl = "https://github.com/bblanchon/pdfium-binaries/releases/latest/download/pdfium-win-x64.tgz"
    } else {
        $encodedTag = [Uri]::EscapeDataString($Version)
        $downloadUrl = "https://github.com/bblanchon/pdfium-binaries/releases/download/$encodedTag/pdfium-win-x64.tgz"
    }

    $tarCommand = Get-Command "tar.exe" -ErrorAction SilentlyContinue
    if ($null -eq $tarCommand) {
        throw "tar.exe was not found on PATH. Windows 10/11 includes tar.exe in System32."
    }

    $tempRoot = Join-Path ([IO.Path]::GetTempPath()) ("repdf-pdfium-" + [Guid]::NewGuid().ToString("N"))
    $archivePath = Join-Path $tempRoot "pdfium-win-x64.tgz"
    $extractDir = Join-Path $tempRoot "extract"

    try {
        New-Item -ItemType Directory -Path $extractDir -Force | Out-Null
        New-Item -ItemType Directory -Path $Destination -Force | Out-Null

        Write-Host "Downloading Windows x64 PDFium ($Version) from:"
        Write-Host "  $downloadUrl"
        Invoke-WebRequest -Uri $downloadUrl -OutFile $archivePath -UseBasicParsing

        Write-Host "Extracting bin/pdfium.dll..."
        & $tarCommand.Source -xzf $archivePath -C $extractDir "bin/pdfium.dll"
        if ($LASTEXITCODE -ne 0) {
            throw "tar.exe exited with code $LASTEXITCODE while extracting pdfium-win-x64.tgz."
        }

        $extractedDll = Join-Path $extractDir "bin\pdfium.dll"
        if (-not (Test-Path -LiteralPath $extractedDll)) {
            throw "Archive did not contain expected 'bin/pdfium.dll'."
        }

        Copy-Item -LiteralPath $extractedDll -Destination $targetDll -Force
        $hash = (Get-FileHash -LiteralPath $targetDll -Algorithm SHA256).Hash
        $sizeMb = [Math]::Round(((Get-Item -LiteralPath $targetDll).Length / 1MB), 2)
        Write-Host "Installed '$targetDll' ($sizeMb MB, SHA256: $hash)"
    } finally {
        if (Test-Path -LiteralPath $tempRoot) {
            Remove-Item -LiteralPath $tempRoot -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

if ($CopyToDebug) {
    $debugDir = Join-Path $repoRoot "target\debug"
    New-Item -ItemType Directory -Path $debugDir -Force | Out-Null
    Copy-Item -LiteralPath $targetDll -Destination (Join-Path $debugDir "pdfium.dll") -Force
    Write-Host "Copied pdfium.dll to '$debugDir'."
}

if ($CopyToRelease) {
    $releaseDir = Join-Path $repoRoot "target\release"
    New-Item -ItemType Directory -Path $releaseDir -Force | Out-Null
    Copy-Item -LiteralPath $targetDll -Destination (Join-Path $releaseDir "pdfium.dll") -Force
    Write-Host "Copied pdfium.dll to '$releaseDir'."
}
