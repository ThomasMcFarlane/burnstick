#!/usr/bin/env python3
"""Sign, notarise, and staple Burnstick macOS artefacts on Linux using rcodesign + iNIX dist.py.

Never logs secret values, credential material, or raw Apple tool diagnostics.
"""
from __future__ import annotations

import argparse
import base64
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

SECRET_NAMES = (
    "DYNACOM_APPLE_DEVELOPER_ID_P12_BASE64",
    "DYNACOM_APPLE_DEVELOPER_ID_P12_PASSWORD",
    "DYNACOM_APPLE_ASC_KEY_P8_BASE64",
    "DYNACOM_APPLE_ASC_KEY_ID",
    "DYNACOM_APPLE_ASC_ISSUER_ID",
)

EXPECTED_TEAM_ID = "3HAUJ9AR87"
EXPECTED_HELPER_IDENTIFIER = "burnstick"
EXPECTED_HELPER_REQUIREMENT_FILE = Path(__file__).resolve().parent.parent / "desktop-gui" / "macos" / "helper.requirement"
UUID_RE = re.compile(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")


class StepFailed(RuntimeError):
    """Carries only a fixed step name, never tool output or secret arguments."""


def call(args: list[str], *, timeout: int = 300, step: str | None = None, env: dict[str, str] | None = None) -> str:
    result = subprocess.run(args, capture_output=True, text=True, timeout=timeout, env=env)
    if result.returncode:
        raise StepFailed(step or Path(args[0]).name)
    return result.stdout


def require_env(env: dict[str, str] | os._Environ[str]) -> tuple[str, str, str, str]:
    missing = [name for name in SECRET_NAMES if not env.get(name)]
    if missing:
        raise StepFailed(f"missing required signing environment variables ({len(missing)} absent)")
    rcodesign = env.get("INIX_RCODESIGN", "")
    if not rcodesign or not Path(rcodesign).is_file():
        raise StepFailed("INIX_RCODESIGN missing")
    inix_dir = env.get("INIX_DIR", "")
    hfs_tools = env.get("INIX_HFS_TOOLS", "")
    dist_py = str(Path(inix_dir) / "scripts" / "distribute" / "dist.py") if inix_dir else ""
    return rcodesign, inix_dir, dist_py, hfs_tools


def dist_env(env: dict[str, str] | os._Environ[str]) -> dict[str, str]:
    """Map Burnstick's Dynacom signing secrets to iNIX dist.py env var names."""
    mapped = dict(env)
    mapped["APPLE_DEVID_P12_BASE64"] = env["DYNACOM_APPLE_DEVELOPER_ID_P12_BASE64"]
    mapped["APPLE_DEVID_P12_PASSWORD"] = env["DYNACOM_APPLE_DEVELOPER_ID_P12_PASSWORD"]
    mapped["ASC_KEY_P8_BASE64"] = env["DYNACOM_APPLE_ASC_KEY_P8_BASE64"]
    mapped["ASC_KEY_ID"] = env["DYNACOM_APPLE_ASC_KEY_ID"]
    mapped["ASC_ISSUER_ID"] = env["DYNACOM_APPLE_ASC_ISSUER_ID"]
    return mapped


def write_asc_api_key_json(private: Path, env: dict[str, str] | os._Environ[str]) -> Path:
    """Write an rcodesign-compatible App Store Connect API key JSON file (mode 0600)."""
    p8_bytes = base64.b64decode("".join(env["DYNACOM_APPLE_ASC_KEY_P8_BASE64"].split()), validate=True)
    p8_text = p8_bytes.decode("utf-8")
    p8_body = "".join(
        line.strip()
        for line in p8_text.splitlines()
        if line.strip() and not line.strip().startswith("-----")
    )
    if not p8_body:
        raise StepFailed("empty ASC private key body")
    payload = {
        "key_id": env["DYNACOM_APPLE_ASC_KEY_ID"].strip(),
        "issuer_id": env["DYNACOM_APPLE_ASC_ISSUER_ID"].strip(),
        "private_key": p8_body,
    }
    key_path = private / "asc-api-key.json"
    fd = os.open(str(key_path), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        json.dump(payload, fh)
    return key_path


def write_p12_files(private: Path, env: dict[str, str] | os._Environ[str]) -> tuple[Path, Path]:
    p12_bytes = base64.b64decode("".join(env["DYNACOM_APPLE_DEVELOPER_ID_P12_BASE64"].split()), validate=True)
    p12_path = private / "developer-id.p12"
    fd = os.open(str(p12_path), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "wb") as fh:
        fh.write(p12_bytes)

    pw_path = private / "developer-id.password"
    fd_pw = os.open(str(pw_path), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd_pw, "w", encoding="utf-8") as fh:
        fh.write(env["DYNACOM_APPLE_DEVELOPER_ID_P12_PASSWORD"])
    return p12_path, pw_path


def verify_helper_signature(rcodesign: str, dist_py: str, helper_path: Path) -> None:
    """Verify helper Mach-O signature matches desktop-gui/macos/helper.requirement invariants."""
    if not EXPECTED_HELPER_REQUIREMENT_FILE.is_file():
        raise StepFailed("missing desktop-gui/macos/helper.requirement")
    req_text = EXPECTED_HELPER_REQUIREMENT_FILE.read_text(encoding="utf-8").strip()
    if f'identifier "{EXPECTED_HELPER_IDENTIFIER}"' not in req_text or f'"{EXPECTED_TEAM_ID}"' not in req_text:
        raise StepFailed("helper.requirement mismatch")

    # Verify Apple Developer ID certificate chain roots to Apple's pinned root CA.
    call(
        [sys.executable, "-I", dist_py, "verify", "--rcodesign", rcodesign, "--expect", "devid", str(helper_path)],
        step="dist.py verify helper devid chain",
    )
    call([rcodesign, "verify", str(helper_path)], step="rcodesign verify helper")
    info = call([rcodesign, "print-signature-info", str(helper_path)], step="rcodesign print-signature-info helper")

    id_matches = re.findall(r'^\s*identifier:\s*"?([^"\r\n]+?)"?\s*$', info, flags=re.MULTILINE)
    if not id_matches or any(val != EXPECTED_HELPER_IDENTIFIER for val in id_matches):
        raise StepFailed("helper identifier mismatch")

    team_matches = re.findall(r'^\s*team_name:\s*"?([^"\r\n]+?)"?\s*$', info, flags=re.MULTILINE)
    ou_matches = re.findall(r'organizationalUnitName:\s*"?([^"\r\n]+?)"?\s*$', info, flags=re.MULTILINE)
    if not team_matches and not ou_matches:
        if not re.search(rf'\b{re.escape(EXPECTED_TEAM_ID)}\b', info):
            raise StepFailed("helper team id mismatch")
    else:
        if team_matches and any(val != EXPECTED_TEAM_ID for val in team_matches):
            raise StepFailed("helper team_name mismatch")
        if ou_matches and EXPECTED_TEAM_ID not in ou_matches:
            raise StepFailed("helper certificate OU mismatch")

    if not re.search(r'\bRUNTIME\b', info):
        raise StepFailed("helper missing hardened runtime flag")
    if not re.search(r'Developer ID Application:', info):
        raise StepFailed("helper missing Developer ID Application authority")


def notarise_path(rcodesign: str, api_key: Path, target: Path, label: str, *, staple: bool, max_wait: int = 1500) -> None:
    args = [
        rcodesign,
        "notary-submit",
        "--api-key-file",
        str(api_key),
        "--wait",
        "--max-wait-seconds",
        str(max_wait),
    ]
    if staple:
        args.append("--staple")
    args.append(str(target))
    result = subprocess.run(args, capture_output=True, text=True, timeout=max_wait + 300)
    combined = result.stdout + "\n" + result.stderr
    if result.returncode != 0:
        raise StepFailed(f"rcodesign notary-submit {label}")
    ids = UUID_RE.findall(combined)
    if not ids:
        raise StepFailed(f"notary-submit {label} returned no submission id")
    log_out = call(
        [rcodesign, "notary-log", "--api-key-file", str(api_key), ids[0]],
        step=f"rcodesign notary-log {label}",
    )
    if '"Accepted"' not in log_out and "Accepted" not in log_out:
        raise StepFailed(f"{label} notarisation not accepted")


def sign_binary(binary_path: Path, env: dict[str, str] | os._Environ[str]) -> None:
    rcodesign, _, _, _ = require_env(env)
    target = binary_path.resolve()
    if not target.is_file():
        raise StepFailed("binary path missing")

    temp_root = env.get("RUNNER_TEMP") or None
    with tempfile.TemporaryDirectory(prefix="burnstick-linux-sign-", dir=temp_root) as temporary:
        private = Path(temporary)
        os.chmod(private, 0o700)
        p12_path, pw_path = write_p12_files(private, env)
        api_key = write_asc_api_key_json(private, env)

        call(
            [
                rcodesign,
                "sign",
                "--for-notarization",
                "--binary-identifier",
                EXPECTED_HELPER_IDENTIFIER,
                "--p12-file",
                str(p12_path),
                "--p12-password-file",
                str(pw_path),
                "--code-signature-flags",
                "runtime",
                str(target),
            ],
            step="rcodesign sign binary",
        )
        call([rcodesign, "verify", str(target)], step="rcodesign verify binary")

        submission = private / "binary-submission.zip"
        with zipfile.ZipFile(submission, "w", compression=zipfile.ZIP_DEFLATED) as zf:
            zf.write(target, arcname=target.name)
        notarise_path(rcodesign, api_key, submission, "binary", staple=False)

    print("Linux rcodesign: macOS CLI binary Developer ID signing and notarisation passed.")


def sign_app_and_dmg(app_path: Path, dmg_path: Path, env: dict[str, str] | os._Environ[str]) -> None:
    rcodesign, _, dist_py, hfs_tools = require_env(env)
    if not dist_py or not Path(dist_py).is_file():
        raise StepFailed("INIX_DIR/scripts/distribute/dist.py missing")
    if not hfs_tools or not Path(hfs_tools).is_dir():
        raise StepFailed("INIX_HFS_TOOLS missing")

    app = app_path.resolve()
    if not app.is_dir() or app.suffix != ".app":
        raise StepFailed("app bundle path invalid")
    out_dmg = dmg_path.resolve()
    out_dmg.parent.mkdir(parents=True, exist_ok=True)

    temp_root = env.get("RUNNER_TEMP") or None
    with tempfile.TemporaryDirectory(prefix="burnstick-linux-release-", dir=temp_root) as temporary:
        dist_out = Path(temporary) / "dist-out"
        keydir = Path(temporary) / "keys"
        keydir.mkdir(mode=0o700)

        # Delegate nested signing, DMG build, notarisation, stapling, and verification to iNIX dist.py.
        result = subprocess.run(
            [
                sys.executable,
                "-I",
                dist_py,
                "release-macos",
                "--mode",
                "real",
                "--app",
                str(app),
                "--name",
                "Burnstick",
                "--hfs-tools",
                hfs_tools,
                "--out",
                str(dist_out),
                "--applications-link",
                "--rcodesign",
                rcodesign,
                "--keydir",
                str(keydir),
            ],
            env=dist_env(env),
            capture_output=True,
            text=True,
            timeout=3600,
        )
        if result.returncode != 0:
            raise StepFailed("inix dist.py release-macos")

        signed_app = dist_out / "Burnstick.app"
        signed_dmg = dist_out / "Burnstick.dmg"
        if not signed_app.is_dir() or not signed_dmg.is_file():
            raise StepFailed("dist.py missing signed Burnstick.app or Burnstick.dmg")

        # Verify nested helper matches desktop-gui/macos/helper.requirement invariants.
        verify_helper_signature(rcodesign, dist_py, signed_app / "Contents" / "MacOS" / "burnstick")

        shutil.rmtree(app)
        shutil.copytree(signed_app, app, symlinks=True)
        shutil.copy2(signed_dmg, out_dmg)

    print("Linux rcodesign + iNIX dist.py: macOS .app and .dmg signing, notarisation, and stapling passed.")


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Sign and notarise Burnstick macOS CLI binaries or .app/.dmg bundles on Linux."
    )
    sub = parser.add_subparsers(dest="command", required=True)

    p_bin = sub.add_parser("binary", help="Sign and notarise a standalone Mach-O CLI binary.")
    p_bin.add_argument("path", type=Path, help="Path to the Mach-O binary.")

    p_app = sub.add_parser(
        "app", help="Sign, notarise, staple Burnstick.app and package a signed/notarised DMG."
    )
    p_app.add_argument("app", type=Path, help="Path to Burnstick.app bundle.")
    p_app.add_argument("dmg", type=Path, help="Output path for the signed .dmg.")

    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> None:
    args = parse_args(argv)
    if args.command == "binary":
        sign_binary(args.path, os.environ)
    elif args.command == "app":
        sign_app_and_dmg(args.app, args.dmg, os.environ)
    else:
        raise StepFailed("unknown subcommand")


if __name__ == "__main__":
    try:
        main()
    except StepFailed as failure:
        print(
            f"::error::Linux macOS signing failed at step: {failure}. "
            "Credential material and tool output were not logged."
        )
        sys.exit(1)
    except Exception as failure:
        print(
            f"::error::Linux macOS signing failed ({type(failure).__name__}); "
            "credential material and private diagnostics were not logged."
        )
        sys.exit(1)
