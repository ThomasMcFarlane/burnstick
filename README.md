# burnstick

Fully automatic bootable USB RAM and CPU burn-in appliance.

- Bare-metal **MemTest86+** (auto-reboots on pass into the Linux test stage)
- Minimal Linux burn-in appliance (`stressapptest`, `stress-ng --vm --verify`, CPU/AVX stress, optional `y-cruncher` VT3, continuous kernel MCE/EDAC decoding)
- Persistent writable **BURNLOG** partition on the USB stick that survives panics and reboots
- Precompiled **Rust CLI (`burnstick`)** in GitHub Releases that flashes the USB stick directly and can download and inject `y-cruncher` locally
