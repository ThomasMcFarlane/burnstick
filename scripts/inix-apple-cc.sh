#!/usr/bin/env bash
# Wrapper around LLVM clang/clang++ + ld64.lld + Apple MacOSX.sdk for Rust cross-compilation on Linux.
# Supports both aarch64-apple-darwin (arm64) and x86_64-apple-darwin (x86_64).
# Invoked via symlinks named <triple>-cc or <triple>-c++.
set -euo pipefail

name="$(basename "$0")"
case "${name}" in
  *-c++)
    triple="${name%-c++}"
    compiler="${INIX_LLVM_BIN:?INIX_LLVM_BIN is not set}/clang++"
    ;;
  *-cc)
    triple="${name%-cc}"
    compiler="${INIX_LLVM_BIN:?INIX_LLVM_BIN is not set}/clang"
    ;;
  *)
    echo "inix-apple-cc: unexpected wrapper name: ${name}" >&2
    exit 2
    ;;
esac

sdk="${INIX_MACOS_SDK:?INIX_MACOS_SDK is not set}"
lld="${INIX_LLVM_BIN}/ld64.lld"

case "${triple}" in
  aarch64-apple-darwin)
    base_target="arm64-apple-macos12.0"
    ;;
  x86_64-apple-darwin)
    base_target="x86_64-apple-macos12.0"
    ;;
  *)
    echo "inix-apple-cc: unsupported triple: ${triple}" >&2
    exit 2
    ;;
esac

# Prefer the SDK libc++ headers over LLVM's Linux libc++ headers when present.
cxx_args=()
if [ -d "${sdk}/usr/include/c++/v1" ]; then
  cxx_args=(-stdlib++-isystem "${sdk}/usr/include/c++/v1")
fi

# rustc passes -m<os>-version-min=... (e.g. from MACOSX_DEPLOYMENT_TARGET); a versioned
# --target overrides it and triggers -Woverriding-option, so strip the version in that case.
target_args=("--target=${base_target}")
for arg in "$@"; do
  case "${arg}" in
    --target=* | -target)
      target_args=()
      ;;
    -m*-version-min=* | -mtargetos=*)
      unversioned="${base_target%%macos*}macos"
      target_args=("--target=${unversioned}")
      ;;
  esac
done

exec "${compiler}" \
  "${target_args[@]}" \
  -isysroot "${sdk}" \
  "${cxx_args[@]}" \
  -fuse-ld=lld \
  "--ld-path=${lld}" \
  -Wno-unused-command-line-argument \
  "$@"
