#!/usr/bin/env python3
"""Sign, notarise, and staple Burnstick macOS CLI binaries, .app bundles, and .dmg installers.

Never logs secret values, credential material, or raw Apple tool diagnostics.
"""
import argparse
import base64
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

SECRET_NAMES = (
    "DYNACOM_APPLE_DEVELOPER_ID_P12_BASE64",
    "DYNACOM_APPLE_DEVELOPER_ID_P12_PASSWORD",
    "DYNACOM_APPLE_ASC_KEY_P8_BASE64",
    "DYNACOM_APPLE_ASC_KEY_ID",
    "DYNACOM_APPLE_ASC_ISSUER_ID",
)

SCRIPT_DIR = Path(__file__).resolve().parent
INTERMEDIATE_CER = SCRIPT_DIR / "DeveloperIDG2CA.cer"


class StepFailed(RuntimeError):
    """Carries only a fixed step name, never tool output or secret arguments."""


def call(args, *, data=None, timeout=120, step=None):
    result = subprocess.run(args, input=data, capture_output=True, timeout=timeout)
    if result.returncode:
        codes = sorted(
            set(
                re.findall(
                    rb"errSec[A-Za-z]+|CSSMERR_[A-Z_]+|-?\b(?:25294|25300|67030|67062)\b",
                    result.stderr + result.stdout,
                )
            )
        )
        detail = f" [{', '.join(code.decode() for code in codes)}]" if codes else ""
        raise StepFailed((step or Path(args[0]).name) + detail)
    return result.stdout


def security_command(*args):
    """Pass keychain commands on stdin so passwords stay out of process argv."""

    def quote(value):
        if "\n" in value or "\r" in value or "\0" in value:
            raise RuntimeError("Unsupported keychain input.")
        return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'

    call(
        ["security", "-i"],
        data=(" ".join(map(quote, args)) + "\n").encode(),
        step=f"security {args[0]}",
    )


def require_env(env):
    missing = [name for name in SECRET_NAMES if not env.get(name)]
    if missing:
        raise StepFailed(f"missing required signing environment variables ({len(missing)} absent)")
    if sys.platform != "darwin":
        raise StepFailed("macos runner required")
    if not INTERMEDIATE_CER.is_file():
        raise StepFailed("missing DeveloperIDG2CA.cer")


@contextmanager
def signing_context(env):
    temp_root = env.get("RUNNER_TEMP") or None
    with tempfile.TemporaryDirectory(prefix="burnstick-sign-", dir=temp_root) as temporary:
        private = Path(temporary)
        os.chmod(private, 0o700)
        cert = private / "certificate.p12"
        api_key = private / "notary.p8"
        for path, name in [(cert, SECRET_NAMES[0]), (api_key, SECRET_NAMES[2])]:
            path.write_bytes(base64.b64decode(env[name], validate=True))
            os.chmod(path, 0o600)

        keychain = private / "signing.keychain-db"
        password = env[SECRET_NAMES[1]]
        original_list = None
        try:
            security_command("create-keychain", "-p", password, str(keychain))
            original_list = [
                line.strip().strip('"')
                for line in call(["security", "list-keychains", "-d", "user"]).decode().splitlines()
                if line.strip()
            ]
            call(
                ["security", "list-keychains", "-d", "user", "-s", str(keychain), *original_list],
                step="list-keychains",
            )
            security_command("set-keychain-settings", "-lut", "3600", str(keychain))
            security_command("unlock-keychain", "-p", password, str(keychain))
            security_command(
                "import",
                str(cert),
                "-k",
                str(keychain),
                "-P",
                password,
                "-T",
                "/usr/bin/codesign",
                "-T",
                "/usr/bin/security",
            )
            call(
                ["security", "import", str(INTERMEDIATE_CER), "-k", str(keychain)],
                step="import intermediate",
            )
            security_command(
                "set-key-partition-list",
                "-S",
                "apple-tool:,apple:,codesign:",
                "-s",
                "-k",
                password,
                str(keychain),
            )
            identities = call(
                ["security", "find-identity", "-v", "-p", "codesigning", str(keychain)]
            ).decode()
            fingerprints = re.findall(r'([A-F0-9]{40}) "Developer ID Application:', identities)
            if len(fingerprints) != 1:
                raise StepFailed(f"find-identity ({len(fingerprints)} valid identities)")
            yield private, keychain, fingerprints[0], api_key
        finally:
            if original_list is not None:
                call(
                    ["security", "list-keychains", "-d", "user", "-s", *original_list],
                    step="restore list-keychains",
                )
            if keychain.exists():
                call(["security", "delete-keychain", str(keychain)], step="delete-keychain")


def notarise(path, label, api_key, env):
    receipt = json.loads(
        call(
            [
                "xcrun",
                "notarytool",
                "submit",
                str(path),
                "--key",
                str(api_key),
                "--key-id",
                env["DYNACOM_APPLE_ASC_KEY_ID"],
                "--issuer",
                env["DYNACOM_APPLE_ASC_ISSUER_ID"],
                "--wait",
                "--timeout",
                "30m",
                "--output-format",
                "json",
            ],
            timeout=1900,
            step=f"notarytool submit {label}",
        )
    )
    if receipt.get("status") != "Accepted":
        raise StepFailed(f"{label} notarisation status {receipt.get('status')!r}")


