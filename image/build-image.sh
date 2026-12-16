#!/usr/bin/env bash
set -euo pipefail

# Build the 100% open-source dual-partition GPT UEFI burnstick disk image.
# Uses mkfs.vfat, mtools, sgdisk, grub-mkstandalone, and cpio (no loop mounts required).

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
OUT_IMG="${1:-burnstick-x86_64.img}"
COMPRESS="${COMPRESS:-0}"

ALPINE_BRANCH="${ALPINE_BRANCH:-v3.21}"
ALPINE_MIRROR="${ALPINE_MIRROR:-https://dl-cdn.alpinelinux.org/alpine}"
MEMTEST_VERSION="${MEMTEST_VERSION:-v7.20}"
STRESSAPPTEST_VERSION="${STRESSAPPTEST_VERSION:-v1.0.11}"

WORK_DIR="$(mktemp -d)"
cleanup() {
    rm -rf "$WORK_DIR"
}
trap cleanup EXIT

echo "==> Working directory: ${WORK_DIR}"

# 1. Build MemTest86+ with the auto-reboot patch.
echo "==> Downloading and building MemTest86+ ${MEMTEST_VERSION}..."
mkdir -p "${WORK_DIR}/memtest"
curl -fsSL "https://github.com/memtest86plus/memtest86plus/archive/refs/tags/${MEMTEST_VERSION}.tar.gz" \
    | tar -xz --strip-components=1 -C "${WORK_DIR}/memtest"
patch -d "${WORK_DIR}/memtest" -p1 < "${SCRIPT_DIR}/patches/memtest86plus-auto-reboot.patch"
make -C "${WORK_DIR}/memtest/build64" -j"$(nproc)" memtest.efi
MEMTEST_EFI="${WORK_DIR}/memtest/build64/memtest.efi"
test -f "$MEMTEST_EFI"

# 2. Fetch static apk-tools and build minimal Alpine Linux x86_64 initramfs.
echo "==> Building minimal Alpine Linux ${ALPINE_BRANCH} initramfs..."
ROOTFS="${WORK_DIR}/rootfs"
mkdir -p "$ROOTFS" "${WORK_DIR}/apk-tools"

APK_STATIC_PKG="$(curl -fsSL "${ALPINE_MIRROR}/${ALPINE_BRANCH}/main/x86_64/" \
    | grep -oE 'apk-tools-static-[0-9][^"]*\.apk' | head -n 1)"
if [ -z "$APK_STATIC_PKG" ]; then
    echo "ERROR: Could not locate apk-tools-static in Alpine ${ALPINE_BRANCH}."
    exit 1
fi
curl -fsSL "${ALPINE_MIRROR}/${ALPINE_BRANCH}/main/x86_64/${APK_STATIC_PKG}" \
    | tar -xz -C "${WORK_DIR}/apk-tools" 2>/dev/null || true
APK_BIN="${WORK_DIR}/apk-tools/sbin/apk.static"
test -x "$APK_BIN"

"$APK_BIN" \
    --arch x86_64 \
    -X "${ALPINE_MIRROR}/${ALPINE_BRANCH}/main" \
    -X "${ALPINE_MIRROR}/${ALPINE_BRANCH}/community" \
    -U --allow-untrusted --root "$ROOTFS" --initdb add \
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

# Build portable static stressapptest targeting baseline x86-64 so it runs on every x86-64 CPU.
echo "==> Building static stressapptest ${STRESSAPPTEST_VERSION} from source..."
mkdir -p "${WORK_DIR}/stressapptest"
curl -fsSL "https://github.com/stressapptest/stressapptest/archive/refs/tags/${STRESSAPPTEST_VERSION}.tar.gz" \
    | tar -xz --strip-components=1 -C "${WORK_DIR}/stressapptest"
(
    cd "${WORK_DIR}/stressapptest"
    ./configure \
        --disable-default-optimizations \
        CFLAGS="-O2 -DNDEBUG -DCHECKOPTS -march=x86-64" \
        CXXFLAGS="-O2 -DNDEBUG -DCHECKOPTS -march=x86-64" \
        LDFLAGS="-static"
    make -j"$(nproc)"
)
mkdir -p "${ROOTFS}/usr/local/bin"
install -m 0755 "${WORK_DIR}/stressapptest/src/stressapptest" "${ROOTFS}/usr/local/bin/stressapptest"

# Extract kernel from rootfs and trim unnecessary files and modules to keep RAM footprint tiny.
VMLINUZ="${WORK_DIR}/vmlinuz-lts"
cp "${ROOTFS}/boot/vmlinuz-lts" "$VMLINUZ"
rm -rf \
    "${ROOTFS:?}/boot" \
    "${ROOTFS:?}/lib/firmware" \
    "${ROOTFS:?}/usr/lib/firmware" \
    "${ROOTFS:?}/var/cache/apk" \
    "${ROOTFS:?}/usr/share/doc" \
    "${ROOTFS:?}/usr/share/man"

