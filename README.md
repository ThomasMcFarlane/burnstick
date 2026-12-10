# burnstick

`burnstick` is an automatic bootable USB appliance for RAM and CPU hardware burn-in.

It combines a minimal Linux stress suite with bare-metal **MemTest86+** and a persistent writable log partition (`BURNLOG`). Every stage writes live logs to the USB stick so hard lockups and kernel panics still leave fault evidence behind.

## Key features

- **Ventoy dual-partition support (`burnstick install-ventoy`)**: Installs `BURNBOOT` (FAT32 ESP with `\EFI\burnstick\grubx64.efi`) and `BURNLOG` into Ventoy's trailing reserved space (for example created with `Ventoy2Disk -g -r 600`) without touching Ventoy's partitions. Both Ventoy and `burnstick` appear as separate bootable UEFI options.
- **UEFI `BootNext` one-shot self-pin**: Before rebooting into MemTest86+ and before rebooting back to Linux, both the Linux harness and MemTest86+ pin UEFI `BootNext` to `BootCurrent`. Reboots stay inside `burnstick` without touching Windows, Linux, or Ventoy bootloaders.
- **Per-machine hardware fingerprint and UEFI NVRAM result handoff**:
  1. Linux computes a deterministic 12-character SHA-256 hardware fingerprint from SMBIOS/DMI product UUID, board serial, CPU model, DIMM serials, and PCI GPUs, and stores `machine.json` under `BURNLOG/machines/<hash>/`.
  2. Linux runs the stress suite (`stressapptest`, optional `y-cruncher` VT3, `stress-ng` RAM, CPU all-core, per-core sweep, and kernel audit), writes results under `BURNLOG/machines/<hash>/runs/<run-id>/`, arms `next_boot=memtest`, sets UEFI `BootNext`, and reboots into MemTest86+.
  3. On pass completion, MemTest86+ writes a compact non-volatile result struct to UEFI NVRAM (`BurnstickMemtestResult`), sets `BootNext`, and reboots back into Linux.
  4. Linux ingests the UEFI NVRAM result into `memtest86plus.json`, clears the NVRAM variable, computes the combined `PASS`/`FAIL` verdict, and displays the report.
- **Continuous hardware monitoring**: Records `dmesg -wT`, EDAC correctable and uncorrectable counters, and a 10-second `heartbeat.log` flushed to USB with `sync`.
- **Cross-platform Rust CLI**: Lists removable USB drives, flashes whole-disk images (`flash`), installs alongside Ventoy (`install-ventoy`), patches `BURNLOG` in pure Rust without mounting, injects optional `y-cruncher`, inspects images (`doctor`), and prints machine-grouped logs (`logs`).

## Quick start

1. Download the precompiled `burnstick` binary for your platform from [GitHub Releases](https://github.com/ThomasMcFarlane/burnstick/releases).
2. List removable USB drives:

```bash
burnstick list
```

3. Flash a dedicated USB drive:

```bash
sudo burnstick flash --device /dev/sdX --profile standard
```

Or install into a Ventoy GPT USB drive created with reserved space (for example `Ventoy2Disk -g -r 600`):

```bash
sudo burnstick install-ventoy --device /dev/sdX --profile standard
```

4. Boot the target machine from the USB drive in UEFI mode.
5. After the run completes, inspect the machine-grouped results from any computer:

```bash
burnstick logs --path /mnt/BURNLOG
```

Filter to one machine hash prefix:

```bash
burnstick logs --path /mnt/BURNLOG --machine a1b2c3
```

## Optional y-cruncher VT3 injection

The public repository and release image stay 100% open source. You can download `y-cruncher` locally and inject the Linux `x86_64` binary into `/extras/y-cruncher` on `BURNLOG` with either `flash` or `install-ventoy`:

```bash
sudo burnstick flash --device /dev/sdX --with-ycruncher --profile standard
```

To use a local `.tar.xz` archive or binary instead of downloading:

```bash
sudo burnstick install-ventoy --device /dev/sdX --ycruncher-path ./y-cruncher.tar.xz
```

If `/extras/y-cruncher` is absent, the appliance marks `y-cruncher-vt3` as `SKIPPED` and continues.

## Profiles

Select a profile with `--profile <name>`:

| Profile | MemTest86+ passes | `stressapptest` | `y-cruncher` VT3 | `stress-ng` RAM | CPU all-core | Per-core |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| `quick` | 1 | 60s | 60s | 60s | 60s | 15s |
| `standard` | 4 | 30m | 30m | 30m | 20m | 60s |
| `thorough` | 8 | 2h | 2h | 2h | 1h | 3m |

Override the MemTest86+ pass count with `--memtest-passes <N>`. Set `--memtest-passes 0` to skip MemTest86+.

## Reading BURNLOG and isolating faults

Each tested machine gets `machines/<hash>/machine.json` and per-run folders `machines/<hash>/runs/<UTC-timestamp>/` on `BURNLOG`:

- `hardware.txt`: CPU model, BIOS version, motherboard, and populated DIMM slots (`dmidecode`)
- `heartbeat.log`: 10-second timestamp, active stage, max temperature, and EDAC counters
- `kernel-mce-edac.log`: live kernel messages
- `stage1-stressapptest.log` through `stage5-per-core.log`: per-stage tool output
- `memtest86plus.json`: MemTest86+ pass count, error count, elapsed time, and failing address range
- `summary.json` and `REPORT.txt`: machine-readable and human-readable combined `PASS`/`FAIL` summary

`burnstick logs` remains backward-compatible with v0.1.x flat `BURNLOG/runs/` logs.

Fault-isolation domains:

- **RAM DIMM / Memory Stick**: MemTest86+, `stressapptest`, `stress-ng-mem`, or EDAC UE failed while CPU stages passed. Test one DIMM at a time in the primary slot.
- **Single CPU Core**: The per-core sweep failed on specific logical cores while memory passed. Check CPU cooling, core voltage, or replace the processor.
- **CPU IMC / Motherboard / Power**: `y-cruncher` VT3 failed, or both memory and CPU stages failed with MCE events. Check XMP/EXPO stability, VSoC/VDDQ voltages, BIOS updates, and DIMM slots.
- **Abrupt Hard Lockup / Kernel Panic**: `summary.json` is missing. Check the last line of `heartbeat.log` for the failing stage and temperature.

## Inspecting an image

Validate the GPT layout, `BURNBOOT` (`\EFI\BOOT\BOOTX64.EFI` and `\EFI\burnstick\grubx64.efi`), `BURNLOG`, `burnstick.conf`, and `/extras/y-cruncher` without mounting:

```bash
burnstick doctor burnstick-x86_64.img
```

## Building from source

Build and test the Rust CLI:

```bash
cargo build --release
cargo test
```

Build the bootable USB image on Ubuntu:

```bash
bash image/build-image.sh burnstick-x86_64.img
```

## Licence

MIT. See [LICENSE](LICENSE).
