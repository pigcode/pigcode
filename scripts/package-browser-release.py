"""Build relocatable Linux/Windows release archives with their Chromium runtime."""
import argparse
import hashlib
import shutil
import re
import subprocess
import sys
import tarfile
import zipfile
from pathlib import Path
from tempfile import TemporaryDirectory

def debian_package(options, stage):
    arch = {"x86_64":"amd64", "aarch64":"arm64"}[options.target.split("-")[0]]
    version = options.version.removeprefix("v")
    if not re.fullmatch(r"[0-9][A-Za-z0-9.+~-]*", version):
        version = "0~" + re.sub(r"[^A-Za-z0-9.+~-]", ".", version)
    with TemporaryDirectory() as temp:
        tree = Path(temp)
        program = tree / "opt/pigcode"
        shutil.copytree(stage, program)
        (program / "browser-engine/chrome-sandbox").chmod(0o4755)
        commands = tree / "usr/bin"
        commands.mkdir(parents=True)
        for exe in ("pigcode", "pigcode-desktop"):
            (commands / exe).symlink_to("/opt/pigcode/" + exe)
        apps = tree / "usr/share/applications"
        apps.mkdir(parents=True)
        shutil.copy2(program / "pigcode.desktop", apps)
        control = tree / "DEBIAN"
        control.mkdir()
        (control / "control").write_text(
            f"Package: pigcode-desktop\nVersion: {version}\nArchitecture: {arch}\n"
            "Maintainer: Pigcode Contributors\n"
            "Depends: libc6, libnss3, libxkbcommon0, libxkbcommon-x11-0, libasound2t64 | libasound2, "
            "libgbm1, libx11-6, libatk-bridge2.0-0t64 | libatk-bridge2.0-0, libgtk-3-0t64 | libgtk-3-0\n"
            "Description: Pigcode desktop, CLI and sandboxed Chromium runtime\n", encoding="utf-8")
        deb = options.dist_dir / f"pigcode-desktop-{options.version}-{options.target}.deb"
        subprocess.run(["dpkg-deb", "-Zgzip", "-z3", "--root-owner-group", "--build", tree, deb], check=True)
        return deb

def checksum(path):
    with path.open("rb") as stream:
        sha = hashlib.sha256()
        for chunk in iter(lambda: stream.read(1024*1024), b""):
            sha.update(chunk)
    return f"{sha.hexdigest()}  {path.name}\n"

def package(options):
    windows = "windows" in options.target
    ext = ".exe" if windows else ""
    options.dist_dir.mkdir(parents=True, exist_ok=True)
    checksums = []
    for kind in ("desktop", "cli"):
        name = f"pigcode-{kind}-{options.version}-{options.target}"
        archive = options.dist_dir / (name + (".zip" if windows else ".tar.gz"))
        with TemporaryDirectory() as tmp:
            root = Path(tmp) / name
            root.mkdir()
            for exe in (["pigcode", "pigcode-desktop"] if kind == "desktop" else ["pigcode"]):
                shutil.copy2(options.bin_dir / (exe + ext), root / (exe + ext))
            shutil.copytree(options.cef_dir, root / "browser-engine")
            if not (root / "browser-engine" / ("pigcode-cef-engine" + ext)).is_file():
                raise FileNotFoundError("Missing packaged CEF engine")
            for doc in ("LICENSE", "README.md"):
                shutil.copy2(Path(__file__).resolve().parents[1] / doc, root)
            if not windows and kind == "desktop":
                (root / "pigcode.desktop").write_text("[Desktop Entry]\nName=Pigcode\nExec=pigcode-desktop\nTerminal=false\nType=Application\nCategories=Development;IDE;\n", encoding="utf-8")
            if not windows and kind == "desktop" and sys.platform.startswith("linux"):
                checksums.append(checksum(debian_package(options, root)))
            if windows:
                with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED, compresslevel=5) as packed:
                    for entry in sorted(root.rglob("*")):
                        if entry.is_file():
                            packed.write(entry, entry.relative_to(tmp))
            else:
                with tarfile.open(archive, "w:gz", compresslevel=5) as packed:
                    packed.add(root, arcname=name)
        checksums.append(checksum(archive))
    (options.dist_dir / f"SHA256SUMS-{options.target}.txt").write_text("".join(checksums), encoding="utf-8")

if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    for name in ("version", "target"):
        parser.add_argument("--"+name, required=True)
    for name in ("bin-dir", "cef-dir", "dist-dir"):
        parser.add_argument("--"+name, required=True, type=Path)
    package(parser.parse_args())