# Prune non-essential kernel module trees (large vendor GPUs, sound, wireless, cluster filesystems)
# while keeping core DRM/simpledrm, fbdev, HID/USB keyboard, storage, virtio, FAT/NLS, EDAC, and thermal/hwmon drivers.
for kmod_dir in "${ROOTFS}/lib/modules"/*; do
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
        chroot "$ROOTFS" depmod -a "$kver" 2>/dev/null || depmod -b "$ROOTFS" "$kver" 2>/dev/null || true
    fi
done

# Install burnstick /init, /usr/local/bin/burnstick-tui, and /usr/local/bin/burnstick-runner.
install -m 0755 "${SCRIPT_DIR}/rootfs/init" "${ROOTFS}/init"
mkdir -p "${ROOTFS}/usr/local/bin"
install -m 0755 "${SCRIPT_DIR}/rootfs/usr/local/bin/burnstick-runner" "${ROOTFS}/usr/local/bin/burnstick-runner"

TUI_BIN="${BURNSTICK_TUI_BIN:-}"
if [ -z "$TUI_BIN" ]; then
    echo "==> Building static burnstick-tui (x86_64-unknown-linux-musl)..."
    TUI_TARGET_DIR="${WORK_DIR}/tui-target"
    CARGO_TARGET_DIR="$TUI_TARGET_DIR" cargo build \
        --release \
        --manifest-path "${REPO_ROOT}/appliance-tui/Cargo.toml" \
        --target x86_64-unknown-linux-musl
    TUI_BIN="${TUI_TARGET_DIR}/x86_64-unknown-linux-musl/release/burnstick-tui"
fi
test -x "$TUI_BIN"
install -m 0755 "$TUI_BIN" "${ROOTFS}/usr/local/bin/burnstick-tui"

INITRAMFS="${WORK_DIR}/initramfs-burnstick.gz"
echo "==> Packing initramfs..."
(
    cd "$ROOTFS"
    find . -print0 | cpio --null -ov --format=newc 2>/dev/null | gzip -9 > "$INITRAMFS"
)
ls -lh "$INITRAMFS"

# 3. Build UEFI GRUB2 bootloader (BOOTX64.EFI) + grubenv.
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
insmod true
if search --no-floppy --label --set=root BURNBOOT; then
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

# 4. Build BURNBOOT (256 MiB FAT32 EFI System Partition).
echo "==> Creating BURNBOOT FAT32 partition image (256 MiB)..."
BURNBOOT_IMG="${WORK_DIR}/burnboot.img"
truncate -s 256M "$BURNBOOT_IMG"
mkfs.vfat -F 32 -n BURNBOOT "$BURNBOOT_IMG" >/dev/null
mmd -i "$BURNBOOT_IMG" ::/EFI ::/EFI/BOOT ::/EFI/burnstick ::/boot
mcopy -i "$BURNBOOT_IMG" "$BOOTX64_EFI" ::/EFI/BOOT/BOOTX64.EFI
mcopy -i "$BURNBOOT_IMG" "$BOOTX64_EFI" ::/EFI/burnstick/grubx64.efi
mcopy -i "$BURNBOOT_IMG" "${SCRIPT_DIR}/grub/grub.cfg" ::/EFI/BOOT/grub.cfg
mcopy -i "$BURNBOOT_IMG" "$GRUBENV" ::/EFI/BOOT/grubenv
mcopy -i "$BURNBOOT_IMG" "$MEMTEST_EFI" ::/EFI/BOOT/memtest64.efi
mcopy -i "$BURNBOOT_IMG" "$VMLINUZ" ::/boot/vmlinuz-lts
mcopy -i "$BURNBOOT_IMG" "$INITRAMFS" ::/boot/initramfs-burnstick.gz

# 5. Build BURNLOG (256 MiB FAT32 persistent writable partition).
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
AUTO_REBOOT_AFTER_MEMTEST=1
POWEROFF_ON_COMPLETE=0
UI_MODE=auto
DISPLAY_ROTATION=0
EOF
mcopy -i "$BURNLOG_IMG" "$DEFAULT_CONF" ::/burnstick.conf

# 6. Assemble dual-partition GPT disk image (514 MiB: 1 MiB header + 256 MiB + 256 MiB + 1 MiB backup GPT).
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

if [ -n "${SUDO_UID:-}" ] && [ -n "${SUDO_GID:-}" ]; then
    chown "${SUDO_UID}:${SUDO_GID}" "$OUT_IMG"
    if [ "$COMPRESS" = "1" ] && [ -f "${OUT_IMG}.zst" ]; then
        chown "${SUDO_UID}:${SUDO_GID}" "${OUT_IMG}.zst"
    fi
fi

echo "==> Done: ${OUT_IMG}"
