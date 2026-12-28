#!/usr/bin/env python3
"""Keep Burnstick's crate manifests synced to root Cargo.toml and verify release tags.

Root Cargo.toml is the single source of truth for the release version.
Because desktop-gui (rune patches) and appliance-tui (static musl profile)
maintain independent lockfiles, this script synchronises their manifest
versions and verifies that all manifests and any release tag match.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

MANIFESTS = (
    Path("Cargo.toml"),
    Path("desktop-gui/Cargo.toml"),
    Path("appliance-tui/Cargo.toml"),
)

VERSION_RE = re.compile(r'^(version\s*=\s*")([^"]+)(")\s*$', re.MULTILINE)
SEMVER_RE = re.compile(
    r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)"
    r"(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?"
    r"(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$"
)


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def read_package_version(manifest: Path) -> str:
    text = manifest.read_text(encoding="utf-8")
    in_package = False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("[") and stripped.endswith("]"):
            in_package = stripped == "[package]"
            continue
        if in_package:
            match = VERSION_RE.match(line)
            if match:
                return match.group(2)
    raise ValueError(f"Could not find [package] version in {manifest}")


def write_package_version(manifest: Path, new_version: str) -> bool:
    text = manifest.read_text(encoding="utf-8")
    lines = text.splitlines(keepends=True)
    in_package = False
    replaced = False
    out: list[str] = []
    for line in lines:
        stripped = line.strip()
        if stripped.startswith("[") and stripped.endswith("]"):
            in_package = stripped == "[package]"
        elif in_package and not replaced:
            match = VERSION_RE.match(line.rstrip("\r\n"))
            if match:
                ending = "\r\n" if line.endswith("\r\n") else "\n"
                if match.group(2) != new_version:
                    line = f'{match.group(1)}{new_version}{match.group(3)}{ending}'
                    replaced = True
                else:
                    return False
        out.append(line)
    if not replaced:
        raise ValueError(f"Could not find [package] version in {manifest}")
    manifest.write_text("".join(out), encoding="utf-8")
    return True


def check_versions(root: Path, expected_tag: str | None) -> int:
    versions: dict[Path, str] = {}
    for rel in MANIFESTS:
        versions[rel] = read_package_version(root / rel)

    canonical = versions[MANIFESTS[0]]
    if not SEMVER_RE.match(canonical):
        print(
            f"error: root Cargo.toml version {canonical!r} is not valid semver",
            file=sys.stderr,
        )
        return 1

    mismatches = [
        (rel, ver) for rel, ver in versions.items() if ver != canonical
    ]
    if mismatches:
        print(
            f"error: crate manifest versions do not match root Cargo.toml ({canonical}):",
            file=sys.stderr,
        )
        for rel, ver in mismatches:
            print(f"  - {rel}: {ver}", file=sys.stderr)
        print("Run `python3 scripts/sync-version.py --sync` to align them.", file=sys.stderr)
        return 1

    if expected_tag is not None:
        want = f"v{canonical}"
        if expected_tag != want:
            print(
                f"error: git tag {expected_tag!r} does not match Cargo.toml version "
                f"{canonical!r} (expected {want!r})",
                file=sys.stderr,
            )
            return 1

    print(canonical)
    return 0


def sync_versions(root: Path, target_version: str | None, refresh_locks: bool) -> int:
    version = target_version or read_package_version(root / MANIFESTS[0])
    if not SEMVER_RE.match(version):
        print(f"error: {version!r} is not valid semver", file=sys.stderr)
        return 1

    for rel in MANIFESTS:
        changed = write_package_version(root / rel, version)
        state = "updated" if changed else "unchanged"
        print(f"{rel}: {version} ({state})")

    if refresh_locks:
        for rel in MANIFESTS:
            cmd = ["cargo", "metadata", "--format-version", "1"]
            if rel != Path("Cargo.toml"):
                cmd.extend(["--manifest-path", str(rel)])
            subprocess.run(
                cmd,
                cwd=root,
                stdout=subprocess.DEVNULL,
                check=True,
            )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument(
        "--check",
        action="store_true",
        help="Verify all manifests match root Cargo.toml and print the version.",
    )
    mode.add_argument(
        "--sync",
        action="store_true",
        help="Copy root Cargo.toml version to all sub-crate manifests and refresh lockfiles.",
    )
    mode.add_argument(
        "--set",
        metavar="VERSION",
        help="Set all crate manifests to VERSION (e.g. 0.5.0-canary.12) and refresh lockfiles.",
    )
    parser.add_argument(
        "--tag",
        metavar="TAG",
        help="With --check, also require TAG to equal v<Cargo.toml version>.",
    )
    parser.add_argument(
        "--no-lock",
        action="store_true",
        help="With --sync/--set, skip refreshing Cargo.lock files.",
    )
    args = parser.parse_args()
    root = repo_root()

    if args.check:
        return check_versions(root, args.tag)
    if args.sync:
        return sync_versions(root, None, not args.no_lock)
    return sync_versions(root, args.set, not args.no_lock)


if __name__ == "__main__":
    raise SystemExit(main())
