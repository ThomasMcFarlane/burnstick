use crate::devices::list_removable_devices;
use crate::gpt_fat::{
    align_up, copy_range, derive_partition_guid, encode_utf16le_name, extract_burnboot_efi,
    sync_file_or_device, GptPartition, GptTable, SliceIo, BASIC_DATA_PART_GUID,
    EFI_SYSTEM_PART_GUID, GPT_SIGNATURE, SECTOR_SIZE,
};
use anyhow::{anyhow, bail, Context, Result};
use fatfs::{format_volume, FatType, FileSystem, FormatVolumeOptions, FsOptions};
use flate2::read::GzDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// Official GitHub Releases API endpoint for Ventoy.
pub const VENTOY_RELEASES_API: &str = "https://api.github.com/repos/ventoy/Ventoy/releases/latest";

/// Default size of the official `VTOYEFI` partition (32 MiB).
pub const VTOYEFI_DEFAULT_BYTES: u64 = 32 * 1024 * 1024;

/// Minimum size for the `Ventoy` data partition (4 MiB for synthetic images; real USB drives use all remaining space).
pub const MIN_VENTOY_PART_BYTES: u64 = 4 * 1024 * 1024;

/// Threshold above which `Ventoy` is formatted as FAT32 instead of auto-sized FAT16.
const FAT32_MIN_BYTES: u64 = 34 * 1024 * 1024;

/// Metadata for the latest official Ventoy Linux release tarball.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VentoyRelease {
    pub tag_name: String,
    pub asset_name: String,
    pub download_url: String,
}

/// Extracted binary components from an official Ventoy Linux `.tar.gz` release.
#[derive(Debug, Clone)]
pub struct VentoyPayload {
    pub boot_img: Vec<u8>,
    pub core_img: Option<Vec<u8>>,
    pub vtoyefi_img: Vec<u8>,
}

/// Computed 4-partition GPT layout for a unified Ventoy and Burnstick disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnifiedGptLayout {
    pub total_lbas: u64,
    pub first_usable_lba: u64,
    pub last_usable_lba: u64,
    pub backup_lba: u64,
    pub ventoy: (u64, u64),
    pub vtoyefi: (u64, u64),
    pub burnboot: (u64, u64),
    pub burnlog: (u64, u64),
}

