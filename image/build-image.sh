#!/usr/bin/env bash
set -euo pipefail

# Build the 100% open-source dual-partition GPT UEFI burnstick disk image.
# Uses mkfs.vfat, mtools, sgdisk, grub-mkstandalone, and cpio (no loop mounts required).
#
# Only the root filesystem stage needs root, because apk runs package scripts in a chroot.
# Run this script as a normal user (it calls sudo for that stage) or through sudo (it then drops
# to the calling user for the other stages).

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

ALPINE_BRANCH="${ALPINE_BRANCH:-v3.21}"
ALPINE_MIRROR="${ALPINE_MIRROR:-https://dl-cdn.alpinelinux.org/alpine}"

# To change a version, set the matching SHA-256 too.
APK_TOOLS_VERSION="${APK_TOOLS_VERSION:-2.14.15-r0}"
APK_TOOLS_SHA256="${APK_TOOLS_SHA256:-d412e2041d2a3e296026ef036f82575f3b3f7020ac782ef34098787843a1c5e9}"
MEMTEST_VERSION="${MEMTEST_VERSION:-v7.20}"
MEMTEST_SHA256="${MEMTEST_SHA256:-8bad4b5788bc28e4dd1db78c9069bd0c65a4a6baf16409ab537c795bb04578b3}"
STRESSAPPTEST_VERSION="${STRESSAPPTEST_VERSION:-v1.0.11}"
STRESSAPPTEST_SHA256="${STRESSAPPTEST_SHA256:-91b6eefe49718a8c7c4de6e2bd81144db7b5612aeadb24e00e142d54fe9281cf}"

fetch_verified() {
    local url="$1" expected="$2" out="$3"
    curl -fsSL --retry 3 -o "$out" "$url"
    local actual
    actual="$(sha256sum "$out" | cut -d' ' -f1)"
    if [ "$actual" != "$expected" ]; then
        echo "ERROR: SHA-256 mismatch for ${url}" >&2
        echo "  expected: ${expected}" >&2
        echo "  actual:   ${actual}" >&2
        exit 1
    fi
}

# Stage 1 (normal user): download the sources, check them and compile the tools.
stage_compile() {
    echo "==> Downloading and building MemTest86+ ${MEMTEST_VERSION}..."
    mkdir -p "${WORK_DIR}/memtest" "${WORK_DIR}/stressapptest"
    fetch_verified \
        "https://github.com/memtest86plus/memtest86plus/archive/refs/tags/${MEMTEST_VERSION}.tar.gz" \
        "$MEMTEST_SHA256" "${WORK_DIR}/memtest.tar.gz"
    tar -xzf "${WORK_DIR}/memtest.tar.gz" --strip-components=1 -C "${WORK_DIR}/memtest"
    patch -d "${WORK_DIR}/memtest" -p1 < "${SCRIPT_DIR}/patches/memtest86plus-auto-reboot.patch"
    patch -d "${WORK_DIR}/memtest" -p1 < "${SCRIPT_DIR}/patches/memtest86plus-screen-scaling.patch"
    make -C "${WORK_DIR}/memtest/build64" -j"$(nproc)" memtest.efi
    test -f "${WORK_DIR}/memtest/build64/memtest.efi"

    # Target baseline x86-64, so the static binary runs on every x86-64 CPU.
    echo "==> Building static stressapptest ${STRESSAPPTEST_VERSION} from source..."
    fetch_verified \
        "https://github.com/stressapptest/stressapptest/archive/refs/tags/${STRESSAPPTEST_VERSION}.tar.gz" \
        "$STRESSAPPTEST_SHA256" "${WORK_DIR}/stressapptest.tar.gz"
    tar -xzf "${WORK_DIR}/stressapptest.tar.gz" --strip-components=1 -C "${WORK_DIR}/stressapptest"
    (
        cd "${WORK_DIR}/stressapptest"
        ./configure \
            --disable-default-optimizations \
            CFLAGS="-O2 -DNDEBUG -DCHECKOPTS -march=x86-64" \
            CXXFLAGS="-O2 -DNDEBUG -DCHECKOPTS -march=x86-64" \
            LDFLAGS="-static"
        make -j"$(nproc)"
    )

    if [ -n "${BURNSTICK_TUI_BIN:-}" ]; then
        install -m 0755 "$BURNSTICK_TUI_BIN" "${WORK_DIR}/burnstick-tui"
    else
        echo "==> Building static burnstick-tui (x86_64-unknown-linux-musl)..."
        CARGO_TARGET_DIR="${WORK_DIR}/tui-target" cargo build \
            --release \
            --locked \
            --manifest-path "${REPO_ROOT}/appliance-tui/Cargo.toml" \
            --target x86_64-unknown-linux-musl
        install -m 0755 \
            "${WORK_DIR}/tui-target/x86_64-unknown-linux-musl/release/burnstick-tui" \
            "${WORK_DIR}/burnstick-tui"
    fi
}

