use crate::config::BurnstickConfig;
use crate::gpt_fat::{inspect_burnlog, GptTable, SliceIo};
use crate::sector_io::SectorIo;
use anyhow::{bail, Context, Result};
use fatfs::{FileSystem, FsOptions};
use std::fmt::Write as _;
use std::fs::File;
use std::path::Path;

/// Inspect a burnstick disk image and return a human-readable validation report.
pub fn inspect_doctor_report(image_path: &Path) -> Result<String> {
    let mut out = String::new();
    let file =
        File::open(image_path).with_context(|| format!("open image {}", image_path.display()))?;
    let mut file = SectorIo::from_file(file)?;
    let _ = writeln!(
        out,
        "Image: {} ({:.1} MiB)",
        image_path.display(),
        file.len() as f64 / (1024.0 * 1024.0)
    );

    let gpt = GptTable::read_from(&mut file)?;
    let _ = writeln!(
        out,
        "GPT: disk GUID {}, header CRC {}, entries CRC {}, {} partition(s)",
        hex::encode(gpt.disk_guid),
        if gpt.header_crc_valid {
            "OK"
        } else {
            "INVALID"
        },
        if gpt.entries_crc_valid {
            "OK"
        } else {
            "INVALID"
        },
        gpt.partitions.len()
    );

    if !gpt.header_crc_valid || !gpt.entries_crc_valid {
        bail!("GPT CRC validation failed");
    }

    for part in &gpt.partitions {
        let _ = writeln!(
            out,
            "  Partition {}: '{}' (LBA {}..{}, {:.1} MiB{})",
            part.index,
            part.name,
            part.first_lba,
            part.last_lba,
            part.byte_len() as f64 / (1024.0 * 1024.0),
            if part.is_efi_system() { ", EFI" } else { "" }
        );
    }

    let burnboot = gpt
        .find_by_name("BURNBOOT")
        .ok_or_else(|| anyhow::anyhow!("missing BURNBOOT partition"))?
        .clone();
    if !burnboot.is_efi_system() {
        bail!("BURNBOOT partition does not have the EFI System Partition type GUID");
    }

    // Verify BURNBOOT FAT filesystem opens cleanly.
    {
        let slice = SliceIo::new(&mut file, burnboot.byte_offset(), burnboot.byte_len())?;
        let fs =
            FileSystem::new(slice, FsOptions::new()).context("open BURNBOOT FAT filesystem")?;
        let root = fs.root_dir();
        let has_efi_boot = root
            .open_dir("EFI")
            .and_then(|d| d.open_dir("BOOT"))
            .and_then(|d| d.open_file("BOOTX64.EFI"))
            .is_ok();
        let has_burnstick_grub = root
            .open_dir("EFI")
            .and_then(|d| d.open_dir("burnstick"))
            .and_then(|d| d.open_file("grubx64.efi"))
            .is_ok();
        let _ = writeln!(
            out,
            "BURNBOOT: FAT OK, EFI/BOOT/BOOTX64.EFI {}, EFI/burnstick/grubx64.efi {}",
            if has_efi_boot { "present" } else { "missing" },
            if has_burnstick_grub {
                "present"
            } else {
                "missing"
            }
        );
    }

    let (conf_opt, ycruncher_opt) = inspect_burnlog(image_path)?;
    match conf_opt {
        Some(conf_text) => {
            let parsed = BurnstickConfig::from_conf_str(&conf_text)
                .context("parse /burnstick.conf in BURNLOG")?;
            let _ = writeln!(out, "BURNLOG: FAT32 OK");
            let _ = writeln!(out, "  Profile: {}", parsed.profile);
            let _ = writeln!(out, "  MemTest86+ passes: {}", parsed.memtest_passes);
            let _ = writeln!(out, "  stressapptest: {}s", parsed.stressapptest_secs);
            let _ = writeln!(out, "  y-cruncher VT3: {}s", parsed.ycruncher_secs);
            let _ = writeln!(out, "  stress-ng mem: {}s", parsed.stress_ng_mem_secs);
            let _ = writeln!(out, "  CPU stress: {}s", parsed.cpu_stress_secs);
            let _ = writeln!(out, "  Per-core sweep: {}s", parsed.per_core_secs);
            let _ = writeln!(
                out,
                "  Auto-reboot after MemTest86+: {}",
                parsed.auto_reboot_after_memtest
            );
            let _ = writeln!(
                out,
                "  Poweroff on complete: {}",
                parsed.poweroff_on_complete
            );
        }
        None => {
            bail!("BURNLOG is missing /burnstick.conf");
        }
    }

    match ycruncher_opt {
        Some(bytes) => {
            let _ = writeln!(
                out,
                "  /extras/y-cruncher: injected ({:.2} MiB)",
                bytes as f64 / (1024.0 * 1024.0)
            );
        }
        None => {
            let _ = writeln!(out, "  /extras/y-cruncher: absent (optional)");
        }
    }

    Ok(out)
}

/// Inspect a burnstick disk image and validate GPT, `BURNBOOT`, and `BURNLOG`.
pub fn run_doctor(image_path: &Path) -> Result<()> {
    let report = inspect_doctor_report(image_path)?;
    print!("{report}");
    Ok(())
}