/// Report returned after flashing a unified Ventoy and Burnstick GPT disk.
#[derive(Debug, Clone)]
pub struct UnifiedFlashReport {
    pub ventoy: GptPartition,
    pub vtoyefi: GptPartition,
    pub burnboot: GptPartition,
    pub burnlog: GptPartition,
    pub launcher_installed: bool,
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

/// Parse GitHub Releases API JSON and locate the official Linux `.tar.gz` Ventoy asset.
pub fn parse_latest_ventoy_release(api_json: &str) -> Result<VentoyRelease> {
    let release: GitHubRelease =
        serde_json::from_str(api_json).context("parse Ventoy GitHub releases JSON")?;

    let asset = release
        .assets
        .into_iter()
        .find(|a| a.name.starts_with("ventoy-") && a.name.ends_with("-linux.tar.gz"))
        .ok_or_else(|| {
            anyhow!(
                "Ventoy release {} does not contain a Linux .tar.gz asset",
                release.tag_name
            )
        })?;

    Ok(VentoyRelease {
        tag_name: release.tag_name,
        asset_name: asset.name,
        download_url: asset.browser_download_url,
    })
}

/// Fetch metadata for the latest official Ventoy release from GitHub.
pub fn fetch_latest_ventoy_release() -> Result<VentoyRelease> {
    let resp = ureq::get(VENTOY_RELEASES_API)
        .set("User-Agent", "burnstick")
        .set("Accept", "application/vnd.github+json")
        .call()
        .context("fetch latest Ventoy release metadata from GitHub")?;
    let body = resp
        .into_string()
        .context("read Ventoy release API response")?;
    parse_latest_ventoy_release(&body)
}

/// Download the Ventoy Linux `.tar.gz` archive from `url`.
pub fn download_ventoy_tarball(url: &str) -> Result<Vec<u8>> {
    let resp = ureq::get(url)
        .set("User-Agent", "burnstick")
        .call()
        .with_context(|| format!("download Ventoy archive from {url}"))?;
    let mut bytes = Vec::new();
    resp.into_reader()
        .read_to_end(&mut bytes)
        .context("read Ventoy tarball stream")?;
    Ok(bytes)
}

/// Load and extract a Ventoy payload from a local `.tar.gz` archive.
pub fn load_ventoy_payload_from_path(path: &Path) -> Result<VentoyPayload> {
    let bytes =
        fs::read(path).with_context(|| format!("read Ventoy archive {}", path.display()))?;
    extract_ventoy_payload(&bytes)
}

/// Fetch and extract the latest official Ventoy release at flash time.
pub fn fetch_and_extract_latest_ventoy() -> Result<(VentoyRelease, VentoyPayload)> {
    let release = fetch_latest_ventoy_release()?;
    println!(
        "Downloading official Ventoy {} ({})...",
        release.tag_name, release.asset_name
    );
    let tarball = download_ventoy_tarball(&release.download_url)?;
    let payload = extract_ventoy_payload(&tarball)?;
    Ok((release, payload))
}

/// Extract `boot/boot.img`, optional `boot/core.img.xz`, and `ventoy.disk.img.xz`
/// from an official Ventoy Linux `.tar.gz` archive in pure Rust.
pub fn extract_ventoy_payload(tar_gz_bytes: &[u8]) -> Result<VentoyPayload> {
    let gz = GzDecoder::new(Cursor::new(tar_gz_bytes));
    let mut archive = tar::Archive::new(gz);

    let mut boot_img: Option<Vec<u8>> = None;
    let mut core_img: Option<Vec<u8>> = None;
    let mut vtoyefi_img: Option<Vec<u8>> = None;

    for entry in archive.entries().context("read Ventoy tar entries")? {
        let mut entry = entry.context("read Ventoy tar entry")?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry
            .path()
            .context("read Ventoy tar entry path")?
            .to_string_lossy()
            .replace('\\', "/");

        if path == "boot/boot.img" || path.ends_with("/boot/boot.img") {
            let mut raw = Vec::new();
            entry.read_to_end(&mut raw)?;
            boot_img = Some(raw);
        } else if path == "boot/core.img.xz" || path.ends_with("/boot/core.img.xz") {
            let mut compressed = Vec::new();
            entry.read_to_end(&mut compressed)?;
            let mut decompressed = Vec::new();
            let mut reader = BufReader::new(Cursor::new(compressed));
            lzma_rs::xz_decompress(&mut reader, &mut decompressed)
                .context("decompress Ventoy boot/core.img.xz")?;
            core_img = Some(decompressed);
        } else if path == "boot/ventoy.disk.img.xz"
            || path == "ventoy/ventoy.disk.img.xz"
            || path.ends_with("/ventoy.disk.img.xz")
        {
            let mut compressed = Vec::new();
            entry.read_to_end(&mut compressed)?;
            let mut decompressed = Vec::new();
            let mut reader = BufReader::new(Cursor::new(compressed));
            lzma_rs::xz_decompress(&mut reader, &mut decompressed)
                .context("decompress Ventoy ventoy.disk.img.xz")?;
            vtoyefi_img = Some(decompressed);
        }
    }

    let boot_img = boot_img.ok_or_else(|| anyhow!("Ventoy archive is missing boot/boot.img"))?;
    let vtoyefi_img =
        vtoyefi_img.ok_or_else(|| anyhow!("Ventoy archive is missing ventoy.disk.img.xz"))?;

    if vtoyefi_img.is_empty() {
        bail!("extracted Ventoy VTOYEFI partition image is empty");
    }

    Ok(VentoyPayload {
        boot_img,
        core_img,
        vtoyefi_img,
    })
}

/// Generate `/ventoy/ventoy.json` for the unified Ventoy partition.
///
/// Defaults Ventoy to `/burnstick.efi` (`Burnstick Hardware Burn-In`) with a 1-second
/// auto-boot timeout so touchscreen-only machines boot straight into the Burnstick GUI.
pub fn generate_ventoy_json() -> String {
    serde_json::to_string_pretty(&serde_json::json!({
        "control": [
            { "VTOY_DEFAULT_IMAGE": "/burnstick.efi" },
            { "VTOY_MENU_TIMEOUT": "1" }
        ],
        "theme": {
            "display_mode": "CLI"
        },
        "menu_alias": [
            {
                "image": "/burnstick.efi",
                "alias": "Burnstick Hardware Burn-In"
            }
        ]
    }))
    .expect("serialise ventoy.json")
        + "\n"
}

/// Generate `/ventoy/ventoy_grub.cfg` for Ventoy's custom menu (F6).
///
/// Provides a single Burnstick entry with zero duplicate MemTest86+ entry.
pub fn generate_ventoy_grub_cfg() -> String {
    r#"menuentry "Burnstick Hardware Burn-In" --class=burnstick {
    insmod part_gpt
    insmod fat
    insmod search_label
    insmod chain
    if search --no-floppy --label --set=burnboot BURNBOOT; then
        chainloader ($burnboot)/EFI/burnstick/grubx64.efi
    else
        echo "BURNBOOT partition not found."
        sleep 3
    fi
}
"#
    .to_string()
}

