#!/usr/bin/env python3
"""Generates `latest.json` release manifest from merged `SHA256SUMS.txt`.

Format consumed by Pigcode Desktop self-updater (`apps/desktop/src/app_update.rs`):
{
  "version": "0.1.0",
  "tag": "v0.1.0",
  "publishedAt": "<ISO-8601 UTC>",
  "notesUrl": "https://github.com/pigcode/pigcode/releases/tag/v0.1.0",
  "assets": {
    "aarch64-apple-darwin": { "fileName": "...", "url": "...", "sha256": "..." },
    "x86_64-unknown-linux-gnu": { "fileName": "...", "url": "...", "sha256": "..." },
    "x86_64-pc-windows-msvc": { "fileName": "...", "url": "...", "sha256": "..." }
  }
}
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import pathlib
import sys

TARGETS = (
    "aarch64-apple-darwin",
    "x86_64-unknown-linux-gnu",
    "x86_64-pc-windows-msvc",
)

# Preferred desktop archive extensions per target (signed .dmg preferred on macOS when present).
PREFERRED_EXTS = {
    "aarch64-apple-darwin": (".dmg", ".tar.gz"),
    "x86_64-unknown-linux-gnu": (".tar.gz",),
    "x86_64-pc-windows-msvc": (".zip",),
}


def parse_sha256sums(path: pathlib.Path) -> dict[str, str]:
    checksums: dict[str, str] = {}
    for line_no, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
        line = raw.strip()
        if not line:
            continue
        parts = line.split(None, 1)
        if len(parts) != 2:
            raise ValueError(f"{path}:{line_no}: malformed checksum line: {raw!r}")
        digest = parts[0].strip().lower()
        file_name = parts[1].strip().lstrip("*")
        if len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest):
            raise ValueError(f"{path}:{line_no}: invalid sha256 digest: {digest!r}")
        checksums[file_name] = digest
    return checksums


def build_manifest(
    *,
    tag: str,
    repo: str,
    checksums: dict[str, str],
    published_at: str | None = None,
) -> dict[str, object]:
    version = tag[1:] if tag.startswith("v") else tag
    timestamp = published_at or (
        dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    )
    base_download = f"https://github.com/{repo}/releases/download/{tag}"
    notes_url = f"https://github.com/{repo}/releases/tag/{tag}"

    assets: dict[str, dict[str, str]] = {}
    for target in TARGETS:
        chosen: str | None = None
        for ext in PREFERRED_EXTS[target]:
            candidate = f"pigcode-desktop-{tag}-{target}{ext}"
            if candidate in checksums:
                chosen = candidate
                break
        if chosen is not None:
            assets[target] = {
                "fileName": chosen,
                "url": f"{base_download}/{chosen}",
                "sha256": checksums[chosen],
            }

    return {
        "version": version,
        "tag": tag,
        "publishedAt": timestamp,
        "notesUrl": notes_url,
        "assets": assets,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Generate Pigcode latest.json manifest")
    parser.add_argument("--tag", required=True, help="Release tag (e.g. v0.1.0)")
    parser.add_argument(
        "--repo",
        default="pigcode/pigcode",
        help="GitHub repository slug (default: pigcode/pigcode)",
    )
    parser.add_argument(
        "--checksums",
        required=True,
        type=pathlib.Path,
        help="Path to merged SHA256SUMS.txt",
    )
    parser.add_argument(
        "--output",
        required=True,
        type=pathlib.Path,
        help="Output path for latest.json",
    )
    parser.add_argument(
        "--published-at",
        default=None,
        help="Optional explicit ISO-8601 UTC timestamp (defaults to current UTC time)",
    )
    args = parser.parse_args(argv)

    checksums = parse_sha256sums(args.checksums)
    manifest = build_manifest(
        tag=args.tag,
        repo=args.repo,
        checksums=checksums,
        published_at=args.published_at,
    )
    if not manifest["assets"]:
        print("generate-latest-manifest.py: no desktop assets matched SHA256SUMS", file=sys.stderr)
        return 1

    args.output.write_text(
        json.dumps(manifest, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )
    print(f"Wrote {args.output} ({len(manifest['assets'])} target assets)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
