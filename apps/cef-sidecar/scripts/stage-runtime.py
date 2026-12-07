"""Stage the native CEF distribution and the matching Pigcode helper binaries."""
import argparse
import json
import shutil
import subprocess
import sys
from pathlib import Path


def extract_cef_dir(jsonl_path: Path) -> str:
    found = ""
    with jsonl_path.open("r", encoding="utf-8-sig") as stream:
        for line in stream:
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                continue
            if msg.get("reason") != "build-script-executed":
                continue
            for pair in msg.get("env", []):
                if isinstance(pair, list) and len(pair) == 2 and pair[0] == "PIGCODE_CEF_DIR" and pair[1]:
                    found = str(pair[1])
    if not found:
        raise RuntimeError(f"PIGCODE_CEF_DIR not found in Cargo JSON log: {jsonl_path}")
    return found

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
    if len(sys.argv) == 3 and sys.argv[1] == "--extract-cef-dir":
        print(extract_cef_dir(Path(sys.argv[2])))
        sys.exit(0)
    parser = argparse.ArgumentParser()
    parser.add_argument("platform", choices=["linux", "windows"])
    for argument in ("sdk", "binaries", "destination"):
        parser.add_argument(argument, type=Path)
    options = parser.parse_args()
    stage(options.platform, options.sdk, options.binaries, options.destination)