# Stage 2 (root): install Alpine from signed packages and pack the initramfs.
stage_rootfs() {
    echo "==> Building minimal Alpine Linux ${ALPINE_BRANCH} initramfs..."
    ROOT_DIR="$(mktemp -d)"
    trap 'rm -rf "$ROOT_DIR"' EXIT
    local rootfs="${ROOT_DIR}/rootfs"
    mkdir -p "$rootfs" "${ROOT_DIR}/apk-tools"

    fetch_verified \
        "${ALPINE_MIRROR}/${ALPINE_BRANCH}/main/x86_64/apk-tools-static-${APK_TOOLS_VERSION}.apk" \
        "$APK_TOOLS_SHA256" "${ROOT_DIR}/apk-tools-static.apk"
    tar -xzf "${ROOT_DIR}/apk-tools-static.apk" --warning=no-unknown-keyword \
        -C "${ROOT_DIR}/apk-tools" sbin/apk.static

    # apk accepts only repository indexes and packages that these pinned Alpine keys signed.
    "${ROOT_DIR}/apk-tools/sbin/apk.static" \
        --arch x86_64 \
        --keys-dir "${SCRIPT_DIR}/keys/alpine" \
        -X "${ALPINE_MIRROR}/${ALPINE_BRANCH}/main" \
        -X "${ALPINE_MIRROR}/${ALPINE_BRANCH}/community" \
        -U --root "$rootfs" --initdb add \
        alpine-base \
        linux-firmware-none \
        linux-lts \
        kmod \
        busybox \
        bash \
        coreutils \
        util-linux \
        dosfstools \
        e2fsprogs-extra \
        dmidecode \
        lm-sensors \
        pciutils \
        grep \
        gawk \
        procps \
        stress-ng

    # Extract kernel from rootfs and trim unnecessary files and modules to keep RAM footprint tiny.
    cp "${rootfs}/boot/vmlinuz-lts" "${WORK_DIR}/vmlinuz-lts"
    rm -rf \
        "${rootfs:?}/boot" \
        "${rootfs:?}/lib/firmware" \
        "${rootfs:?}/usr/lib/firmware" \
        "${rootfs:?}/var/cache/apk" \
        "${rootfs:?}/usr/share/doc" \
        "${rootfs:?}/usr/share/man"

    # Prune non-essential kernel module trees (large vendor GPUs, sound, wireless, cluster filesystems)
    # while keeping core DRM/simpledrm, fbdev, HID/USB keyboard, storage, virtio, FAT/NLS, EDAC, and thermal/hwmon drivers.
    for kmod_dir in "${rootfs}/lib/modules"/*; do
        if [ -d "${kmod_dir}/kernel" ]; then
            for gpu_dir in \
                amd nouveau i915 xe radeon vmwgfx qxl mgag200 ast bochs cirrus \
                gma500 udl vkms vgem vboxvideo virtio; do
                rm -rf "${kmod_dir:?}/kernel/drivers/gpu/drm/${gpu_dir}"
            done
            rm -rf \
                "${kmod_dir:?}/kernel/drivers/media" \
                "${kmod_dir:?}/kernel/drivers/net/wireless" \
                "${kmod_dir:?}/kernel/drivers/bluetooth" \
                "${kmod_dir:?}/kernel/drivers/infiniband" \
                "${kmod_dir:?}/kernel/drivers/isdn" \
                "${kmod_dir:?}/kernel/drivers/staging" \
                "${kmod_dir:?}/kernel/sound" \
                "${kmod_dir:?}/kernel/fs/btrfs" \
                "${kmod_dir:?}/kernel/fs/xfs" \
                "${kmod_dir:?}/kernel/fs/ocfs2" \
                "${kmod_dir:?}/kernel/fs/ceph" \
                "${kmod_dir:?}/kernel/fs/nfs" \
                "${kmod_dir:?}/kernel/fs/nfsd" \
                "${kmod_dir:?}/kernel/fs/smb"
            kver="$(basename "$kmod_dir")"
            chroot "$rootfs" depmod -a "$kver" 2>/dev/null || depmod -b "$rootfs" "$kver" 2>/dev/null || true
        fi
    done

    # Install burnstick /init and the tools.
    install -m 0755 "${SCRIPT_DIR}/rootfs/init" "${rootfs}/init"
    mkdir -p "${rootfs}/usr/local/bin"
    install -m 0755 \
        "${WORK_DIR}/stressapptest/src/stressapptest" \
        "${SCRIPT_DIR}/rootfs/usr/local/bin/burnstick-runner" \
        "${WORK_DIR}/burnstick-tui" \
        "${rootfs}/usr/local/bin/"

    echo "==> Packing initramfs..."
    (
        cd "$rootfs"
        find . -print0 | cpio --null -o --format=newc --quiet | gzip -9
    ) > "${WORK_DIR}/initramfs-burnstick.gz"
    chmod 0644 "${WORK_DIR}/vmlinuz-lts" "${WORK_DIR}/initramfs-burnstick.gz"
    ls -lh "${WORK_DIR}/initramfs-burnstick.gz"
}

# Stage 3 (normal user): build the bootloader and the disk image.
stage_image() {
    echo "==> Building UEFI GRUB2 bootloader..."
    BOOTX64_EFI="${WORK_DIR}/BOOTX64.EFI"
    EMBED_CFG="${WORK_DIR}/embed.cfg"
    cat > "$EMBED_CFG" <<'EOF'
insmod part_gpt
insmod part_msdos
insmod fat
insmod search
insmod search_fs_file
insmod search_label
insmod configfile
insmod regexp
insmod true
# Search the disk that this file came from first, so another BURNBOOT disk is not used.
regexp --set=1:bootdisk '^\(([^,)]+)' "$cmdpath"
if search --no-floppy --label --set=root --hint "${bootdisk}," BURNBOOT; then
    true
else
    search --no-floppy --file --set=root /EFI/burnstick/grubx64.efi
fi
configfile ($root)/EFI/BOOT/grub.cfg
EOF
    if command -v grub-script-check >/dev/null 2>&1; then
        grub-script-check "$EMBED_CFG"
        grub-script-check "${SCRIPT_DIR}/grub/grub.cfg"
    fi

    grub-mkstandalone \
        --format=x86_64-efi \
        --output="$BOOTX64_EFI" \
        --locales="" \
        --fonts="" \
        "boot/grub/grub.cfg=${EMBED_CFG}"

    GRUBENV="${WORK_DIR}/grubenv"
    grub-editenv "$GRUBENV" create
    grub-editenv "$GRUBENV" set next_boot=linux

    # Build BURNBOOT (256 MiB FAT32 EFI System Partition).
    echo "==> Creating BURNBOOT FAT32 partition image (256 MiB)..."
    BURNBOOT_IMG="${WORK_DIR}/burnboot.img"
    truncate -s 256M "$BURNBOOT_IMG"
    mkfs.vfat -F 32 -n BURNBOOT "$BURNBOOT_IMG" >/dev/null
    mmd -i "$BURNBOOT_IMG" ::/EFI ::/EFI/BOOT ::/EFI/burnstick ::/boot
    mcopy -i "$BURNBOOT_IMG" "$BOOTX64_EFI" ::/EFI/BOOT/BOOTX64.EFI
    mcopy -i "$BURNBOOT_IMG" "$BOOTX64_EFI" ::/EFI/burnstick/grubx64.efi
    mcopy -i "$BURNBOOT_IMG" "${SCRIPT_DIR}/grub/grub.cfg" ::/EFI/BOOT/grub.cfg
    mcopy -i "$BURNBOOT_IMG" "$GRUBENV" ::/EFI/BOOT/grubenv
    mcopy -i "$BURNBOOT_IMG" "${WORK_DIR}/memtest/build64/memtest.efi" ::/EFI/BOOT/memtest64.efi
    mcopy -i "$BURNBOOT_IMG" "${WORK_DIR}/vmlinuz-lts" ::/boot/vmlinuz-lts
    mcopy -i "$BURNBOOT_IMG" "${WORK_DIR}/initramfs-burnstick.gz" ::/boot/initramfs-burnstick.gz

    # Build BURNLOG (256 MiB FAT32 persistent writable partition).
    echo "==> Creating BURNLOG FAT32 partition image (256 MiB)..."
    BURNLOG_IMG="${WORK_DIR}/burnlog.img"
    truncate -s 256M "$BURNLOG_IMG"
    mkfs.vfat -F 32 -n BURNLOG "$BURNLOG_IMG" >/dev/null
    mmd -i "$BURNLOG_IMG" ::/machines ::/runs ::/extras
    mcopy -i "$BURNLOG_IMG" "$GRUBENV" ::/grubenv

    DEFAULT_CONF="${WORK_DIR}/burnstick.conf"
    cat > "$DEFAULT_CONF" <<'EOF'
# Burnstick configuration
PROFILE=standard
MEMTEST_PASSES=4
STRESSAPPTEST_SECS=1800
YCRUNCHER_SECS=1800
STRESS_NG_MEM_SECS=1800
CPU_STRESS_SECS=1200
PER_CORE_SECS=60
POWEROFF_ON_COMPLETE=0
UI_MODE=auto
DISPLAY_ROTATION=0
EOF
    mcopy -i "$BURNLOG_IMG" "$DEFAULT_CONF" ::/burnstick.conf

    # Assemble dual-partition GPT disk image (514 MiB: 1 MiB header + 256 MiB + 256 MiB + 1 MiB backup GPT).
    echo "==> Assembling GPT disk image ${OUT_IMG}..."
    rm -f "$OUT_IMG"
    truncate -s 514M "$OUT_IMG"
    sgdisk --clear \
        --new=1:2048:+256M --typecode=1:ef00 --change-name=1:BURNBOOT \
        --new=2:526336:+256M --typecode=2:0700 --change-name=2:BURNLOG \
        "$OUT_IMG" >/dev/null

    dd if="$BURNBOOT_IMG" of="$OUT_IMG" bs=512 seek=2048 conv=notrunc status=none
    dd if="$BURNLOG_IMG" of="$OUT_IMG" bs=512 seek=526336 conv=notrunc status=none

    if [ "$COMPRESS" = "1" ]; then
        echo "==> Compressing ${OUT_IMG} with zstd..."
        zstd -T0 -19 -f "$OUT_IMG" -o "${OUT_IMG}.zst"
    fi
}

as_user() {
    if [ "$(id -u)" -ne 0 ]; then
        "$@"
    elif [ "${SUDO_UID:-0}" -ne 0 ]; then
        setpriv --reuid="$SUDO_UID" --regid="$SUDO_GID" --init-groups \
            env HOME="$(getent passwd "$SUDO_UID" | cut -d: -f6)" "$@"
    else
        echo "WARNING: started as root without sudo, so the sources compile as root." >&2
        "$@"
    fi
}

as_root() {
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    else
        sudo --preserve-env=WORK_DIR,ALPINE_BRANCH,ALPINE_MIRROR,APK_TOOLS_VERSION,APK_TOOLS_SHA256 "$@"
    fi
}

case "${1:-}" in
    --stage-compile) stage_compile; exit ;;
    --stage-rootfs) stage_rootfs; exit ;;
    --stage-image) stage_image; exit ;;
esac

OUT_IMG="${1:-burnstick-x86_64.img}"
COMPRESS="${COMPRESS:-0}"
WORK_DIR="$(as_user mktemp -d)"
trap 'rm -rf "$WORK_DIR"' EXIT
export OUT_IMG COMPRESS WORK_DIR ALPINE_BRANCH ALPINE_MIRROR APK_TOOLS_VERSION APK_TOOLS_SHA256
echo "==> Working directory: ${WORK_DIR}"

as_user bash "${SCRIPT_DIR}/build-image.sh" --stage-compile
as_root bash "${SCRIPT_DIR}/build-image.sh" --stage-rootfs
as_user bash "${SCRIPT_DIR}/build-image.sh" --stage-image

echo "==> Done: ${OUT_IMG}"