def sign_binary(binary_path: Path, env):
    target = binary_path.resolve()
    if not target.is_file():
        raise StepFailed("binary path missing")

    with signing_context(env) as (private, keychain, fingerprint, api_key):
        call(
            [
                "codesign",
                "--force",
                "--timestamp",
                "--options",
                "runtime",
                "--keychain",
                str(keychain),
                "--sign",
                fingerprint,
                str(target),
            ],
            step="codesign binary",
        )
        call(["codesign", "--verify", "--strict", str(target)], step="codesign verify binary")

        submission = private / "binary-submission.zip"
        call(
            ["ditto", "-c", "-k", "--sequesterRsrc", "--keepParent", str(target), str(submission)],
            step="ditto binary zip",
        )
        notarise(submission, "binary", api_key, env)

    print("macOS CLI binary Developer ID signing and notarisation passed.")


def sign_app_and_dmg(app_path: Path, dmg_path: Path, env):
    app = app_path.resolve()
    if not app.is_dir() or app.suffix != ".app":
        raise StepFailed("app bundle path invalid")

    out_dmg = dmg_path.resolve()
    out_dmg.parent.mkdir(parents=True, exist_ok=True)

    binaries_dir = app / "Contents" / "MacOS"
    if not binaries_dir.is_dir():
        raise StepFailed("missing Contents/MacOS")

    nested_files = sorted(p for p in binaries_dir.iterdir() if p.is_file())
    if not nested_files:
        raise StepFailed("empty Contents/MacOS")

    with signing_context(env) as (private, keychain, fingerprint, api_key):
        options = [
            "codesign",
            "--force",
            "--timestamp",
            "--options",
            "runtime",
            "--keychain",
            str(keychain),
            "--sign",
            fingerprint,
        ]
        # Sign helper binaries first, then the outer .app bundle.
        for item in nested_files:
            if item.name == "burnstick-gui":
                continue
            call([*options, str(item)], step=f"codesign {item.name}")
        main_bin = binaries_dir / "burnstick-gui"
        if main_bin.is_file():
            call([*options, str(main_bin)], step="codesign burnstick-gui")
        call([*options, str(app)], step="codesign app")
        call(["codesign", "--verify", "--deep", "--strict", str(app)], step="codesign verify app")

        submission = private / "app-submission.zip"
        call(
            ["ditto", "-c", "-k", "--sequesterRsrc", "--keepParent", str(app), str(submission)],
            step="ditto app zip",
        )
        notarise(submission, "app", api_key, env)
        call(["xcrun", "stapler", "staple", str(app)], step="stapler staple app")
        call(["xcrun", "stapler", "validate", str(app)], step="stapler validate app")
        call(
            ["codesign", "--verify", "--deep", "--strict", "--verbose=2", str(app)],
            step="codesign verify stapled app",
        )
        call(
            ["spctl", "--assess", "--type", "execute", "--verbose=2", str(app)],
            step="spctl assess app",
        )

        staging = private / "dmg-staging"
        staging.mkdir()
        call(["ditto", str(app), str(staging / app.name)], step="ditto stage app")
        (staging / "Applications").symlink_to("/Applications")

        for attempt in range(3):
            try:
                call(
                    [
                        "hdiutil",
                        "create",
                        "-volname",
                        "Burnstick",
                        "-srcfolder",
                        str(staging),
                        "-fs",
                        "HFS+",
                        "-format",
                        "UDZO",
                        "-ov",
                        str(out_dmg),
                    ],
                    timeout=600,
                    step="hdiutil create",
                )
                break
            except StepFailed:
                if attempt == 2:
                    raise

        call(
            [
                "codesign",
                "--force",
                "--timestamp",
                "--keychain",
                str(keychain),
                "--sign",
                fingerprint,
                str(out_dmg),
            ],
            step="codesign dmg",
        )
        notarise(out_dmg, "dmg", api_key, env)
        call(["xcrun", "stapler", "staple", str(out_dmg)], step="stapler staple dmg")
        call(["xcrun", "stapler", "validate", str(out_dmg)], step="stapler validate dmg")
        call(
            [
                "spctl",
                "--assess",
                "--type",
                "open",
                "--context",
                "context:primary-signature",
                "--verbose=2",
                str(out_dmg),
            ],
            step="spctl assess dmg",
        )

    print("macOS .app and .dmg Developer ID signing, notarisation, and stapling passed.")


def parse_args(argv):
    parser = argparse.ArgumentParser(
        description="Sign and notarise Burnstick macOS CLI binaries or .app/.dmg bundles."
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


def main(argv=None):
    args = parse_args(argv)
    env = os.environ
    require_env(env)
    if args.command == "binary":
        sign_binary(args.path, env)
    elif args.command == "app":
        sign_app_and_dmg(args.app, args.dmg, env)
    else:
        raise StepFailed("unknown subcommand")


if __name__ == "__main__":
    try:
        main()
    except StepFailed as failure:
        print(
            f"::error::macOS signing failed at step: {failure}. "
            "Credential material and tool output were not logged."
        )
        sys.exit(1)
    except Exception as failure:
        print(
            f"::error::macOS signing failed ({type(failure).__name__}); "
            "credential material and private diagnostics were not logged."
        )
        sys.exit(1)
