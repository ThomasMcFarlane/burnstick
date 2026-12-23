<p align="center">
  <img src="favicon.png" alt="burnstick icon" width="128" height="128" />
</p>

<h1 align="center">burnstick</h1>

<p align="center">
  <strong>Autonomous bootable USB appliance and native desktop app for RAM and CPU hardware burn-in.</strong>
</p>

`burnstick` validates new builds, used hardware, and memory overclocks from a single UEFI USB drive.
It combines a unified **Ventoy + Burnstick** 4-partition USB layout, a full-screen bootable Rust TUI, bare-metal **MemTest86+**, a minimal Linux stress suite, and a persistent `BURNLOG` FAT32 partition.
Every stage writes live logs to the USB drive and flushes them with `sync`.
Hard lockups and kernel panics still leave fault evidence behind.

## Native Rune desktop app

Use the native `Burnstick` desktop app (built with Rust and [Rune](https://github.com/anomalyco/rune)) to flash USB drives, reconfigure existing sticks in place, and inspect multi-machine burn-in reports with temperature and EDAC charts.

![Burnstick native desktop app showing the Flash USB tab with removable drives and 4-partition Ventoy + Burnstick layout preview](docs/screenshots/desktop-flash.png)

![Burnstick native desktop app showing the Machines & Reports tab with hardware inventory, MemTest86+ results, temperature and EDAC chart, and stage logs](docs/screenshots/desktop-reports.png)

### Download the desktop app or CLI

Download signed releases from [GitHub Releases](https://github.com/ThomasMcFarlane/burnstick/releases):

- **macOS (Apple Silicon):** `Burnstick-macos-aarch64.dmg` (Developer ID signed, notarised, and stapled; includes `Burnstick.app` and the `burnstick` CLI).
- **macOS (Intel):** `Burnstick-macos-x86_64.dmg` (Developer ID signed, notarised, and stapled).
- **Linux (`x86_64`):** `burnstick-gui-linux-x86_64` and `burnstick-linux-x86_64`.
- **Windows (`x86_64`):** `burnstick-gui-windows-x86_64.exe` and `burnstick-windows-x86_64.exe`.

For the standalone signed macOS CLI binary (Apple Silicon):

```bash
curl -fsSL -o burnstick https://github.com/ThomasMcFarlane/burnstick/releases/latest/download/burnstick-macos-aarch64
chmod +x burnstick
```

For the Linux (`x86_64`) CLI binary:

```bash
curl -fsSL -o burnstick https://github.com/ThomasMcFarlane/burnstick/releases/latest/download/burnstick-linux-x86_64
chmod +x burnstick
```

## Unified Ventoy + Burnstick USB layout

Flashing a whole disk creates a unified 4-partition GPT drive by default:

1. **`Ventoy` (exFAT):** Uses the remaining drive capacity for your Windows, Linux, and rescue ISOs.
2. **`VTOYEFI` (32 MiB FAT16 EFI):** Runs the official Ventoy UEFI bootloader with a Burnstick launcher entry.
3. **`BURNBOOT` (256 MiB FAT32 EFI):** Holds Burnstick GRUB, the Linux kernel, initramfs, and MemTest86+.
4. **`BURNLOG` (256 MiB FAT32):** Stores per-machine hardware reports, heartbeat logs, `burnstick.conf`, `grubenv`, and the optional `/extras/y-cruncher` with `/extras/Binaries/`.

You can pass `--no-ventoy` (or toggle **Install Ventoy ISO Partition** off in the desktop app) to write a dedicated 2-partition `BURNBOOT` + `BURNLOG` drive.
To use a local Ventoy archive instead of a download, pass `--ventoy-path ./ventoy-1.1.19-linux.tar.gz`.
`burnstick` accepts only the official 1.1.19 Linux archive and checks its pinned SHA-256 digest.
When an existing GPT USB drive already has `520 MiB` or more of trailing free space, `burnstick flash` appends `BURNBOOT` and `BURNLOG` there and preserves your existing partitions.

## Bootable Rust TUI and autonomous boot loop

When you boot a target `x86_64` PC from the USB drive in UEFI mode, the full-screen `burnstick-tui` appliance guides the run:

1. Choose a profile (`Quick`, `Standard`, `Thorough`, or `Custom`) or open the built-in **Power Menu** to reboot or power off safely.
2. When MemTest86+ passes are greater than `0`, the appliance runs bare-metal **MemTest86+** first, pins UEFI `BootNext` to `BootCurrent`, and auto-resumes into Linux when MemTest86+ finishes.
3. MemTest86+ writes a compact result struct to UEFI NVRAM (`BurnstickMemtestResult`), which Linux reads into `memtest86plus.json` and clears.
4. Linux computes the deterministic 12-character SHA-256 machine fingerprint and saves `machine.json` on `BURNLOG`.
5. Linux runs the stress suite (`stressapptest`, optional `y-cruncher` VT3, `stress-ng` RAM, all-core CPU, and per-core sweep) while recording `dmesg -wT`, EDAC counters, and a 10-second `heartbeat.log`.
6. The TUI displays live progress, temperatures, the combined `PASS`/`FAIL` verdict, fault-isolation guidance, and the **Power Menu** on completion.

Because both Linux and MemTest86+ pin UEFI `BootNext` to `BootCurrent`, reboots stay inside `burnstick`.
Your existing Windows, Linux, or Ventoy bootloaders remain untouched.

![Plain-text Linux console output of the boot-time profile selector and Custom parameter prompt](docs/screenshots/boot-profile-picker.png)

## Quick start (CLI)

### 1. List drives and flash burnstick

List removable USB drives on your computer:

```bash
./burnstick list
```

Flash a unified Ventoy + Burnstick drive (replace `/dev/disk4` with your device path, such as `/dev/sdX` on Linux):

```bash
sudo ./burnstick flash --device /dev/disk4 --wipe
```

To install into trailing free GPT space on an existing USB drive without wiping existing partitions, omit `--wipe`:

```bash
sudo ./burnstick flash --device /dev/disk4
```

To flash your own image, pass `--image` with a local `.img` or `.img.zst` file, or an HTTPS URL.
A URL also requires the expected digest in `--image-sha256`:

```bash
sudo ./burnstick flash --device /dev/disk4 --image https://example.com/burnstick.img.zst --image-sha256 <sha256>
```

![Terminal output of burnstick --version, burnstick --help, and burnstick flash --help](docs/screenshots/cli-overview.png)

### 2. Reconfigure an existing stick in place

Update `BURNBOOT`, change the default boot profile, or inject/remove `y-cruncher` without touching your `Ventoy` ISOs or `BURNLOG` history:

```bash
sudo ./burnstick reconfigure --device /dev/disk4 --profile thorough --with-ycruncher
```

`flash` and `reconfigure --profile` store the settings in `BURNLOG/burnstick.conf` and the MemTest86+ pass count in `BURNLOG/grubenv`.
GRUB reads only `next_boot` and `MEMTEST_PASSES` from `grubenv`, and ignores the `grub-override.cfg` file of older releases.

### 3. Read reports

Plug the USB drive into any computer and open `BURNLOG` in the **Machines & Reports** tab of the desktop app, or run `burnstick logs`:

```bash
./burnstick logs --path /Volumes/BURNLOG
```

On Linux, pass the mount point such as `/mnt/BURNLOG`, or pass a raw `.img` path directly.
Filter output to one machine by passing a hash prefix:

```bash
./burnstick logs --path /Volumes/BURNLOG --machine a4f9c2
```

![Terminal output of burnstick logs showing machine-grouped PASS/FAIL and fault-isolation reports](docs/screenshots/logs-report.png)

## Profiles

Select a profile in the boot TUI when the appliance starts.
Choose `Custom` to edit individual stage durations and the MemTest86+ pass count.

| Profile | MemTest86+ passes | `stressapptest` | `y-cruncher` VT3 | `stress-ng` RAM | CPU all-core | Per-core sweep |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| `Quick` | 1 | 60s | 60s | 60s | 60s | 15s |
| `Standard` | 4 | 30m | 30m | 30m | 20m | 60s |
| `Thorough` | 8 | 2h | 2h | 2h | 1h | 3m |
| `Custom` | editable | editable | editable | editable | editable | editable |

Set MemTest86+ passes to `0` in `Custom` mode to skip the bare-metal MemTest86+ reboot.

## Optional y-cruncher VT3 injection

The public repository and release image contain only open-source software.
You can download `y-cruncher` locally and inject the Linux `x86_64` launcher and its `Binaries/` directory into `/extras` on `BURNLOG` during `flash` or `reconfigure`:

```bash
sudo ./burnstick flash --device /dev/disk4 --with-ycruncher
```

To inject a local copy instead of downloading, pass the official `.tar.xz` archive, or the `y-cruncher` launcher inside its full extracted directory.
The `Binaries/` directory must be beside the launcher, because the launcher cannot run a test without it:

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

`burnstick logs` and the desktop app also read legacy v0.1.x flat `BURNLOG/runs/` directories.

### Fault-isolation domains

`burnstick` classifies failures into four actionable domains:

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

Build and test the native Rune desktop app:

```bash
cargo build --release --manifest-path desktop-gui/Cargo.toml
cargo test --manifest-path desktop-gui/Cargo.toml
```

Render headless desktop screenshots:

```bash
cargo run --manifest-path desktop-gui/Cargo.toml -- --render-screenshots docs/screenshots
```

Build the bootable `x86_64` USB image on Ubuntu:

```bash
bash image/build-image.sh burnstick-x86_64.img
```

## Licence

MIT. See [LICENSE](LICENSE).
