"""Sign and notarise a standalone macOS Mach-O CLI binary. Never log tool diagnostics."""
import base64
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


class StepFailed(RuntimeError):
    """Carries only a fixed step name, never tool output or arguments."""


def call(args, *, data=None, timeout=120, step=None):
    result = subprocess.run(args, input=data, capture_output=True, timeout=timeout)
    if result.returncode:
        # Surface only fixed Apple error tokens, never free-form output.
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
    # security -i reads commands from stdin, so passwords stay out of argv and logs.
    def quote(value):
        if "\n" in value or "\r" in value or "\0" in value:
            raise RuntimeError("Unsupported keychain input.")
        return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'

    call(
        ["security", "-i"],
        data=(" ".join(map(quote, args)) + "\n").encode(),
        step=f"security {args[0]}",
    )


def main():
    if len(sys.argv) != 2:
        raise StepFailed("usage: sign-macos.py <binary>")

    binary = Path(sys.argv[1]).resolve()
    if not binary.is_file():
        raise StepFailed("binary not found")

    env = os.environ
    missing = [name for name in SECRET_NAMES if not env.get(name)]
    if missing:
        raise StepFailed(f"missing required secrets ({', '.join(missing)})")

    if sys.platform != "darwin":
        raise StepFailed("signing requires macOS")

    intermediate_cert = Path(__file__).resolve().parent / "DeveloperIDG2CA.cer"
    if not intermediate_cert.is_file():
        raise StepFailed("intermediate certificate not found")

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
            # codesign resolves the private key through the user search list.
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
            # The .p12 holds only the leaf. codesign needs Apple's intermediate
            # certificate in the keychain to build a valid chain.
            call(
                ["security", "import", str(intermediate_cert), "-k", str(keychain)],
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
            fingerprint = fingerprints[0]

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
                    str(binary),
                ],
                step="codesign binary",
            )
            call(
                ["codesign", "--verify", "--strict", "--verbose=2", str(binary)],
                step="codesign verify",
            )

            submission = private / "submission.zip"
            call(
                ["ditto", "-c", "-k", "--keepParent", str(binary), str(submission)],
                step="ditto archive",
            )
            # Key ID and issuer are identifiers, not secrets. The private key stays a 0600 file.
            receipt = json.loads(
                call(
                    [
                        "xcrun",
                        "notarytool",
                        "submit",
                        str(submission),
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
                    step="notarytool submit",
                )
            )
            if receipt.get("status") != "Accepted":
                raise StepFailed(f"notarisation status {receipt.get('status')!r}")
        finally:
            try:
                if original_list is not None:
                    call(
                        ["security", "list-keychains", "-d", "user", "-s", *original_list],
                        step="restore list-keychains",
                    )
            finally:
                if keychain.exists():
                    call(
                        ["security", "delete-keychain", str(keychain)],
                        step="delete-keychain",
                    )

    print("macOS Developer ID signing and notarisation passed.")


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
            f"::error::macOS signing failed ({type(failure).__name__}). "
            "Credential material and private diagnostics were not logged."
        )
        sys.exit(1)
