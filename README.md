# burnstick

`burnstick` is an automatic bootable USB appliance for RAM and CPU hardware burn-in.

It combines bare-metal **MemTest86+** with a minimal Linux stress suite and a persistent writable log partition (`BURNLOG`). Every stage writes live logs to the USB stick so hard lockups and kernel panics still leave fault evidence behind.

## Key features

- **Two-stage automated boot**: GRUB saves the next boot target (`linux`) before it starts MemTest86+. When MemTest86+ finishes its configured passes and reboots, or if the machine resets mid-test, the next boot enters the Linux burn-in suite automatically.
- **Minimal Linux appliance**: Boots an Alpine Linux kernel and initramfs with a small memory footprint (~120 MiB), leaving almost all system RAM free for testing.
- **Sequential stress stages**:
  1. `stressapptest -W` across 90% of available RAM
  2. Optional `y-cruncher` VT3 (runs automatically when injected into `/extras/y-cruncher`)
  3. `stress-ng --vm --vm-method all --verify` across 90% of available RAM
  4. `stress-ng --cpu 0 --cpu-method matrixprod,fft,ackermann --verify`
  5. Per-core sequential sweep (`taskset -c <core>`) to isolate a single weak CPU core
- **Continuous hardware monitoring**: Records `dmesg -wT`, EDAC correctable/uncorrectable counters, and a 10-second `heartbeat.log` flushed to USB with `sync`.
- **Cross-platform Rust CLI**: Lists removable USB drives, flashes images, patches `BURNLOG` directly in pure Rust without mounting, injects optional `y-cruncher` locally, inspects images, and parses burn-in logs.

## Quick start

1. Download the precompiled `burnstick` binary for your platform from [GitHub Releases](https://github.com/ThomasMcFarlane/burnstick/releases).
2. List removable USB drives:

```bash
burnstick list
```

3. Flash the latest release image to your USB drive:

```bash
sudo burnstick flash --device /dev/sdX --profile standard
```

4. Boot the target machine from the USB drive in UEFI mode.
5. After the run finishes, inspect the results from any computer:

```bash
burnstick logs --path /mnt/BURNLOG
```

## Optional y-cruncher VT3 injection

The public repository and release image stay 100% open source. You can download `y-cruncher` locally during flashing and inject the Linux `x86_64` binary into `/extras/y-cruncher` on the `BURNLOG` partition:

```bash
sudo burnstick flash --device /dev/sdX --with-ycruncher --profile standard
```

To use a local `.tar.xz` archive or binary instead of downloading:

```bash
sudo burnstick flash --device /dev/sdX --ycruncher-path ./y-cruncher.tar.xz
```

If `/extras/y-cruncher` is absent, the appliance marks the `y-cruncher-vt3` stage as `SKIPPED` and continues with the remaining tests.

## Profiles

Select a profile with `--profile <name>`:

| Profile | MemTest86+ passes | `stressapptest` | `y-cruncher` VT3 | `stress-ng` RAM | CPU all-core | Per-core |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| `quick` | 1 | 60s | 60s | 60s | 60s | 15s |
| `standard` | 4 | 30m | 30m | 30m | 20m | 60s |
| `thorough` | 8 | 2h | 2h | 2h | 1h | 3m |

Override the MemTest86+ pass count with `--memtest-passes <N>`. Set `--memtest-passes 0` to skip MemTest86+ and boot straight into the Linux suite.

## Reading BURNLOG and isolating faults

Each run creates `runs/<UTC-timestamp>/` on the `BURNLOG` FAT32 partition with:

- `hardware.txt`: CPU model, BIOS version, motherboard, and populated DIMM slots (`dmidecode`)
- `heartbeat.log`: 10-second timestamp, active stage, max temperature, and EDAC counters
- `kernel-mce-edac.log`: live kernel messages
- `stage1-stressapptest.log` through `stage5-per-core.log`: per-stage tool output
- `summary.json` and `REPORT.txt`: machine-readable and human-readable PASS/FAIL summary

Run `burnstick logs --path <dir-or-image>` to print a fault-isolation verdict:

- **RAM DIMM / Memory Stick**: `stressapptest`, `stress-ng-mem`, or EDAC UE failed while CPU stages passed. Test one DIMM at a time in the primary slot.
- **Single CPU Core**: The per-core sweep failed on one or more specific logical cores while memory passed. Check CPU cooling, core voltage, or replace the processor.
- **CPU IMC / Motherboard / Power**: `y-cruncher` VT3 failed, or both memory and CPU stages failed with MCE events. Check XMP/EXPO stability, VSoC/VDDQ voltages, BIOS updates, and DIMM slots.
- **Abrupt Hard Lockup / Kernel Panic**: `summary.json` is missing. Check the last line of `heartbeat.log` for the failing stage and temperature.

## Inspecting an image

Validate the GPT layout, `BURNBOOT`, `BURNLOG`, `burnstick.conf`, and `/extras/y-cruncher` without mounting:

```bash
burnstick doctor burnstick-x86_64.img
```

## Building from source

Build the Rust CLI:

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
