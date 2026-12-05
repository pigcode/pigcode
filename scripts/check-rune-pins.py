#!/usr/bin/env python3
"""Verify that all anomalyco/rune git dependencies and [patch.crates-io] entries share the exact same URL and rev."""

from __future__ import annotations

import pathlib
import sys
import tomllib

EXPECTED_PATCHES = {
    "winit",
    "sctk-adwaita",
    "parley_engine",
    "wgpu-hal",
    "naga",
    "accesskit_windows",
    "accesskit_macos",
    "accesskit_atspi_common",
    "accesskit_unix",
}

EXPECTED_RUNE_DEPS = {"rune", "rune-kit"}


def main() -> int:
    root = pathlib.Path(__file__).resolve().parent.parent
    cargo_toml = root / "Cargo.toml"
    data = tomllib.loads(cargo_toml.read_text(encoding="utf-8"))

    ws_deps = data.get("workspace", {}).get("dependencies", {})
    patches = data.get("patch", {}).get("crates-io", {})

    entries: list[tuple[str, str, str]] = []

    for name in sorted(EXPECTED_RUNE_DEPS):
        spec = ws_deps.get(name)
        if not isinstance(spec, dict) or "git" not in spec or "rev" not in spec:
            print(f"ERROR: workspace.dependencies.{name} must specify git and rev", file=sys.stderr)
            return 1
        entries.append((f"workspace.dependencies.{name}", spec["git"], spec["rev"]))

    missing_patches = EXPECTED_PATCHES - set(patches.keys())
    if missing_patches:
        print(f"ERROR: missing [patch.crates-io] entries: {sorted(missing_patches)}", file=sys.stderr)
        return 1

    for name in sorted(EXPECTED_PATCHES):
        spec = patches.get(name)
        if not isinstance(spec, dict) or "git" not in spec or "rev" not in spec:
            print(f"ERROR: patch.crates-io.{name} must specify git and rev", file=sys.stderr)
            return 1
        entries.append((f"patch.crates-io.{name}", spec["git"], spec["rev"]))

    urls = {url for _, url, _ in entries}
    revs = {rev for _, _, rev in entries}

    if len(urls) != 1:
        print(f"ERROR: mismatched Rune git URLs: {urls}", file=sys.stderr)
        return 1
    if len(revs) != 1:
        print(f"ERROR: mismatched Rune revs: {revs}", file=sys.stderr)
        for label, _, rev in entries:
            print(f"  {label} = {rev}", file=sys.stderr)
        return 1

    url = next(iter(urls))
    rev = next(iter(revs))
    if len(rev) != 40 or not all(c in "0123456789abcdef" for c in rev):
        print(f"ERROR: Rune rev must be a full 40-char lowercase git SHA, got: {rev}", file=sys.stderr)
        return 1

    print(f"OK: {len(entries)} Rune pins match ({url} @ {rev[:12]})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