/// Compute the 4-partition unified GPT layout (`Ventoy`, `VTOYEFI`, `BURNBOOT`, `BURNLOG`).
pub fn plan_unified_gpt_layout(
    total_bytes: u64,
    vtoyefi_bytes: u64,
    burnboot_sectors: u64,
    burnlog_sectors: u64,
) -> Result<UnifiedGptLayout> {
    let total_lbas = total_bytes / SECTOR_SIZE;
    if total_lbas < 4096 {
        bail!("target disk is too small ({total_bytes} bytes) for a unified Ventoy GPT layout");
    }

    let first_usable_lba = 34u64;
    let backup_lba = total_lbas - 1;
    let last_usable_lba = total_lbas - 34;

    let align = 2048u64; // 1 MiB alignment
    let vtoyefi_sectors = align_up(vtoyefi_bytes.div_ceil(SECTOR_SIZE), align);
    let burnboot_aligned = align_up(burnboot_sectors, align);
    let burnlog_aligned = align_up(burnlog_sectors, align);
    let min_ventoy_sectors = align_up(MIN_VENTOY_PART_BYTES / SECTOR_SIZE, align);

    let ventoy_first = align; // LBA 2048
    let usable_from_2048 = last_usable_lba
        .checked_sub(ventoy_first)
        .and_then(|v| v.checked_add(1))
        .ok_or_else(|| anyhow!("target disk has insufficient usable sectors"))?;

    let reserved_tail = vtoyefi_sectors
        .checked_add(burnboot_aligned)
        .and_then(|v| v.checked_add(burnlog_aligned))
        .ok_or_else(|| anyhow!("partition size overflow"))?;

    if usable_from_2048 < reserved_tail + min_ventoy_sectors {
        let required_mib = ((reserved_tail + min_ventoy_sectors + ventoy_first + 34) * SECTOR_SIZE)
            as f64
            / (1024.0 * 1024.0);
        let actual_mib = total_bytes as f64 / (1024.0 * 1024.0);
        bail!(
            "target disk is too small for unified Ventoy + Burnstick layout: need at least {required_mib:.1} MiB, found {actual_mib:.1} MiB"
        );
    }

    let raw_ventoy_sectors = usable_from_2048 - reserved_tail;
    let ventoy_sectors = (raw_ventoy_sectors / align) * align;
    let ventoy_last = ventoy_first + ventoy_sectors - 1;

    let vtoyefi_first = align_up(ventoy_last + 1, align);
    let vtoyefi_last = vtoyefi_first + vtoyefi_sectors - 1;

    let burnboot_first = align_up(vtoyefi_last + 1, align);
    let burnboot_last = burnboot_first + burnboot_sectors - 1;

    let burnlog_first = align_up(burnboot_last + 1, align);
    let burnlog_last = burnlog_first + burnlog_sectors - 1;

    if burnlog_last > last_usable_lba {
        bail!(
            "computed BURNLOG end LBA ({burnlog_last}) exceeds last usable LBA ({last_usable_lba})"
        );
    }

    Ok(UnifiedGptLayout {
        total_lbas,
        first_usable_lba,
        last_usable_lba,
        backup_lba,
        ventoy: (ventoy_first, ventoy_last),
        vtoyefi: (vtoyefi_first, vtoyefi_last),
        burnboot: (burnboot_first, burnboot_last),
        burnlog: (burnlog_first, burnlog_last),
    })
}

/// Detect the byte length of a target block device or regular file.
pub fn detect_target_size_bytes(target_dev: &Path, file: &mut File) -> Result<u64> {
    if let Ok(meta) = file.metadata() {
        if meta.len() > 0 {
            return Ok(meta.len());
        }
    }

    if let Ok(end) = file.seek(SeekFrom::End(0)) {
        if end > 0 {
            return Ok(end);
        }
    }

    if let Ok(devs) = list_removable_devices() {
        let target_str = target_dev.to_string_lossy();
        if let Some(found) = devs
            .into_iter()
            .find(|d| d.path == target_str && d.size_bytes > 0)
        {
            return Ok(found.size_bytes);
        }
    }

    #[cfg(target_os = "linux")]
    if let Some(name) = target_dev.file_name().and_then(|n| n.to_str()) {
        let sys_size = Path::new("/sys/block").join(name).join("size");
        if let Ok(text) = fs::read_to_string(sys_size) {
            if let Ok(sectors) = text.trim().parse::<u64>() {
                if sectors > 0 {
                    return Ok(sectors * SECTOR_SIZE);
                }
            }
        }
    }

    bail!(
        "unable to determine size of target device {}. Create or size the file first, or pass --no-ventoy.",
        target_dev.display()
    )
}

