"""Exercise Chromium through the CLI transported by each release archive."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import zipfile


def check_browser(cli, staging, package_root):
    home = staging / "home"
    home.mkdir()
    env = os.environ.copy()
    for key in ("CEF_PATH", "PIGCODE_CEF_DIR", "PIGCODE_CEF_ENGINE_BIN", "PIGCODE_CEF_RUNTIME_DIR",
                "LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH", "CHROME_DEVEL_SANDBOX"):
        env.pop(key, None)
    if sys.platform.startswith("linux") and "XAUTHORITY" not in env:
        authority = Path.home() / ".Xauthority"
        if authority.is_file():
            env["XAUTHORITY"] = str(authority)
    env["HOME"] = str(home)
    if os.name == "nt":
        env.update(USERPROFILE=str(home), LOCALAPPDATA=str(home / "Local"), APPDATA=str(home / "Roaming"))
    else:
        env.update(XDG_CONFIG_HOME=str(home / "config"), XDG_CACHE_HOME=str(home / "cache"), XDG_DATA_HOME=str(home / "data"))
    if sys.platform == "darwin":
        env["PIGCODE_CEF_MOCK_KEYCHAIN"] = "1"
        # Chromium hard-links the engine executable into its temporary
        # code-sign clone. Its cleanup helper can outlive a successful CLI.
        (engine,) = package_root.rglob("pigcode-cef-engine")
        links_before = engine.stat().st_nlink
    command = [str(cli), "--profile-dir", str(staging / "check-profile"), "--json", "browser-check"]
    if sys.platform.startswith("linux") and not env.get("DISPLAY") and shutil.which("xvfb-run"):
        command = ["xvfb-run", "-a", *command]
    result = subprocess.run(command, env=env, cwd=staging, stdout=subprocess.PIPE, text=True, timeout=90)
    if result.returncode:
        raise RuntimeError(f"{cli}: {result.stdout.strip()} (exit {result.returncode})")
    report = json.loads(result.stdout.strip().splitlines()[-1])
    if (report.get("javascript") is not True or report.get("javascriptDialog") is not True
            or not Path(report["engine"]).resolve().is_relative_to(package_root)):
        raise RuntimeError(f"Expected the renderer in {package_root}: {report}")
    if sys.platform == "darwin":
        deadline = time.monotonic() + 10
        while engine.stat().st_nlink > links_before:
            if time.monotonic() >= deadline:
                raise RuntimeError(f"Chromium left a code-sign clone behind after shutdown: {engine}")
            time.sleep(0.1)


@contextmanager
def unpacking_directory():
    temporary = tempfile.TemporaryDirectory(prefix="pigcode-unpacked-")
    try:
        yield Path(temporary.name).resolve()
    finally:
        # On Windows the renderer and antivirus may briefly retain a DLL handle.
        deadline = time.monotonic() + 20
        while True:
            try:
                temporary.cleanup()
                break
            except PermissionError as error:
                if os.name != "nt" or error.winerror not in (5, 32, 33) or time.monotonic() >= deadline:
                    raise
                time.sleep(0.2)


def verify(archive, install_linux=False):
    with unpacking_directory() as root:
        if archive.suffix == ".zip":
            with zipfile.ZipFile(archive) as packed:
                packed.extractall(root)
        else:
            subprocess.run(["tar", "-xf", str(archive), "-C", str(root)], check=True)
        cli = next(root.rglob("pigcode.exe" if os.name == "nt" else "pigcode"))
        package_root = root / cli.relative_to(root).parts[0]
        install_root = None
        try:
            if install_linux:
                install_root = Path(subprocess.check_output(["sudo", "mktemp", "-d", "/opt/pigcode-verify.XXXXXXXX"], text=True).strip())
                if install_root.parent != Path("/opt") or not install_root.name.startswith("pigcode-verify."):
                    raise RuntimeError("Invalid temporary installation directory")
                subprocess.run(["sudo", "cp", "-R", "--no-preserve=ownership", str(cli.parent) + "/.", install_root], check=True)
                subprocess.run(["sudo", "chmod", "-R", "go-w", install_root], check=True)
                subprocess.run(["sudo", "chmod", "755", install_root], check=True)
                subprocess.run(["sudo", "chmod", "4755", install_root / "browser-engine/chrome-sandbox"], check=True)
                cli = install_root / cli.name
            check_browser(cli, root, install_root or package_root)
        finally:
            if install_root and install_root.parent == Path("/opt") and install_root.name.startswith("pigcode-verify."):
                subprocess.run(["sudo", "rm", "-rf", "--", install_root], check=True)
        print(f"{archive.name}: packaged Chromium executed the page's click handler and answered its JavaScript prompt", flush=True)

if __name__ == "__main__":
    directory = Path(sys.argv[1]).resolve()
    archives = [p for p in directory.iterdir() if p.name.startswith(("pigcode-cli-", "pigcode-desktop-")) and p.name.endswith((".tar.gz", ".zip"))]
    if len(archives) != 2:
        raise SystemExit("Expected a desktop archive and a CLI archive for one platform")
    # Ubuntu may require Chromium's sandbox helper to be installed by root.
    installed = None
    if "--installed-linux" in sys.argv[2:]:
        installed = Path("/opt/pigcode/browser-engine/chrome-sandbox")
        assert installed.is_file() and installed.stat().st_uid == 0 and installed.stat().st_mode & 0o4000
        with tempfile.TemporaryDirectory(prefix="pigcode-deb-check-") as temporary:
            check_browser(Path("/opt/pigcode/pigcode"), Path(temporary).resolve(), Path("/opt/pigcode"))
        print("Debian package: installed Chromium executed the page's click handler and answered its JavaScript prompt", flush=True)
        subprocess.run(["xvfb-run", "-a", "bash", Path(__file__).with_name("smoke-linux-desktop.sh")], check=True)
    for archive in sorted(archives):
        verify(archive, installed is not None)
