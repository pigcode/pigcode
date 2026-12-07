"""Stage the native CEF distribution and the matching Pigcode helper binaries."""
import argparse
import shutil
import subprocess
import sys
from pathlib import Path

def stage(platform, sdk, binaries, destination):
    destination.mkdir(parents=True, exist_ok=True)
    files = {f: sdk / f for f in (
        "icudtl.dat", "v8_context_snapshot.bin", "resources.pak",
        "chrome_100_percent.pak", "chrome_200_percent.pak", "CREDITS.html",
        "locales/en-US.pak", "locales/zh-CN.pak",
    )}
    if platform == "windows":
        files.update({"pigcode-cef-engine.exe": sdk / "bootstrap.exe",
                      "pigcode-cef-engine.dll": binaries / "pigcode_cef_engine.dll",
                      "libcef.dll": sdk / "libcef.dll", "chrome_elf.dll": sdk / "chrome_elf.dll"})
        libraries = sdk.glob("*.dll")
    else:
        files.update({name: binaries / name for name in ("pigcode-cef-engine", "pigcode-cef-engine-helper")})
        files["libcef.so"] = sdk / "libcef.so"
        files["chrome-sandbox"] = sdk / "chrome-sandbox"
        libraries = sdk.glob("*.so*")
    for source in [*libraries, sdk / "vk_swiftshader_icd.json"]:
        if source.is_file():
            files[source.name] = source
    cef_license = sdk / "LICENSE.txt"
    if not cef_license.is_file():
        cef_license = Path(__file__).resolve().parents[1] / "THIRD_PARTY_CEF_LICENSE.txt"
    files["CEF_LICENSE.txt"] = cef_license
    for name, source in files.items():
        if not source.is_file():
            raise FileNotFoundError(f"CEF distribution is missing {source}")
        target = destination / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, target)
        if platform == "linux" and sys.platform.startswith("linux") and ".so" in name:
            subprocess.run(["strip", "--strip-unneeded", target], check=True)

if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("platform", choices=["linux", "windows"])
    for argument in ("sdk", "binaries", "destination"):
        parser.add_argument(argument, type=Path)
    options = parser.parse_args()
    stage(options.platform, options.sdk, options.binaries, options.destination)
