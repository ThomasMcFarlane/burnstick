<p align="center">
  <img src="favicon.png" alt="burnstick icon" width="128" height="128" />
</p>

<h1 align="center">burnstick</h1>

<p align="center">
  <strong>Autonomous bootable USB appliance for RAM and CPU hardware burn-in.</strong>
</p>

`burnstick` validates new builds, used hardware, and memory overclocks from a single UEFI USB drive.
It combines a minimal Linux stress suite, bare-metal **MemTest86+**, and a persistent `BURNLOG` FAT32 partition.
Every stage writes live logs to the USB drive and flushes them with `sync`.
Hard lockups and kernel panics still leave fault evidence behind.

## Why burnstick exists

Manual hardware burn-in requires separate USB sticks, manual reboots, and handwritten notes.
`burnstick` runs the full stress and memory test cycle automatically from one USB drive.
It groups every run by a deterministic 12-character SHA-256 hardware fingerprint.
You can test several machines with the same USB stick and read every report later from any computer.

## How the autonomous boot loop works

1. Boot the target machine from the USB drive in UEFI mode.
2. Select a profile (`Quick`, `Standard`, `Thorough`, or `Custom`) on the boot console.
3. The Linux harness computes the machine fingerprint and saves `machine.json` on `BURNLOG`.
4. Linux runs the stress suite (`stressapptest`, optional `y-cruncher` VT3, `stress-ng` RAM, all-core CPU, and per-core sweep).
5. Linux records `dmesg -wT`, EDAC counters, and a 10-second `heartbeat.log` flushed to USB.
6. Linux sets UEFI `BootNext` to `BootCurrent`, arms `next_boot=memtest`, and reboots into bare-metal **MemTest86+**.
7. MemTest86+ completes the configured passes, writes a compact result struct to UEFI NVRAM (`BurnstickMemtestResult`), sets `BootNext`, and reboots back into Linux.
8. Linux reads the NVRAM result into `memtest86plus.json`, clears the NVRAM variable, computes the combined `PASS`/`FAIL` verdict, and displays the report.

Because both Linux and MemTest86+ pin UEFI `BootNext` to `BootCurrent`, reboots stay inside `burnstick`.
Your existing Windows, Linux, or Ventoy bootloaders remain untouched.

![Plain-text Linux console output of the boot-time profile selector and Custom parameter prompt](docs/screenshots/boot-profile-picker.png)

## Quick start

### 1. Download the CLI binary

