# Builds and installs the real Chromium (CEF 156, proprietary_codecs=false) OSR Sidecar on Windows
# into "$env:LOCALAPPDATA\Pigcode\browser-engine\current".
param([string]$Destination)
$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$InstallDir = if ($Destination) { $Destination } else { Join-Path $env:LOCALAPPDATA "Pigcode\browser-engine\current" }

Write-Host "Building pigcode-cef-engine (--release)..."
Push-Location $RootDir
try {
    cargo build --locked --target-dir target --release --bin pigcode-cef-engine
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to build the CEF metadata executable (exit $LASTEXITCODE)"
    }
    cargo rustc --locked --target-dir target --release --lib --crate-type cdylib
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to build the CEF bootstrap client DLL (exit $LASTEXITCODE)"
    }
} finally {
    Pop-Location
}

$BinPath = Join-Path $RootDir "target\release\pigcode-cef-engine.exe"
$CefDir = (& $BinPath --print-cef-dir).Trim()
if (-not $CefDir -or -not (Test-Path $CefDir)) {
    throw "CEF runtime directory not found (got '$CefDir')"
}
python (Join-Path $RootDir "scripts/stage-runtime.py") windows $CefDir (Split-Path -Parent $BinPath) $InstallDir
if ($LASTEXITCODE -ne 0) { throw "Failed to stage the CEF distribution" }
Write-Host "Installed CEF OSR engine: $InstallDir"
