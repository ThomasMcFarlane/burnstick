use crate::config::BurnstickConfig;
use crate::gpt_fat::{inspect_burnlog, GptTable, SliceIo};
use anyhow::{bail, Context, Result};
use fatfs::{FileSystem, FsOptions};
use std::fs::File;
use std::path::Path;

/// Inspect a burnstick disk image and validate GPT, `BURNBOOT`, and `BURNLOG`.
pub fn run_doctor(image_path: &Path) -> Result<()> {
    let mut file =
        File::open(image_path).with_context(|| format!("open image {}", image_path.display()))?;
    let meta = file.metadata()?;
    println!(
        "Image: {} ({:.1} MiB)",
        image_path.display(),
        meta.len() as f64 / (1024.0 * 1024.0)
    );

    let gpt = GptTable::read_from(&mut file)?;
    println!(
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
        println!(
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
        println!(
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
            println!("BURNLOG: FAT32 OK");
            println!("  Profile: {}", parsed.profile);
            println!("  MemTest86+ passes: {}", parsed.memtest_passes);
            println!("  stressapptest: {}s", parsed.stressapptest_secs);
            println!("  y-cruncher VT3: {}s", parsed.ycruncher_secs);
            println!("  stress-ng mem: {}s", parsed.stress_ng_mem_secs);
            println!("  CPU stress: {}s", parsed.cpu_stress_secs);
            println!("  Per-core sweep: {}s", parsed.per_core_secs);
            println!(
                "  Auto-reboot after MemTest86+: {}",
                parsed.auto_reboot_after_memtest
            );
            println!("  Poweroff on complete: {}", parsed.poweroff_on_complete);
        }
        None => {
            bail!("BURNLOG is missing /burnstick.conf");
        }
    }

    match ycruncher_opt {
        Some(bytes) => println!(
            "  /extras/y-cruncher: injected ({:.2} MiB)",
            bytes as f64 / (1024.0 * 1024.0)
        ),
        None => println!("  /extras/y-cruncher: absent (optional)"),
    }

    Ok(())
}
