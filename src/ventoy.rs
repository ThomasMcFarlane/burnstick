use crate::exfat::{self, ExfatVolume};
use crate::gpt_fat::{
    align_up, copy_range, extract_burnboot_efi, open_source_image, random_guid, read_fat_file,
    write_fat_file, write_gpt_entry, GptPartition, GptTable, SliceIo, BASIC_DATA_PART_GUID,
    EFI_SYSTEM_PART_GUID, GPT_SIGNATURE, SECTOR_SIZE,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use fatfs::{FileSystem, FsOptions};
use flate2::read::GzDecoder;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// Reviewed Ventoy release. Change all three constants together.
pub const VENTOY_VERSION: &str = "1.1.19";
pub const VENTOY_URL: &str =
    "https://github.com/ventoy/Ventoy/releases/download/v1.1.19/ventoy-1.1.19-linux.tar.gz";
pub const VENTOY_SHA256: &str = "7eaa775fc5ecaef75ee81b5f0e98c976560db8e1d4032190ea8d70144da1e4a9";

/// Default size of the official `VTOYEFI` partition (32 MiB).
pub const VTOYEFI_DEFAULT_BYTES: u64 = 32 * 1024 * 1024;

/// Minimum size for the `Ventoy` data partition (4 MiB for synthetic images; real USB drives use all remaining space).
pub const MIN_VENTOY_PART_BYTES: u64 = 4 * 1024 * 1024;

/// Largest `ventoy.json` that Burnstick reads.
const MAX_JSON_BYTES: u64 = 1024 * 1024;

/// First sector of Ventoy's BIOS core image on a GPT disk.
const CORE_IMG_LBA: u64 = 34;
/// The core image must end before the first partition at LBA 2048.
const CORE_IMG_MAX_SECTORS: u64 = 2014;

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

/// Reject a Ventoy archive that is not the reviewed release.
fn verify_ventoy_archive(archive: &[u8]) -> Result<()> {
    let actual = hex::encode(Sha256::digest(archive));
    ensure!(
        actual == VENTOY_SHA256,
        "SHA-256 mismatch for Ventoy {VENTOY_VERSION}: expected {VENTOY_SHA256}, got {actual}"
    );
    Ok(())
}

/// Load a Ventoy payload from a local `.tar.gz` archive. Only the reviewed release is accepted.
pub fn load_ventoy_payload_from_path(path: &Path) -> Result<VentoyPayload> {
    let bytes =
        fs::read(path).with_context(|| format!("read Ventoy archive {}", path.display()))?;
    verify_ventoy_archive(&bytes)
        .with_context(|| format!("{} was not used. Download {VENTOY_URL}", path.display()))?;
    extract_ventoy_payload(&bytes)
}

/// Download, verify and extract the reviewed Ventoy release.
pub fn download_ventoy_payload() -> Result<VentoyPayload> {
    println!("Downloading official Ventoy {VENTOY_VERSION}...");
    let resp = crate::net::get(VENTOY_URL)?;
    let bar = crate::flash::make_progress_bar(crate::net::content_length(&resp));
    let mut archive = Vec::new();
    crate::net::save_body(resp, &mut archive, |n| bar.inc(n))?;
    bar.finish_and_clear();
    verify_ventoy_archive(&archive)?;
    println!("SHA-256 verified: {VENTOY_SHA256}");
    extract_ventoy_payload(&archive)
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
    merge_ventoy_json("{}").expect("an empty object merges")
}

/// Add the Burnstick settings that an existing `ventoy.json` lacks. All settings of the user win.
/// Returns `None` when the file is not a JSON object, because then it must stay unchanged.
fn merge_ventoy_json(existing: &str) -> Option<String> {
    // Windows editors may add a byte order mark.
    let mut root: Value = serde_json::from_str(existing.trim_start_matches('\u{feff}')).ok()?;
    let object = root.as_object_mut()?;

    let control = object
        .entry("control")
        .or_insert_with(|| json!([]))
        .as_array_mut()?;
    for (key, value) in [
        ("VTOY_DEFAULT_IMAGE", "/burnstick.efi"),
        ("VTOY_MENU_TIMEOUT", "1"),
    ] {
        if !control.iter().any(|item| item.get(key).is_some()) {
            control.push(json!({ key: value }));
        }
    }
    object
        .entry("theme")
        .or_insert_with(|| json!({ "display_mode": "CLI" }));
    let aliases = object
        .entry("menu_alias")
        .or_insert_with(|| json!([]))
        .as_array_mut()?;
    if !aliases.iter().any(|item| item["image"] == "/burnstick.efi") {
        aliases.push(json!({
            "image": "/burnstick.efi",
            "alias": "Burnstick Hardware Burn-In"
        }));
    }
    Some(serde_json::to_string_pretty(&root).ok()? + "\n")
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

/// Build the protective MBR and the BIOS core image, as `VentoyWorker.sh` does for GPT disks.
fn build_boot_area(payload: &VentoyPayload, total_lbas: u64) -> Result<([u8; 512], Vec<u8>)> {
    let mut mbr = [0u8; 512];
    let mut core = Vec::new();
    // The MBR boot code only works together with the core image, so install both or neither.
    if let Some(image) = &payload.core_img {
        ensure!(
            payload.boot_img.len() >= 440,
            "Ventoy boot.img is only {} bytes long",
            payload.boot_img.len()
        );
        mbr[0..440].copy_from_slice(&payload.boot_img[0..440]);
        // Load the core image from LBA 34 instead of LBA 1.
        mbr[92] = CORE_IMG_LBA as u8;

        core.extend_from_slice(image);
        core.truncate((CORE_IMG_MAX_SECTORS * SECTOR_SIZE) as usize);
        core.resize(core.len().next_multiple_of(SECTOR_SIZE as usize), 0);
        // The block list of the first core sector holds the LBA of the second one.
        let second = 17_908 - (CORE_IMG_LBA * SECTOR_SIZE) as usize;
        ensure!(core.len() > second, "Ventoy core.img is too small");
        core[second] = CORE_IMG_LBA as u8 + 1;
    }
    // Ventoy finds its own disk by this UUID and signature.
    mbr[384..400].copy_from_slice(&random_guid()?);
    mbr[440..444].copy_from_slice(&random_guid()?[..4]);
    mbr[446 + 1..446 + 4].copy_from_slice(&[0x00, 0x02, 0x00]);
    mbr[446 + 4] = 0xEE; // GPT protective partition type
    mbr[446 + 5..446 + 8].fill(0xFF);
    mbr[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
    let mbr_sectors = (total_lbas - 1).min(u64::from(u32::MAX)) as u32;
    mbr[446 + 12..446 + 16].copy_from_slice(&mbr_sectors.to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    Ok((mbr, core))
}

fn write_lba<D: Write + Seek>(dev: &mut D, lba: u64, bytes: &[u8], what: &str) -> Result<()> {
    dev.seek(SeekFrom::Start(lba * SECTOR_SIZE))?;
    dev.write_all(bytes)
        .with_context(|| format!("write {what}"))
}

/// Write a unified 4-partition GPT disk (`Ventoy`, `VTOYEFI`, `BURNBOOT`, `BURNLOG`) to a disk of
/// `total_bytes` bytes. Everything on the disk is lost. The caller must call
/// [`crate::sector_io::SectorIo::finish`].
pub fn flash_unified_ventoy_disk<D: Read + Write + Seek>(
    source_img: &Path,
    dev: &mut D,
    total_bytes: u64,
    payload: &VentoyPayload,
) -> Result<UnifiedFlashReport> {
    // Check everything that can fail before the first write.
    let mut src = open_source_image(source_img)?;
    let burnstick_efi = extract_burnboot_efi(source_img)?;
    let layout = plan_unified_gpt_layout(
        total_bytes,
        payload.vtoyefi_img.len() as u64,
        src.burnboot.sector_len(),
        src.burnlog.sector_len(),
    )?;
    let (mbr, core) = build_boot_area(payload, layout.total_lbas)?;
    let disk_guid = random_guid()?;
    let mut entries = vec![0u8; 128 * 128];
    for (slot, (type_guid, (first, last), name)) in
        entries.as_chunks_mut::<128>().0.iter_mut().zip([
            (BASIC_DATA_PART_GUID, layout.ventoy, "Ventoy"),
            (EFI_SYSTEM_PART_GUID, layout.vtoyefi, "VTOYEFI"),
            (EFI_SYSTEM_PART_GUID, layout.burnboot, "BURNBOOT"),
            (BASIC_DATA_PART_GUID, layout.burnlog, "BURNLOG"),
        ])
    {
        write_gpt_entry(slot, &type_guid, &random_guid()?, first, last, name);
    }

    // Remove the old partition table first, so an interrupted flash is not mistaken for a disk
    // that Burnstick can update in place.
    let gpt_area = vec![0u8; (CORE_IMG_LBA * SECTOR_SIZE) as usize];
    write_lba(dev, 0, &gpt_area, "blank partition table")?;
    write_lba(
        dev,
        layout.total_lbas - CORE_IMG_LBA,
        &gpt_area,
        "blank backup partition table",
    )?;

    // Partition 1 (Ventoy): exFAT, so that it can hold files larger than 4 GiB.
    let ventoy_offset = layout.ventoy.0 * SECTOR_SIZE;
    let ventoy_len = (layout.ventoy.1 - layout.ventoy.0 + 1) * SECTOR_SIZE;
    exfat::format(
        &mut SliceIo::new(&mut *dev, ventoy_offset, ventoy_len)?,
        ventoy_len,
        layout.ventoy.0,
        "Ventoy",
    )
    .context("format Ventoy partition")?;
    {
        let slice = SliceIo::new(&mut *dev, ventoy_offset, ventoy_len)?;
        let mut volume = ExfatVolume::open(slice, ventoy_len).context("open Ventoy partition")?;
        volume.write_file("ventoy/ventoy.json", generate_ventoy_json().as_bytes())?;
        volume.write_file(
            "ventoy/ventoy_grub.cfg",
            generate_ventoy_grub_cfg().as_bytes(),
        )?;
        if let Some(efi_bytes) = &burnstick_efi {
            volume.write_file("burnstick.efi", efi_bytes)?;
        }
    }

    write_lba(
        dev,
        layout.vtoyefi.0,
        &payload.vtoyefi_img,
        "VTOYEFI partition image",
    )?;
    for (part, first, what) in [
        (&src.burnboot, layout.burnboot.0, "BURNBOOT"),
        (&src.burnlog, layout.burnlog.0, "BURNLOG"),
    ] {
        copy_range(
            &mut src.file,
            part.byte_offset(),
            dev,
            first * SECTOR_SIZE,
            part.byte_len(),
        )
        .with_context(|| format!("write {what} partition payload"))?;
    }

    let entries_crc = crc32fast::hash(&entries);
    let entries_sectors = (entries.len() as u64).div_ceil(SECTOR_SIZE);
    let backup_entries_lba = layout.backup_lba - entries_sectors;
    let header = |current, other, entries_lba| {
        build_gpt_header(
            current,
            other,
            layout.first_usable_lba,
            layout.last_usable_lba,
            &disk_guid,
            entries_lba,
            entries_crc,
        )
    };
    write_lba(dev, CORE_IMG_LBA, &core, "Ventoy BIOS core image")?;
    write_lba(dev, backup_entries_lba, &entries, "backup GPT entries")?;
    write_lba(
        dev,
        layout.backup_lba,
        &header(layout.backup_lba, 1, backup_entries_lba),
        "backup GPT header",
    )?;
    write_lba(dev, 2, &entries, "primary GPT entries")?;
    write_lba(
        dev,
        1,
        &header(1, layout.backup_lba, 2),
        "primary GPT header",
    )?;
    write_lba(dev, 0, &mbr, "protective MBR")?;
    dev.flush()?;

    let gpt = GptTable::read_from(dev).context("verify primary GPT after flash")?;
    let backup =
        GptTable::read_at_lba(dev, layout.backup_lba).context("verify backup GPT after flash")?;
    for table in [&gpt, &backup] {
        if !table.header_crc_valid || !table.entries_crc_valid {
            bail!("GPT CRC verification failed after unified Ventoy flash");
        }
    }
    let find = |name: &str| {
        gpt.find_by_name(name)
            .cloned()
            .ok_or_else(|| anyhow!("{name} partition missing after flash"))
    };
    Ok(UnifiedFlashReport {
        ventoy: find("Ventoy")?,
        vtoyefi: find("VTOYEFI")?,
        burnboot: find("BURNBOOT")?,
        burnlog: find("BURNLOG")?,
        launcher_installed: burnstick_efi.is_some(),
    })
}

/// Update `/burnstick.efi` and the Burnstick entries of `ventoy.json` on an existing exFAT or FAT
/// `Ventoy` partition. No other file changes. Returns `false` when the disk has no `Ventoy`
/// partition or uses another filesystem.
pub fn update_ventoy_burnstick_launcher<D: Read + Write + Seek>(
    dev: &mut D,
    efi_bytes: &[u8],
) -> Result<bool> {
    let gpt = GptTable::read_from(dev)?;
    let Some(part) = gpt.find_by_name("Ventoy").cloned() else {
        return Ok(false);
    };
    let (offset, len) = (part.byte_offset(), part.byte_len());
    let mut boot_sector = [0u8; 512];
    dev.seek(SeekFrom::Start(offset))?;
    dev.read_exact(&mut boot_sector)?;

    // `None` means that the user's file cannot be parsed and must stay as it is.
    let merged_json = |existing: Option<Vec<u8>>| match existing {
        Some(bytes) => {
            let old = String::from_utf8_lossy(&bytes).into_owned();
            let merged = merge_ventoy_json(&old);
            if merged.is_none() {
                println!("Kept /ventoy/ventoy.json unchanged because it is not valid JSON.");
            }
            merged.filter(|new| *new != old)
        }
        None => Some(generate_ventoy_json()),
    };

    let slice = SliceIo::new(&mut *dev, offset, len)?;
    if exfat::is_exfat(&boot_sector) {
        let mut volume = ExfatVolume::open(slice, len).context("open Ventoy partition")?;
        volume.write_file("burnstick.efi", efi_bytes)?;
        let existing = volume.read_file("ventoy/ventoy.json", MAX_JSON_BYTES)?;
        if let Some(text) = merged_json(existing) {
            volume.write_file("ventoy/ventoy.json", text.as_bytes())?;
        }
    } else {
        let Ok(fs) = FileSystem::new(slice, FsOptions::new()) else {
            // NTFS, ext4 and others stay untouched.
            return Ok(false);
        };
        {
            let root = fs.root_dir();
            write_fat_file(&root, "burnstick.efi", efi_bytes)?;
            let dir = root
                .create_dir("ventoy")
                .context("open or create /ventoy directory")?;
            let existing = read_fat_file(&dir, "ventoy.json", MAX_JSON_BYTES)?;
            if let Some(text) = merged_json(existing) {
                write_fat_file(&dir, "ventoy.json", text.as_bytes())?;
            }
        }
        fs.unmount().context("flush Ventoy filesystem")?;
    }
    dev.flush()?;
    Ok(true)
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
    use crate::gpt_fat::test_helpers::{
        create_synthetic_image, read_partition_file, write_partition_files,
    };
    use crate::sector_io::{test_device::StrictDevice, SectorIo};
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
    fn only_the_reviewed_ventoy_archive_is_accepted() {
        let archive = make_synthetic_ventoy_tar_gz(&[0xEB; 512], None, &[0x5A; 4096]);
        let err = verify_ventoy_archive(&archive).unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"));

        let dir = tempdir().unwrap();
        let path = dir.path().join("ventoy.tar.gz");
        fs::write(&path, &archive).unwrap();
        assert!(load_ventoy_payload_from_path(&path).is_err());
        assert!(VENTOY_URL.contains(&format!("/v{VENTOY_VERSION}/")));
        assert_eq!(VENTOY_SHA256.len(), 64);
    }

    #[test]
    fn ventoy_json_merge_keeps_user_settings() {
        let user = r#"{
            "control": [{"VTOY_MENU_TIMEOUT": "30"}, {"VTOY_DEFAULT_SEARCH_ROOT": "/iso"}],
            "theme": {"file": "/ventoy/theme.txt"},
            "persistence": [{"image": "/ubuntu.iso", "backend": "/p.dat"}],
            "menu_alias": [{"image": "/win.iso", "alias": "Windows"}]
        }"#;
        let merged = merge_ventoy_json(user).unwrap();
        let value: Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(value["control"][0]["VTOY_MENU_TIMEOUT"], "30");
        assert_eq!(value["control"][1]["VTOY_DEFAULT_SEARCH_ROOT"], "/iso");
        assert_eq!(value["control"][2]["VTOY_DEFAULT_IMAGE"], "/burnstick.efi");
        assert_eq!(value["control"].as_array().unwrap().len(), 3);
        assert_eq!(value["theme"]["file"], "/ventoy/theme.txt");
        assert_eq!(value["persistence"][0]["backend"], "/p.dat");
        assert_eq!(value["menu_alias"][0]["alias"], "Windows");
        assert_eq!(value["menu_alias"][1]["image"], "/burnstick.efi");
        assert_eq!(merge_ventoy_json(&merged).unwrap(), merged);

        assert!(merge_ventoy_json("{ not json").is_none());
        assert!(merge_ventoy_json(r#"{"control": "text"}"#).is_none());
    }

    #[test]
    fn boot_area_matches_the_ventoy_installer() {
        let mut payload = VentoyPayload {
            boot_img: vec![0x90; 512],
            core_img: Some(vec![0x11; 1_048_064]),
            vtoyefi_img: Vec::new(),
        };
        let (mbr, core) = build_boot_area(&payload, 1 << 20).unwrap();
        assert_eq!(core.len() as u64, CORE_IMG_MAX_SECTORS * SECTOR_SIZE);
        assert_eq!(mbr[92], 0x22);
        assert_eq!(core[17_908 - 34 * 512], 0x23);
        assert!(mbr[..92].iter().all(|&b| b == 0x90));
        assert_eq!(mbr[446 + 4], 0xEE);
        assert_eq!(mbr[510..], [0x55, 0xAA]);
        let (other, _) = build_boot_area(&payload, 1 << 20).unwrap();
        assert_ne!(mbr[384..400], other[384..400], "disk UUID is random");
        assert_ne!(mbr[440..444], other[440..444], "disk signature is random");

        // Boot code without its core image would hang a BIOS machine.
        payload.core_img = None;
        let (mbr, core) = build_boot_area(&payload, 1 << 20).unwrap();
        assert!(core.is_empty() && mbr[..384].iter().all(|&b| b == 0));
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
        create_synthetic_image(&src_img).unwrap();
        let fake_efi = b"MZ\x90\x00FAKE_BURNSTICK_GRUBX64_EFI".as_slice();
        write_partition_files(
            &src_img,
            "BURNBOOT",
            &[("EFI/burnstick/grubx64.efi", fake_efi)],
        );
        write_partition_files(
            &src_img,
            "BURNLOG",
            &[("burnstick.conf", b"PROFILE=quick\n")],
        );

        let vtoyefi = vec![0x3Cu8; 2 * 1024 * 1024];
        let payload = VentoyPayload {
            boot_img: vec![0x90u8; 512],
            core_img: Some(vec![0x11; 1_048_064]),
            vtoyefi_img: vtoyefi.clone(),
        };
        // Unaligned writes fail on this device, as they do on a Windows disk handle.
        let len = 128 * 1024 * 1024;
        let mut dev = SectorIo::new(StrictDevice::new(len), len);
        let report = flash_unified_ventoy_disk(&src_img, &mut dev, len, &payload).unwrap();
        dev.finish().unwrap();

        assert!(report.launcher_installed);
        let parts = [
            &report.ventoy,
            &report.vtoyefi,
            &report.burnboot,
            &report.burnlog,
        ];
        assert_eq!(parts.map(|p| p.index), [1, 2, 3, 4]);
        assert_eq!(parts.map(|p| p.is_efi_system()), [false, true, true, false]);
        let start = report.vtoyefi.byte_offset() as usize;
        assert!(dev.inner().data[start..start + vtoyefi.len()] == vtoyefi);

        let slice = SliceIo::new(
            &mut dev,
            report.ventoy.byte_offset(),
            report.ventoy.byte_len(),
        )
        .unwrap();
        let mut volume = ExfatVolume::open(slice, report.ventoy.byte_len()).unwrap();
        let mut read = |path: &str| volume.read_file(path, 1 << 20).unwrap().unwrap();
        assert_eq!(read("burnstick.efi"), fake_efi);
        assert_eq!(
            read("ventoy/ventoy.json"),
            generate_ventoy_json().as_bytes()
        );
        assert!(String::from_utf8(read("ventoy/ventoy_grub.cfg"))
            .unwrap()
            .contains("chainloader ($burnboot)/EFI/burnstick/grubx64.efi"));
        assert_eq!(
            read_partition_file(&mut dev, "BURNLOG", "burnstick.conf").unwrap(),
            b"PROFILE=quick\n"
        );

        // Reflashing the same disk gives new partition GUIDs.
        let before = GptTable::read_from(&mut dev).unwrap();
        flash_unified_ventoy_disk(&src_img, &mut dev, len, &payload).unwrap();
        let after = GptTable::read_from(&mut dev).unwrap();
        assert_ne!(before.raw_entries, after.raw_entries);
        assert_ne!(before.raw_header[56..72], after.raw_header[56..72]);
    }
}