Download the precompiled binary for your operating system from [GitHub Releases](https://github.com/ThomasMcFarlane/burnstick/releases).
On macOS (Apple Silicon):

```bash
curl -fsSL -o burnstick https://github.com/ThomasMcFarlane/burnstick/releases/latest/download/burnstick-aarch64-apple-darwin
chmod +x burnstick
```

On Linux (`x86_64`):

```bash
curl -fsSL -o burnstick https://github.com/ThomasMcFarlane/burnstick/releases/latest/download/burnstick-x86_64-unknown-linux-gnu
chmod +x burnstick
```

### 2. Prepare a USB drive

You can install `burnstick` onto an existing GPT USB drive without erasing your data, or onto a dedicated USB stick.

- **Existing USB drive (macOS):** Leave at least `600 MB` of unallocated space at the end of the GPT disk.
  - In **Disk Utility**, select the USB drive, click **Partition**, and shrink the existing partition by at least `600 MB`.
  - Or shrink an existing APFS or JHFS+ partition from the terminal with `diskutil` (replace `disk4s2` and the target size with your values):

```bash
diskutil list external
diskutil resizeVolume /dev/disk4s2 60G
```

- **Dedicated USB drive:** Plug in any USB stick of `1 GB` or larger.

### 3. List drives and flash burnstick

List removable USB drives on your computer:

```bash
./burnstick list
```

Flash `burnstick` onto the target device (replace `/dev/disk4` with your device path, such as `/dev/sdX` on Linux):

```bash
sudo ./burnstick flash --device /dev/disk4
```

`burnstick flash` detects trailing free GPT space automatically.
When `600 MB` or more of trailing free space exists, it creates `BURNBOOT` and `BURNLOG` there and leaves existing partitions untouched.
To erase a dedicated USB stick and write a full-disk image, add `--wipe`:

```bash
sudo ./burnstick flash --device /dev/disk4 --wipe
```

![Terminal output of burnstick --version, burnstick --help, and burnstick flash --help](docs/screenshots/cli-overview.png)

### 4. Boot and run

1. Plug the USB drive into the target `x86_64` PC.
2. Open the UEFI boot menu and select `burnstick` (or the USB drive).
3. Choose `Quick`, `Standard`, `Thorough`, or `Custom` on the boot console.
4. Wait for the autonomous Linux and MemTest86+ cycle to finish.

### 5. Read the report

Plug the USB drive into any computer and run `burnstick logs` against the mounted `BURNLOG` volume:

```bash
./burnstick logs --path /Volumes/BURNLOG
```

On Linux, pass the mount point such as `/mnt/BURNLOG`.
Filter output to one machine by passing a hash prefix:

```bash
./burnstick logs --path /Volumes/BURNLOG --machine a4f9c2
```

![Terminal output of burnstick logs showing machine-grouped PASS/FAIL and fault-isolation reports](docs/screenshots/logs-report.png)

## Profiles

Select a profile on the boot console when the appliance starts.
Choose `[4] Custom` on boot to edit individual stage durations and the MemTest86+ pass count.

| Profile | MemTest86+ passes | `stressapptest` | `y-cruncher` VT3 | `stress-ng` RAM | CPU all-core | Per-core sweep |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| `Quick` | 1 | 60s | 60s | 60s | 60s | 15s |
| `Standard` | 4 | 30m | 30m | 30m | 20m | 60s |
| `Thorough` | 8 | 2h | 2h | 2h | 1h | 3m |
| `Custom` | editable | editable | editable | editable | editable | editable |

Set MemTest86+ passes to `0` in `Custom` mode to skip the bare-metal MemTest86+ reboot.

## Optional y-cruncher VT3 injection

The public repository and release image contain only open-source software.
You can download `y-cruncher` locally and inject the Linux `x86_64` binary into `/extras/y-cruncher` on `BURNLOG` during `flash`:

```bash
sudo ./burnstick flash --device /dev/disk4 --with-ycruncher
```

To inject a local `.tar.xz` archive or ELF binary instead of downloading:

```bash
sudo ./burnstick flash --device /dev/disk4 --ycruncher-path ./y-cruncher.tar.xz
```

When `/extras/y-cruncher` is absent, the appliance marks `y-cruncher-vt3` as `SKIPPED` and continues.

## Reading BURNLOG and isolating faults

Each tested machine receives `machines/<hash>/machine.json` and per-run directories `machines/<hash>/runs/<UTC-timestamp>/` on `BURNLOG`:

- `hardware.txt`: CPU model, BIOS version, motherboard, and populated DIMM slots (`dmidecode`).
- `heartbeat.log`: 10-second timestamp, active stage, peak temperature, and EDAC counters.
- `kernel-mce-edac.log`: Live kernel hardware messages.
- `stage1-stressapptest.log` to `stage5-per-core.log`: Full tool output for each stress stage.
- `memtest86plus.json`: MemTest86+ pass count, error count, elapsed time, and failing address range.
- `summary.json` and `REPORT.txt`: Machine-readable and human-readable combined `PASS`/`FAIL` summaries.

`burnstick logs` also reads legacy v0.1.x flat `BURNLOG/runs/` directories.

### Fault-isolation domains

`burnstick logs` classifies failures into four actionable domains:

- **RAM DIMM / Memory Stick:** MemTest86+, `stressapptest`, `stress-ng-mem`, or EDAC uncorrectable errors failed while CPU stages passed. Test one DIMM at a time in the primary slot.
- **Single CPU Core:** The per-core sweep failed on specific logical cores while memory passed. Check CPU cooling, core voltage, or replace the processor.
- **CPU IMC / Motherboard / Power:** `y-cruncher` VT3 failed, or both memory and CPU stages failed with MCE events. Check XMP/EXPO stability, VSoC/VDDQ voltages, BIOS version, and DIMM slots.
- **Abrupt Hard Lockup / Kernel Panic:** `summary.json` is missing. Check the last line of `heartbeat.log` for the failing stage and temperature.

## Inspecting an image with burnstick doctor

Validate the GPT header and entry CRCs, `BURNBOOT` EFI binaries (`EFI/BOOT/BOOTX64.EFI` and `EFI/burnstick/grubx64.efi`), `BURNLOG` FAT32 filesystem, and `/extras/y-cruncher` without mounting:

```bash
./burnstick doctor burnstick-x86_64.img
```

## Building from source

Build and test the Rust CLI:

```bash
cargo build --release
cargo test
```

Build the bootable `x86_64` USB image on Ubuntu:

```bash
bash image/build-image.sh burnstick-x86_64.img
```

## Licence

MIT. See [LICENSE](LICENSE).