/// Flash a unified 4-partition GPT disk (`Ventoy`, `VTOYEFI`, `BURNBOOT`, `BURNLOG`)
/// onto `target_dev` using a staged Burnstick raw image and an official Ventoy payload.
pub fn flash_unified_ventoy_disk(
    source_img: &Path,
    target_dev: &Path,
    payload: &VentoyPayload,
) -> Result<UnifiedFlashReport> {
    let mut src =
        File::open(source_img).with_context(|| format!("open source {}", source_img.display()))?;
    let src_gpt = GptTable::read_from(&mut src).context("parse source burnstick GPT")?;
    if !src_gpt.header_crc_valid || !src_gpt.entries_crc_valid {
        bail!("source burnstick image has invalid GPT CRCs");
    }

    let src_burnboot = src_gpt
        .find_by_name("BURNBOOT")
        .ok_or_else(|| anyhow!("source image is missing BURNBOOT partition"))?
        .clone();
    let src_burnlog = src_gpt
        .find_by_name("BURNLOG")
        .ok_or_else(|| anyhow!("source image is missing BURNLOG partition"))?
        .clone();

    let burnstick_efi = extract_burnboot_efi(source_img)?;

    let mut dst = OpenOptions::new()
        .read(true)
        .write(true)
        .open(target_dev)
        .with_context(|| format!("open target device {}", target_dev.display()))?;

    let total_bytes = detect_target_size_bytes(target_dev, &mut dst)?;
    let layout = plan_unified_gpt_layout(
        total_bytes,
        payload.vtoyefi_img.len() as u64,
        src_burnboot.sector_len(),
        src_burnlog.sector_len(),
    )?;

    // 1. Write protective MBR at LBA 0 (preserving Ventoy MBR bootstrap code when present).
    let mut mbr = [0u8; 512];
    if payload.boot_img.len() >= 440 {
        mbr[0..440].copy_from_slice(&payload.boot_img[0..440]);
    }
    mbr[446 + 4] = 0xEE; // GPT protective partition type
    mbr[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
    let mbr_sectors = (layout.total_lbas - 1).min(u32::MAX as u64) as u32;
    mbr[446 + 12..446 + 16].copy_from_slice(&mbr_sectors.to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;

    dst.seek(SeekFrom::Start(0))?;
    dst.write_all(&mbr).context("write protective MBR")?;

    // 2. Write Partition 1 (Ventoy): format as pure-Rust FAT32/FAT16 and populate config + launcher.
    let ventoy_offset = layout.ventoy.0 * SECTOR_SIZE;
    let ventoy_len = (layout.ventoy.1 - layout.ventoy.0 + 1) * SECTOR_SIZE;
    {
        let mut slice = SliceIo::new(&mut dst, ventoy_offset, ventoy_len)?;
        let mut fmt_opts = FormatVolumeOptions::new().volume_label(*b"Ventoy     ");
        if ventoy_len >= FAT32_MIN_BYTES {
            fmt_opts = fmt_opts.fat_type(FatType::Fat32);
        }
        format_volume(&mut slice, fmt_opts).context("format Ventoy partition")?;
    }

    let launcher_installed = {
        let slice = SliceIo::new(&mut dst, ventoy_offset, ventoy_len)?;
        let fs = FileSystem::new(slice, FsOptions::new()).context("open Ventoy FAT filesystem")?;
        let installed;
        {
            let root = fs.root_dir();
            let ventoy_dir = root
                .create_dir("ventoy")
                .context("create /ventoy directory")?;

            let mut json_file = ventoy_dir
                .create_file("ventoy.json")
                .context("create /ventoy/ventoy.json")?;
            json_file.truncate()?;
            json_file.write_all(generate_ventoy_json().as_bytes())?;
            json_file.flush()?;

            let mut grub_file = ventoy_dir
                .create_file("ventoy_grub.cfg")
                .context("create /ventoy/ventoy_grub.cfg")?;
            grub_file.truncate()?;
            grub_file.write_all(generate_ventoy_grub_cfg().as_bytes())?;
            grub_file.flush()?;

            if let Some(efi_bytes) = &burnstick_efi {
                let mut efi_file = root
                    .create_file("burnstick.efi")
                    .context("create /burnstick.efi")?;
                efi_file.truncate()?;
                efi_file.write_all(efi_bytes)?;
                efi_file.flush()?;
                installed = true;
            } else {
                installed = false;
            }
        }
        fs.unmount().context("flush Ventoy filesystem")?;
        installed
    };

    // 3. Write Partition 2 (VTOYEFI) verbatim.
    dst.seek(SeekFrom::Start(layout.vtoyefi.0 * SECTOR_SIZE))?;
    dst.write_all(&payload.vtoyefi_img)
        .context("write VTOYEFI partition image")?;

    // 4. Copy Partition 3 (BURNBOOT) and Partition 4 (BURNLOG) from the staged burnstick image.
    copy_range(
        &mut src,
        src_burnboot.byte_offset(),
        &mut dst,
        layout.burnboot.0 * SECTOR_SIZE,
        src_burnboot.byte_len(),
    )
    .context("write BURNBOOT partition payload")?;

    copy_range(
        &mut src,
        src_burnlog.byte_offset(),
        &mut dst,
        layout.burnlog.0 * SECTOR_SIZE,
        src_burnlog.byte_len(),
    )
    .context("write BURNLOG partition payload")?;

    // 5. Build and write primary and backup GPT partition tables and headers.
    let disk_guid = derive_disk_guid(target_dev, total_bytes);
    let mut entries = vec![0u8; 128 * 128];

    write_gpt_entry(
        &mut entries[0..128],
        &BASIC_DATA_PART_GUID,
        &derive_partition_guid(&disk_guid, "Ventoy"),
        layout.ventoy.0,
        layout.ventoy.1,
        "Ventoy",
    );
    write_gpt_entry(
        &mut entries[128..256],
        &EFI_SYSTEM_PART_GUID,
        &derive_partition_guid(&disk_guid, "VTOYEFI"),
        layout.vtoyefi.0,
        layout.vtoyefi.1,
        "VTOYEFI",
    );
    write_gpt_entry(
        &mut entries[256..384],
        &EFI_SYSTEM_PART_GUID,
        &derive_partition_guid(&disk_guid, "BURNBOOT"),
        layout.burnboot.0,
        layout.burnboot.1,
        "BURNBOOT",
    );
    write_gpt_entry(
        &mut entries[384..512],
        &BASIC_DATA_PART_GUID,
        &derive_partition_guid(&disk_guid, "BURNLOG"),
        layout.burnlog.0,
        layout.burnlog.1,
        "BURNLOG",
    );

    let entries_crc = crc32fast::hash(&entries);
    let entries_sectors = (entries.len() as u64).div_ceil(SECTOR_SIZE);
    let backup_entries_lba = layout.backup_lba - entries_sectors;

    let primary_hdr = build_gpt_header(
        1,
        layout.backup_lba,
        layout.first_usable_lba,
        layout.last_usable_lba,
        &disk_guid,
        2,
        entries_crc,
    );
    let backup_hdr = build_gpt_header(
        layout.backup_lba,
        1,
        layout.first_usable_lba,
        layout.last_usable_lba,
        &disk_guid,
        backup_entries_lba,
        entries_crc,
    );

    dst.seek(SeekFrom::Start(2 * SECTOR_SIZE))?;
    dst.write_all(&entries)
        .context("write primary GPT partition entries")?;
    dst.seek(SeekFrom::Start(SECTOR_SIZE))?;
    dst.write_all(&primary_hdr)
        .context("write primary GPT header")?;

    dst.seek(SeekFrom::Start(backup_entries_lba * SECTOR_SIZE))?;
    dst.write_all(&entries)
        .context("write backup GPT partition entries")?;
    dst.seek(SeekFrom::Start(layout.backup_lba * SECTOR_SIZE))?;
    dst.write_all(&backup_hdr)
        .context("write backup GPT header")?;

    dst.flush()?;
    sync_file_or_device(&dst).context("sync target device")?;

    // 6. Verify primary and backup GPT CRCs on read-back.
    let verified = GptTable::read_from(&mut dst).context("verify primary GPT after flash")?;
    if !verified.header_crc_valid || !verified.entries_crc_valid {
        bail!("primary GPT CRC verification failed after unified Ventoy flash");
    }
    let verified_backup = GptTable::read_at_lba(&mut dst, verified.backup_lba)
        .context("verify backup GPT after flash")?;
    if !verified_backup.header_crc_valid || !verified_backup.entries_crc_valid {
        bail!("backup GPT CRC verification failed after unified Ventoy flash");
    }

    Ok(UnifiedFlashReport {
        ventoy: verified
            .find_by_name("Ventoy")
            .ok_or_else(|| anyhow!("Ventoy partition missing after flash"))?
            .clone(),
        vtoyefi: verified
            .find_by_name("VTOYEFI")
            .ok_or_else(|| anyhow!("VTOYEFI partition missing after flash"))?
            .clone(),
        burnboot: verified
            .find_by_name("BURNBOOT")
            .ok_or_else(|| anyhow!("BURNBOOT partition missing after flash"))?
            .clone(),
        burnlog: verified
            .find_by_name("BURNLOG")
            .ok_or_else(|| anyhow!("BURNLOG partition missing after flash"))?
            .clone(),
        launcher_installed,
    })
}

/// Update `/burnstick.efi` on an existing FAT-formatted `Ventoy` partition in place
/// without modifying any `.iso` files. Returns `Ok(true)` if updated, `Ok(false)` if
/// the disk has no FAT-formatted `Ventoy` partition.
pub fn update_ventoy_burnstick_launcher(target_dev: &Path, efi_bytes: &[u8]) -> Result<bool> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(target_dev)
        .with_context(|| format!("open target device {}", target_dev.display()))?;

    let gpt = GptTable::read_from(&mut file)?;
    let Some(ventoy_part) = gpt.find_by_name("Ventoy").cloned() else {
        return Ok(false);
    };

    let slice = SliceIo::new(&mut file, ventoy_part.byte_offset(), ventoy_part.byte_len())?;
    let Ok(fs) = FileSystem::new(slice, FsOptions::new()) else {
        // Ventoy partition may be exFAT or NTFS; leave it untouched.
        return Ok(false);
    };

    {
        let root = fs.root_dir();
        let mut efi_file = root
            .create_file("burnstick.efi")
            .context("update /burnstick.efi on Ventoy partition")?;
        efi_file.truncate()?;
        efi_file.write_all(efi_bytes)?;
        efi_file.flush()?;

        let ventoy_dir = root
            .open_dir("ventoy")
            .or_else(|_| root.create_dir("ventoy"))
            .context("open or create /ventoy directory")?;
        let mut json_file = ventoy_dir
            .create_file("ventoy.json")
            .context("update /ventoy/ventoy.json")?;
        json_file.truncate()?;
        json_file.write_all(generate_ventoy_json().as_bytes())?;
        json_file.flush()?;
    }
    fs.unmount().context("flush Ventoy filesystem")?;
    sync_file_or_device(&file)?;
    Ok(true)
}

fn derive_disk_guid(target_dev: &Path, total_bytes: u64) -> [u8; 16] {
    let mut hasher = Sha256::new();
    hasher.update(b"burnstick-ventoy-gpt-v1");
    hasher.update(target_dev.to_string_lossy().as_bytes());
    hasher.update(total_bytes.to_le_bytes());
    let digest = hasher.finalize();
    let mut guid = [0u8; 16];
    guid.copy_from_slice(&digest[..16]);
    guid[7] = (guid[7] & 0x0F) | 0x40;
    guid[8] = (guid[8] & 0x3F) | 0x80;
    guid
}

fn write_gpt_entry(
    slot: &mut [u8],
    type_guid: &[u8; 16],
    part_guid: &[u8; 16],
    first_lba: u64,
    last_lba: u64,
    name: &str,
) {
    slot.fill(0);
    slot[0..16].copy_from_slice(type_guid);
    slot[16..32].copy_from_slice(part_guid);
    slot[32..40].copy_from_slice(&first_lba.to_le_bytes());
    slot[40..48].copy_from_slice(&last_lba.to_le_bytes());
    slot[56..128].copy_from_slice(&encode_utf16le_name(name));
}

fn build_gpt_header(
    current_lba: u64,
    backup_lba: u64,
    first_usable_lba: u64,
    last_usable_lba: u64,
    disk_guid: &[u8; 16],
    part_entries_lba: u64,
    entries_crc: u32,
) -> [u8; 512] {
    let mut hdr = [0u8; 512];
    hdr[0..8].copy_from_slice(GPT_SIGNATURE);
    hdr[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    hdr[12..16].copy_from_slice(&92u32.to_le_bytes());
    hdr[24..32].copy_from_slice(&current_lba.to_le_bytes());
    hdr[32..40].copy_from_slice(&backup_lba.to_le_bytes());
    hdr[40..48].copy_from_slice(&first_usable_lba.to_le_bytes());
    hdr[48..56].copy_from_slice(&last_usable_lba.to_le_bytes());
    hdr[56..72].copy_from_slice(disk_guid);
    hdr[72..80].copy_from_slice(&part_entries_lba.to_le_bytes());
    hdr[80..84].copy_from_slice(&128u32.to_le_bytes());
    hdr[84..88].copy_from_slice(&128u32.to_le_bytes());
    hdr[88..92].copy_from_slice(&entries_crc.to_le_bytes());
    let hdr_crc = crc32fast::hash(&hdr[..92]);
    hdr[16..20].copy_from_slice(&hdr_crc.to_le_bytes());
    hdr
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BurnstickConfig, Profile};
    use crate::gpt_fat::{inspect_burnlog, patch_burnlog, test_helpers::create_synthetic_image};
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use tempfile::tempdir;

    fn make_synthetic_ventoy_tar_gz(
        boot_img: &[u8],
        core_img: Option<&[u8]>,
        vtoyefi_img: &[u8],
    ) -> Vec<u8> {
        let mut tar_buf = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_buf);

            let mut boot_hdr = tar::Header::new_gnu();
            boot_hdr.set_size(boot_img.len() as u64);
            boot_hdr.set_cksum();
            builder
                .append_data(&mut boot_hdr, "ventoy-1.1.05/boot/boot.img", boot_img)
                .unwrap();

            if let Some(core) = core_img {
                let mut core_xz = Vec::new();
                lzma_rs::xz_compress(&mut Cursor::new(core), &mut core_xz).unwrap();
                let mut core_hdr = tar::Header::new_gnu();
                core_hdr.set_size(core_xz.len() as u64);
                core_hdr.set_cksum();
                builder
                    .append_data(
                        &mut core_hdr,
                        "ventoy-1.1.05/boot/core.img.xz",
                        Cursor::new(core_xz),
                    )
                    .unwrap();
            }

            let mut efi_xz = Vec::new();
            lzma_rs::xz_compress(&mut Cursor::new(vtoyefi_img), &mut efi_xz).unwrap();
            let mut efi_hdr = tar::Header::new_gnu();
            efi_hdr.set_size(efi_xz.len() as u64);
            efi_hdr.set_cksum();
            builder
                .append_data(
                    &mut efi_hdr,
                    "ventoy-1.1.05/boot/ventoy.disk.img.xz",
                    Cursor::new(efi_xz),
                )
                .unwrap();

            builder.finish().unwrap();
        }

        let mut gz_encoder = GzEncoder::new(Vec::new(), Compression::default());
        gz_encoder.write_all(&tar_buf).unwrap();
        gz_encoder.finish().unwrap()
    }

    #[test]
    fn parses_latest_ventoy_release_json() {
        let json = r#"{
            "tag_name": "v1.1.05",
            "assets": [
                {
                    "name": "ventoy-1.1.05-windows.zip",
                    "browser_download_url": "https://example.com/ventoy-1.1.05-windows.zip"
                },
                {
                    "name": "ventoy-1.1.05-linux.tar.gz",
                    "browser_download_url": "https://example.com/ventoy-1.1.05-linux.tar.gz"
                }
            ]
        }"#;

        let rel = parse_latest_ventoy_release(json).unwrap();
        assert_eq!(rel.tag_name, "v1.1.05");
        assert_eq!(rel.asset_name, "ventoy-1.1.05-linux.tar.gz");
        assert_eq!(
            rel.download_url,
            "https://example.com/ventoy-1.1.05-linux.tar.gz"
        );
    }

    #[test]
    fn extracts_ventoy_payload_in_pure_rust() {
        let boot = vec![0xEB; 512];
        let core = b"GRUB_CORE_IMG_PAYLOAD".to_vec();
        let vtoyefi = vec![0x5Au8; 64 * 1024];

        let tar_gz = make_synthetic_ventoy_tar_gz(&boot, Some(&core), &vtoyefi);
        let payload = extract_ventoy_payload(&tar_gz).unwrap();

        assert_eq!(payload.boot_img, boot);
        assert_eq!(payload.core_img.as_deref(), Some(core.as_slice()));
        assert_eq!(payload.vtoyefi_img, vtoyefi);
    }

    #[test]
    fn ventoy_configs_have_single_burnstick_entry_and_no_timeout() {
        let json_text = generate_ventoy_json();
        let parsed: serde_json::Value = serde_json::from_str(&json_text).unwrap();
        assert_eq!(parsed["control"][0]["VTOY_DEFAULT_IMAGE"], "/burnstick.efi");
        assert_eq!(parsed["control"][1]["VTOY_MENU_TIMEOUT"], "1");
        assert_eq!(parsed["menu_alias"][0]["image"], "/burnstick.efi");
        assert_eq!(
            parsed["menu_alias"][0]["alias"],
            "Burnstick Hardware Burn-In"
        );
        assert!(!json_text.contains("memtest"));

        let grub = generate_ventoy_grub_cfg();
        assert!(grub.contains("Burnstick Hardware Burn-In"));
        assert!(grub.contains("/EFI/burnstick/grubx64.efi"));
        assert!(!grub.to_ascii_lowercase().contains("memtest"));
    }

    #[test]
    fn unified_gpt_layout_allocates_four_aligned_partitions() {
        // 1 GiB disk, 32 MiB VTOYEFI, 256 MiB BURNBOOT, 256 MiB BURNLOG
        let layout = plan_unified_gpt_layout(
            1024 * 1024 * 1024,
            VTOYEFI_DEFAULT_BYTES,
            256 * 2048,
            256 * 2048,
        )
        .unwrap();

        assert_eq!(layout.ventoy.0, 2048);
        assert_eq!(layout.vtoyefi.0 % 2048, 0);
        assert_eq!(layout.burnboot.0 % 2048, 0);
        assert_eq!(layout.burnlog.0 % 2048, 0);
        assert!(layout.ventoy.1 < layout.vtoyefi.0);
        assert!(layout.vtoyefi.1 < layout.burnboot.0);
        assert!(layout.burnboot.1 < layout.burnlog.0);
        assert!(layout.burnlog.1 <= layout.last_usable_lba);
    }

    #[test]
    fn unified_gpt_layout_rejects_undersized_disk() {
        let err = plan_unified_gpt_layout(
            128 * 1024 * 1024,
            VTOYEFI_DEFAULT_BYTES,
            256 * 2048,
            256 * 2048,
        )
        .unwrap_err();
        assert!(err.to_string().contains("too small"), "unexpected: {err}");
    }

    #[test]
    fn flash_unified_ventoy_disk_writes_all_four_partitions_and_configs() {
        let dir = tempdir().unwrap();
        let src_img = dir.path().join("burnstick.img");
        let target_disk = dir.path().join("usb-disk.img");

        create_synthetic_image(&src_img).unwrap();
        // Inject a synthetic EFI binary into source BURNBOOT so /burnstick.efi is created.
        let fake_efi = b"MZ\x90\x00FAKE_BURNSTICK_GRUBX64_EFI";
        {
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&src_img)
                .unwrap();
            let gpt = GptTable::read_from(&mut f).unwrap();
            let boot = gpt.find_by_name("BURNBOOT").unwrap().clone();
            let slice = SliceIo::new(&mut f, boot.byte_offset(), boot.byte_len()).unwrap();
            let fs = FileSystem::new(slice, FsOptions::new()).unwrap();
            {
                let efi = fs.root_dir().create_dir("EFI").unwrap();
                let bs = efi.create_dir("burnstick").unwrap();
                let mut ef = bs.create_file("grubx64.efi").unwrap();
                ef.write_all(fake_efi).unwrap();
            }
            fs.unmount().unwrap();
        }

        let cfg = BurnstickConfig::for_profile(Profile::Quick);
        patch_burnlog(&src_img, &cfg.to_conf_string(), None, None).unwrap();

        // Create a 128 MiB target disk image.
        {
            let f = File::create(&target_disk).unwrap();
            f.set_len(128 * 1024 * 1024).unwrap();
        }

        let vtoyefi_sentinel = vec![0x3Cu8; 2 * 1024 * 1024];
        let payload = VentoyPayload {
            boot_img: vec![0x90u8; 512],
            core_img: None,
            vtoyefi_img: vtoyefi_sentinel.clone(),
        };

        let report = flash_unified_ventoy_disk(&src_img, &target_disk, &payload).unwrap();
        assert!(report.launcher_installed);
        assert_eq!(report.ventoy.index, 1);
        assert_eq!(report.vtoyefi.index, 2);
        assert_eq!(report.burnboot.index, 3);
        assert_eq!(report.burnlog.index, 4);
        assert!(!report.ventoy.is_efi_system());
        assert!(report.vtoyefi.is_efi_system());
        assert!(report.burnboot.is_efi_system());
        assert!(!report.burnlog.is_efi_system());

        // Verify VTOYEFI written verbatim.
        let mut df = File::open(&target_disk).unwrap();
        let mut read_vtoyefi = vec![0u8; vtoyefi_sentinel.len()];
        df.seek(SeekFrom::Start(report.vtoyefi.byte_offset()))
            .unwrap();
        df.read_exact(&mut read_vtoyefi).unwrap();
        assert_eq!(read_vtoyefi, vtoyefi_sentinel);

        // Verify Ventoy partition contains /ventoy/ventoy.json, /ventoy/ventoy_grub.cfg, and /burnstick.efi.
        {
            let slice = SliceIo::new(
                &mut df,
                report.ventoy.byte_offset(),
                report.ventoy.byte_len(),
            )
            .unwrap();
            let fs = FileSystem::new(slice, FsOptions::new()).unwrap();
            let root = fs.root_dir();

            let mut efi_read = Vec::new();
            root.open_file("burnstick.efi")
                .unwrap()
                .read_to_end(&mut efi_read)
                .unwrap();
            assert_eq!(efi_read, fake_efi);

            let vdir = root.open_dir("ventoy").unwrap();
            let mut json_read = String::new();
            vdir.open_file("ventoy.json")
                .unwrap()
                .read_to_string(&mut json_read)
                .unwrap();
            assert!(json_read.contains("Burnstick Hardware Burn-In"));

            let mut grub_read = String::new();
            vdir.open_file("ventoy_grub.cfg")
                .unwrap()
                .read_to_string(&mut grub_read)
                .unwrap();
            assert!(grub_read.contains("chainloader ($burnboot)/EFI/burnstick/grubx64.efi"));
        }

        // Verify BURNLOG is intact.
        let (conf, _) = inspect_burnlog(&target_disk).unwrap();
        assert_eq!(conf.as_deref(), Some(cfg.to_conf_string().as_str()));
    }
}
