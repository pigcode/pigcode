# Builds and installs the real Chromium (CEF 156, proprietary_codecs=false) OSR Sidecar on Windows
# into "$env:LOCALAPPDATA\Pigcode\browser-engine\current".
$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$InstallDir = Join-Path $env:LOCALAPPDATA "Pigcode\browser-engine\current"

Write-Host "Building pigcode-cef-engine (--release)..."
Push-Location $RootDir
try {
    cargo build --release --bin pigcode-cef-engine
} finally {
    Pop-Location
}

$BinPath = Join-Path $RootDir "target\release\pigcode-cef-engine.exe"
$CefDir = (& $BinPath --print-cef-dir).Trim()
if (-not $CefDir -or -not (Test-Path $CefDir)) {
    throw "CEF runtime directory not found (got '$CefDir')"
}

if (Test-Path $InstallDir) {
    Remove-Item -Recurse -Force $InstallDir
}
New-Item -ItemType Directory -Force -Path (Join-Path $InstallDir "locales") | Out-Null
Copy-Item $BinPath (Join-Path $InstallDir "pigcode-cef-engine.exe")

$Files = @(
    "libcef.dll", "chrome_elf.dll", "d3dcompiler_47.dll", "libEGL.dll", "libGLESv2.dll",
    "vk_swiftshader.dll", "vk_swiftshader_icd.json", "vulkan-1.dll",
    "v8_context_snapshot.bin", "icudtl.dat",
    "chrome_100_percent.pak", "chrome_200_percent.pak", "resources.pak"
)
foreach ($f in $Files) {
    $src = Join-Path $CefDir $f
    if (Test-Path $src) {
        Copy-Item $src (Join-Path $InstallDir $f)
    }
}
foreach ($loc in @("en-US.pak", "zh-CN.pak")) {
    $src = Join-Path (Join-Path $CefDir "locales") $loc
    if (Test-Path $src) {
        Copy-Item $src (Join-Path (Join-Path $InstallDir "locales") $loc)
    }
}

Write-Host "Installed real CEF OSR engine (Windows): $(Join-Path $InstallDir 'pigcode-cef-engine.exe')"
