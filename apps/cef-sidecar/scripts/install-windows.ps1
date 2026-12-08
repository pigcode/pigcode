# Builds and installs the real Chromium (CEF 156, proprietary_codecs=false) OSR Sidecar on Windows
# into "$env:LOCALAPPDATA\Pigcode\browser-engine\current".
param([string]$Destination)
$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$InstallDir = if ($Destination) { $Destination } else { Join-Path $env:LOCALAPPDATA "Pigcode\browser-engine\current" }

Write-Host "Building pigcode-cef-engine bootstrap client DLL (--release)..."
$BuildJson = Join-Path ([IO.Path]::GetTempPath()) ("pigcode-cef-build-" + [guid]::NewGuid().ToString("N") + ".jsonl")
Push-Location $RootDir
try {
    cargo rustc --locked --target-dir target --release --lib --crate-type cdylib --message-format=json-render-diagnostics | Out-File -FilePath $BuildJson -Encoding utf8
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to build the CEF bootstrap client DLL (exit $LASTEXITCODE)"
    }
} finally {
    Pop-Location
}

try {
    $CefDir = (python (Join-Path $RootDir "scripts/stage-runtime.py") --extract-cef-dir $BuildJson).Trim()
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to resolve CEF runtime directory from Cargo build output"
    }
} finally {
    if (Test-Path $BuildJson) {
        Remove-Item -Force $BuildJson
    }
}
if (-not $CefDir -or -not (Test-Path $CefDir)) {
    throw "CEF runtime directory not found (got '$CefDir')"
}
$ReleaseDir = Join-Path $RootDir "target\release"
python (Join-Path $RootDir "scripts/stage-runtime.py") windows $CefDir $ReleaseDir $InstallDir
if ($LASTEXITCODE -ne 0) { throw "Failed to stage the CEF distribution" }
Write-Host "Installed CEF OSR engine: $InstallDir"
