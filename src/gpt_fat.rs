use anyhow::{anyhow, bail, Context, Result};
use fatfs::{FileSystem, FsOptions};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::Path;

pub const SECTOR_SIZE: u64 = 512;
pub const GPT_SIGNATURE: &[u8; 8] = b"EFI PART";
/// Minimum trailing unallocated GPT space (520 MiB) required for auto-appending BURNBOOT + BURNLOG.
pub const MIN_GPT_FREE_SPACE_BYTES: u64 = 520 * 1024 * 1024;

fn is_unsupported_sync_error(err: &io::Error) -> bool {
    if matches!(err.kind(), ErrorKind::Unsupported | ErrorKind::InvalidInput) {
        return true;
    }
    // ENOTTY (25), EINVAL (22), macOS ENOTSUP (45), Linux EOPNOTSUPP (95).
    matches!(err.raw_os_error(), Some(25 | 22 | 45 | 95))
}

/// Sync a regular file or raw block device to storage.
///
/// On macOS, `File::sync_all()` calls `fcntl(F_FULLFSYNC)`, which returns `ENOTTY`
/// on `/dev/diskN` and `/dev/rdiskN` block devices. Fall back to `sync_data()` and
/// ignore unsupported-sync errors on raw devices while propagating real I/O errors.
pub fn sync_file_or_device(file: &File) -> io::Result<()> {
    match file.sync_all() {
        Ok(()) => Ok(()),
        Err(err) if is_unsupported_sync_error(&err) => match file.sync_data() {
            Ok(()) => Ok(()),
            Err(data_err) if is_unsupported_sync_error(&data_err) => Ok(()),
            Err(data_err) => Err(data_err),
        },
        Err(err) => Err(err),
    }
}

/// EFI System Partition type GUID: C12A7328-F81F-11D2-BA4B-00A0C93EC93B (mixed-endian).
pub const EFI_SYSTEM_PART_GUID: [u8; 16] = [
    0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B,
];

/// Microsoft Basic Data Partition type GUID: EBD0A0A2-B9E5-4433-87C0-68B6B72699C7 (mixed-endian).
pub const BASIC_DATA_PART_GUID: [u8; 16] = [
    0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7,
];

/// Parsed GPT partition entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GptPartition {
    pub index: usize,
    pub name: String,
    pub type_guid: [u8; 16],
    pub first_lba: u64,
    pub last_lba: u64,
}

impl GptPartition {
    pub fn byte_offset(&self) -> u64 {
        self.first_lba * SECTOR_SIZE
    }

    pub fn byte_len(&self) -> u64 {
        (self.last_lba - self.first_lba + 1) * SECTOR_SIZE
    }

    pub fn sector_len(&self) -> u64 {
        self.last_lba - self.first_lba + 1
    }

    pub fn is_efi_system(&self) -> bool {
        self.type_guid == EFI_SYSTEM_PART_GUID
    }
}

/// Parsed primary GPT header and non-empty partitions.
#[derive(Debug, Clone)]
pub struct GptTable {
    pub header_crc_valid: bool,
    pub entries_crc_valid: bool,
    pub header_size: usize,
    pub current_lba: u64,
    pub backup_lba: u64,
    pub first_usable_lba: u64,
    pub last_usable_lba: u64,
    pub disk_guid: [u8; 16],
    pub part_entries_lba: u64,
    pub num_part_entries: usize,
    pub part_entry_size: usize,
    pub raw_header: [u8; 512],
    pub raw_entries: Vec<u8>,
    pub partitions: Vec<GptPartition>,
}

impl GptTable {
    /// Parse and validate the primary GPT at LBA 1 of a disk image.
    pub fn read_from<R: Read + Seek>(reader: &mut R) -> Result<Self> {
        Self::read_at_lba(reader, 1)
    }

    /// Parse and validate a GPT header at the given LBA (1 for primary, backup_lba for backup).
    pub fn read_at_lba<R: Read + Seek>(reader: &mut R, header_lba: u64) -> Result<Self> {
        reader.seek(SeekFrom::Start(header_lba * SECTOR_SIZE))?;
        let mut header = [0u8; 512];
        reader
            .read_exact(&mut header)
            .with_context(|| format!("read GPT header at LBA {header_lba}"))?;

        if &header[0..8] != GPT_SIGNATURE {
            bail!("missing EFI PART signature at LBA {header_lba}");
        }

        let header_size = u32::from_le_bytes(header[12..16].try_into()?) as usize;
        if !(92..=512).contains(&header_size) {
            bail!("invalid GPT header size: {header_size}");
        }

        let stored_header_crc = u32::from_le_bytes(header[16..20].try_into()?);
        let mut header_for_crc = header[..header_size].to_vec();
        header_for_crc[16..20].fill(0);
        let computed_header_crc = crc32fast::hash(&header_for_crc);
        let header_crc_valid = stored_header_crc == computed_header_crc;

        let current_lba = u64::from_le_bytes(header[24..32].try_into()?);
        let backup_lba = u64::from_le_bytes(header[32..40].try_into()?);
        let first_usable_lba = u64::from_le_bytes(header[40..48].try_into()?);
        let last_usable_lba = u64::from_le_bytes(header[48..56].try_into()?);

        let mut disk_guid = [0u8; 16];
        disk_guid.copy_from_slice(&header[56..72]);

        let part_entries_lba = u64::from_le_bytes(header[72..80].try_into()?);
        let num_part_entries = u32::from_le_bytes(header[80..84].try_into()?) as usize;
        let part_entry_size = u32::from_le_bytes(header[84..88].try_into()?) as usize;
        let stored_entries_crc = u32::from_le_bytes(header[88..92].try_into()?);

        if part_entry_size < 128 || num_part_entries > 4096 {
            bail!(
                "invalid GPT partition entry layout: count={num_part_entries}, size={part_entry_size}"
            );
        }

        let table_bytes_len = num_part_entries
            .checked_mul(part_entry_size)
            .ok_or_else(|| anyhow!("GPT entry table size overflow"))?;
        let mut table_bytes = vec![0u8; table_bytes_len];
        reader.seek(SeekFrom::Start(part_entries_lba * SECTOR_SIZE))?;
        reader
            .read_exact(&mut table_bytes)
            .context("read GPT partition entries")?;

        let computed_entries_crc = crc32fast::hash(&table_bytes);
        let entries_crc_valid = stored_entries_crc == computed_entries_crc;

        let mut partitions = Vec::new();
        for idx in 0..num_part_entries {
            let entry = &table_bytes[idx * part_entry_size..(idx + 1) * part_entry_size];
            let mut type_guid = [0u8; 16];
            type_guid.copy_from_slice(&entry[0..16]);
            if type_guid.iter().all(|&b| b == 0) {
                continue;
            }
            let first_lba = u64::from_le_bytes(entry[32..40].try_into()?);
            let last_lba = u64::from_le_bytes(entry[40..48].try_into()?);
            let name = decode_utf16le_name(&entry[56..128]);
            partitions.push(GptPartition {
                index: idx + 1,
                name,
                type_guid,
                first_lba,
                last_lba,
            });
        }

        Ok(Self {
            header_crc_valid,
            entries_crc_valid,
            header_size,
            current_lba,
            backup_lba,
            first_usable_lba,
            last_usable_lba,
            disk_guid,
            part_entries_lba,
            num_part_entries,
            part_entry_size,
            raw_header: header,
            raw_entries: table_bytes,
            partitions,
        })
    }

    pub fn find_by_name(&self, name: &str) -> Option<&GptPartition> {
        self.partitions
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
    }
}

pub(crate) fn encode_utf16le_name(name: &str) -> [u8; 72] {
    let mut out = [0u8; 72];
    for (i, u) in name.encode_utf16().take(36).enumerate() {
        let b = u.to_le_bytes();
        out[i * 2] = b[0];
        out[i * 2 + 1] = b[1];
    }
    out
}

pub(crate) fn derive_partition_guid(disk_guid: &[u8; 16], label: &str) -> [u8; 16] {
    let mut hasher = Sha256::new();
    hasher.update(disk_guid);
    hasher.update(label.as_bytes());
    let digest = hasher.finalize();
    let mut guid = [0u8; 16];
    guid.copy_from_slice(&digest[..16]);
    // Set RFC 4122 version 4 and variant bits.
    guid[7] = (guid[7] & 0x0F) | 0x40;
    guid[8] = (guid[8] & 0x3F) | 0x80;
    guid
}

pub(crate) fn align_up(value: u64, align: u64) -> u64 {
    if align == 0 {
        return value;
    }
    let rem = value % align;
    if rem == 0 {
        value
    } else {
        value + (align - rem)
    }
}

/// Details about an existing GPT disk eligible for non-destructive trailing-space installation.
#[derive(Debug, Clone)]
pub struct GptFreeSpaceInfo {
    pub preserved_partitions: Vec<GptPartition>,
    pub trailing_free_bytes: u64,
    pub has_existing_burnstick: bool,
}

/// Inspect `target_dev` to check if it is an existing GPT disk with non-burnstick partitions and
/// either an existing `BURNBOOT` + `BURNLOG` pair or at least `min_free_bytes` of trailing
/// unallocated space (plus 2 free GPT partition slots).
pub fn detect_gpt_free_space(target_dev: &Path, min_free_bytes: u64) -> Option<GptFreeSpaceInfo> {
    let mut file = File::open(target_dev).ok()?;
    let gpt = GptTable::read_from(&mut file).ok()?;
    if !gpt.header_crc_valid || !gpt.entries_crc_valid {
        return None;
    }

    let preserved_partitions: Vec<GptPartition> = gpt
        .partitions
        .iter()
        .filter(|p| {
            !p.name.eq_ignore_ascii_case("BURNBOOT") && !p.name.eq_ignore_ascii_case("BURNLOG")
        })
        .cloned()
        .collect();

    if preserved_partitions.is_empty() {
        return None;
    }

    let has_boot = gpt.find_by_name("BURNBOOT").is_some();
    let has_log = gpt.find_by_name("BURNLOG").is_some();
    match (has_boot, has_log) {
        (true, true) => {
            return Some(GptFreeSpaceInfo {
                preserved_partitions,
                trailing_free_bytes: 0,
                has_existing_burnstick: true,
            });
        }
        (true, false) | (false, true) => return None,
        (false, false) => {}
    }

    let entry_size = gpt.part_entry_size;
    let mut free_slots = 0usize;
    for idx in 0..gpt.num_part_entries {
        let e = &gpt.raw_entries[idx * entry_size..(idx + 1) * entry_size];
        if e[0..16].iter().all(|&b| b == 0) {
            free_slots += 1;
            if free_slots >= 2 {
                break;
            }
        }
    }
    if free_slots < 2 {
        return None;
    }

    let highest_end = gpt
        .partitions
        .iter()
        .map(|p| p.last_lba)
        .max()
        .unwrap_or(gpt.first_usable_lba.saturating_sub(1));
    let start_lba = align_up(highest_end + 1, 2048).max(gpt.first_usable_lba);
    if start_lba > gpt.last_usable_lba {
        return None;
    }
    let trailing_free_bytes = (gpt.last_usable_lba - start_lba + 1) * SECTOR_SIZE;
    if trailing_free_bytes < min_free_bytes {
        return None;
    }

    Some(GptFreeSpaceInfo {
        preserved_partitions,
        trailing_free_bytes,
        has_existing_burnstick: false,
    })
}

/// Summary returned after installing `BURNBOOT` and `BURNLOG` into trailing GPT free space.
#[derive(Debug, Clone)]
pub struct GptFreeSpaceInstallReport {
    pub preserved_partitions: Vec<GptPartition>,
    pub burnboot: GptPartition,
    pub burnlog: GptPartition,
    pub updated_in_place: bool,
}

/// Install `BURNBOOT` and `BURNLOG` from a staged burnstick image into the trailing unallocated
/// space of an existing GPT disk (for example a Ventoy or macOS-partitioned USB drive).
/// Existing partitions are never modified.
pub fn install_into_gpt_free_space(
    source_img: &Path,
    target_dev: &Path,
) -> Result<GptFreeSpaceInstallReport> {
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

    let mut dst = OpenOptions::new()
        .read(true)
        .write(true)
        .open(target_dev)
        .with_context(|| format!("open target device {}", target_dev.display()))?;
    let dst_gpt = GptTable::read_from(&mut dst)
        .context("target device does not have a valid GPT partition table")?;
    if !dst_gpt.header_crc_valid || !dst_gpt.entries_crc_valid {
        bail!("target device GPT CRC validation failed; refusing to modify disk");
    }

    let preserved_partitions: Vec<GptPartition> = dst_gpt
        .partitions
        .iter()
        .filter(|p| {
            !p.name.eq_ignore_ascii_case("BURNBOOT") && !p.name.eq_ignore_ascii_case("BURNLOG")
        })
        .cloned()
        .collect();

    let existing_boot = dst_gpt.find_by_name("BURNBOOT").cloned();
    let existing_log = dst_gpt.find_by_name("BURNLOG").cloned();

    let mut new_entries = dst_gpt.raw_entries.clone();
    let entry_size = dst_gpt.part_entry_size;
    let updated_in_place;
    let boot_first_lba;
    let boot_last_lba;
    let log_first_lba;
    let log_last_lba;
    let boot_slot;
    let log_slot;

    match (existing_boot, existing_log) {
        (Some(eb), Some(el)) => {
            if eb.sector_len() < src_burnboot.sector_len() {
                bail!(
                    "existing BURNBOOT partition ({} sectors) is smaller than source ({} sectors)",
                    eb.sector_len(),
                    src_burnboot.sector_len()
                );
            }
            if el.sector_len() < src_burnlog.sector_len() {
                bail!(
                    "existing BURNLOG partition ({} sectors) is smaller than source ({} sectors)",
                    el.sector_len(),
                    src_burnlog.sector_len()
                );
            }
            updated_in_place = true;
            boot_first_lba = eb.first_lba;
            boot_last_lba = eb.last_lba;
            log_first_lba = el.first_lba;
            log_last_lba = el.last_lba;
            boot_slot = eb.index - 1;
            log_slot = el.index - 1;
        }
        (Some(_), None) | (None, Some(_)) => {
            bail!("target disk contains only one of BURNBOOT/BURNLOG; remove the partial partition before installing");
        }
        (None, None) => {
            updated_in_place = false;
            let highest_end = dst_gpt
                .partitions
                .iter()
                .map(|p| p.last_lba)
                .max()
                .unwrap_or(dst_gpt.first_usable_lba.saturating_sub(1));

            let align = 2048u64; // 1 MiB alignment
            boot_first_lba = align_up(highest_end + 1, align).max(dst_gpt.first_usable_lba);
            boot_last_lba = boot_first_lba + src_burnboot.sector_len() - 1;
            log_first_lba = align_up(boot_last_lba + 1, align);
            log_last_lba = log_first_lba + src_burnlog.sector_len() - 1;

            if log_last_lba > dst_gpt.last_usable_lba {
                let avail_sectors = dst_gpt
                    .last_usable_lba
                    .saturating_sub(boot_first_lba.saturating_sub(1));
                let req_sectors = log_last_lba - boot_first_lba + 1;
                bail!(
                    "not enough trailing unallocated space on {}: available {:.1} MiB, required {:.1} MiB. Shrink an existing partition or pass --wipe to overwrite the entire disk.",
                    target_dev.display(),
                    (avail_sectors * SECTOR_SIZE) as f64 / (1024.0 * 1024.0),
                    (req_sectors * SECTOR_SIZE) as f64 / (1024.0 * 1024.0),
                );
            }

            let mut free_slots = Vec::new();
            for idx in 0..dst_gpt.num_part_entries {
                let e = &new_entries[idx * entry_size..(idx + 1) * entry_size];
                if e[0..16].iter().all(|&b| b == 0) {
                    free_slots.push(idx);
                    if free_slots.len() == 2 {
                        break;
                    }
                }
            }
            if free_slots.len() < 2 {
                bail!("target GPT has fewer than 2 free partition slots");
            }
            boot_slot = free_slots[0];
            log_slot = free_slots[1];
        }
    }

    // Write BURNBOOT and BURNLOG partition payloads into the target disk.
    copy_range(
        &mut src,
        src_burnboot.byte_offset(),
        &mut dst,
        boot_first_lba * SECTOR_SIZE,
        src_burnboot.byte_len(),
    )
    .context("write BURNBOOT partition payload")?;
    copy_range(
        &mut src,
        src_burnlog.byte_offset(),
        &mut dst,
        log_first_lba * SECTOR_SIZE,
        src_burnlog.byte_len(),
    )
    .context("write BURNLOG partition payload")?;

    // Populate GPT partition entries for BURNBOOT and BURNLOG.
    {
        let e = &mut new_entries[boot_slot * entry_size..(boot_slot + 1) * entry_size];
        e.fill(0);
        e[0..16].copy_from_slice(&EFI_SYSTEM_PART_GUID);
        e[16..32].copy_from_slice(&derive_partition_guid(&dst_gpt.disk_guid, "BURNBOOT"));
        e[32..40].copy_from_slice(&boot_first_lba.to_le_bytes());
        e[40..48].copy_from_slice(&boot_last_lba.to_le_bytes());
        e[56..128].copy_from_slice(&encode_utf16le_name("BURNBOOT"));
    }
    {
        let e = &mut new_entries[log_slot * entry_size..(log_slot + 1) * entry_size];
        e.fill(0);
        e[0..16].copy_from_slice(&BASIC_DATA_PART_GUID);
        e[16..32].copy_from_slice(&derive_partition_guid(&dst_gpt.disk_guid, "BURNLOG"));
        e[32..40].copy_from_slice(&log_first_lba.to_le_bytes());
        e[40..48].copy_from_slice(&log_last_lba.to_le_bytes());
        e[56..128].copy_from_slice(&encode_utf16le_name("BURNLOG"));
    }

    let entries_crc = crc32fast::hash(&new_entries);
    let entries_sectors = (new_entries.len() as u64).div_ceil(SECTOR_SIZE);

    // Update primary GPT entries and primary GPT header.
    let mut primary_hdr = dst_gpt.raw_header;
    primary_hdr[88..92].copy_from_slice(&entries_crc.to_le_bytes());
    primary_hdr[16..20].fill(0);
    let primary_crc = crc32fast::hash(&primary_hdr[..dst_gpt.header_size]);
    primary_hdr[16..20].copy_from_slice(&primary_crc.to_le_bytes());

    dst.seek(SeekFrom::Start(dst_gpt.part_entries_lba * SECTOR_SIZE))?;
    dst.write_all(&new_entries)
        .context("write primary GPT partition entries")?;
    dst.seek(SeekFrom::Start(dst_gpt.current_lba * SECTOR_SIZE))?;
    dst.write_all(&primary_hdr)
        .context("write primary GPT header")?;

    // Update backup GPT entries and backup GPT header.
    if dst_gpt.backup_lba > entries_sectors {
        let backup_entries_lba = dst_gpt.backup_lba - entries_sectors;
        let mut backup_hdr = primary_hdr;
        backup_hdr[24..32].copy_from_slice(&dst_gpt.backup_lba.to_le_bytes());
        backup_hdr[32..40].copy_from_slice(&dst_gpt.current_lba.to_le_bytes());
        backup_hdr[72..80].copy_from_slice(&backup_entries_lba.to_le_bytes());
        backup_hdr[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        backup_hdr[16..20].fill(0);
        let backup_crc = crc32fast::hash(&backup_hdr[..dst_gpt.header_size]);
        backup_hdr[16..20].copy_from_slice(&backup_crc.to_le_bytes());

        dst.seek(SeekFrom::Start(backup_entries_lba * SECTOR_SIZE))?;
        dst.write_all(&new_entries)
            .context("write backup GPT partition entries")?;
        dst.seek(SeekFrom::Start(dst_gpt.backup_lba * SECTOR_SIZE))?;
        dst.write_all(&backup_hdr)
            .context("write backup GPT header")?;
    }

    dst.flush()?;
    sync_file_or_device(&dst).context("sync target device")?;

    // Read back and validate both primary and backup GPT headers.
    let verified = GptTable::read_from(&mut dst).context("verify primary GPT after install")?;
    if !verified.header_crc_valid || !verified.entries_crc_valid {
        bail!("primary GPT CRC verification failed after GPT free-space install");
    }
    if verified.backup_lba > entries_sectors {
        let verified_backup = GptTable::read_at_lba(&mut dst, verified.backup_lba)
            .context("verify backup GPT after install")?;
        if !verified_backup.header_crc_valid || !verified_backup.entries_crc_valid {
            bail!("backup GPT CRC verification failed after GPT free-space install");
        }
    }

    let burnboot = verified
        .find_by_name("BURNBOOT")
        .ok_or_else(|| anyhow!("BURNBOOT missing after install"))?
        .clone();
    let burnlog = verified
        .find_by_name("BURNLOG")
        .ok_or_else(|| anyhow!("BURNLOG missing after install"))?
        .clone();

    Ok(GptFreeSpaceInstallReport {
        preserved_partitions,
        burnboot,
        burnlog,
        updated_in_place,
    })
}

pub(crate) fn copy_range(
    src: &mut File,
    src_offset: u64,
    dst: &mut File,
    dst_offset: u64,
    mut remaining: u64,
) -> Result<()> {
    src.seek(SeekFrom::Start(src_offset))?;
    dst.seek(SeekFrom::Start(dst_offset))?;
    let mut buf = vec![0u8; 1024 * 1024];
    while remaining > 0 {
        let to_read = (buf.len() as u64).min(remaining) as usize;
        src.read_exact(&mut buf[..to_read])?;
        dst.write_all(&buf[..to_read])?;
        remaining -= to_read as u64;
    }
    Ok(())
}

fn decode_utf16le_name(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// Bounded read/write/seek window over a partition inside an image file.
pub struct SliceIo<T> {
    inner: T,
    start: u64,
    len: u64,
    pos: u64,
}

impl<T: Seek> SliceIo<T> {
    pub fn new(mut inner: T, start: u64, len: u64) -> Result<Self> {
        inner.seek(SeekFrom::Start(start))?;
        Ok(Self {
            inner,
            start,
            len,
            pos: 0,
        })
    }
}

impl<T: Read + Seek> Read for SliceIo<T> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.len {
            return Ok(0);
        }
        let max_read = (self.len - self.pos).min(buf.len() as u64) as usize;
        let n = self.inner.read(&mut buf[..max_read])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl<T: Write + Seek> Write for SliceIo<T> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.pos >= self.len {
            return Ok(0);
        }
        let max_write = (self.len - self.pos).min(buf.len() as u64) as usize;
        let n = self.inner.write(&buf[..max_write])?;
        self.pos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

impl<T: Seek> Seek for SliceIo<T> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let new_pos: i64 = match pos {
            SeekFrom::Start(n) => n as i64,
            SeekFrom::End(off) => self.len as i64 + off,
            SeekFrom::Current(off) => self.pos as i64 + off,
        };
        if new_pos < 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "seek before start of partition",
            ));
        }
        let clamped = (new_pos as u64).min(self.len);
        self.inner.seek(SeekFrom::Start(self.start + clamped))?;
        self.pos = clamped;
        Ok(self.pos)
    }
}

/// Write `burnstick.conf`, `grub-override.cfg`, and optional `/extras/y-cruncher` into `BURNLOG`.
pub fn patch_burnlog(
    image_path: &Path,
    burnstick_conf: &str,
    grub_override: Option<&str>,
    ycruncher_binary: Option<&[u8]>,
) -> Result<()> {
    update_burnlog_in_place(
        image_path,
        Some(burnstick_conf),
        grub_override,
        ycruncher_binary,
        false,
    )?;
    Ok(())
}

/// Update `BURNLOG` in place without touching existing machine or run history.
/// Returns `true` if `/extras/y-cruncher` was removed.
pub fn update_burnlog_in_place(
    image_path: &Path,
    burnstick_conf: Option<&str>,
    grub_override: Option<&str>,
    ycruncher_binary: Option<&[u8]>,
    remove_ycruncher: bool,
) -> Result<bool> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(image_path)
        .with_context(|| format!("open image {}", image_path.display()))?;

    let gpt = GptTable::read_from(&mut file)?;
    let burnlog = gpt
        .find_by_name("BURNLOG")
        .ok_or_else(|| anyhow!("BURNLOG partition not found in GPT"))?
        .clone();

    let mut removed = false;
    let slice = SliceIo::new(&mut file, burnlog.byte_offset(), burnlog.byte_len())?;
    let fs = FileSystem::new(slice, FsOptions::new()).context("open BURNLOG FAT filesystem")?;
    {
        let root = fs.root_dir();

        if let Some(conf_text) = burnstick_conf {
            let mut conf_file = root
                .create_file("burnstick.conf")
                .context("create /burnstick.conf in BURNLOG")?;
            conf_file.truncate()?;
            conf_file.write_all(conf_text.as_bytes())?;
            conf_file.flush()?;
        }

        if let Some(override_cfg) = grub_override {
            let mut grub_file = root
                .create_file("grub-override.cfg")
                .context("create /grub-override.cfg in BURNLOG")?;
            grub_file.truncate()?;
            grub_file.write_all(override_cfg.as_bytes())?;
            grub_file.flush()?;
        }

        if remove_ycruncher {
            if let Ok(extras) = root.open_dir("extras") {
                if extras.remove("y-cruncher").is_ok() {
                    removed = true;
                }
            }
        } else if let Some(binary_bytes) = ycruncher_binary {
            let extras = root
                .create_dir("extras")
                .context("ensure /extras directory in BURNLOG")?;
            let mut bin_file = extras
                .create_file("y-cruncher")
                .context("create /extras/y-cruncher in BURNLOG")?;
            bin_file.truncate()?;
            bin_file.write_all(binary_bytes)?;
            bin_file.flush()?;
        }
    }

    fs.unmount().context("flush BURNLOG filesystem")?;
    sync_file_or_device(&file)?;
    Ok(removed)
}

/// Replace the `BURNBOOT` partition payload in place on an existing burnstick device
/// without modifying `Ventoy`, `VTOYEFI`, or `BURNLOG`.
pub fn replace_burnboot_in_place(source_img: &Path, target_dev: &Path) -> Result<()> {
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

    let mut dst = OpenOptions::new()
        .read(true)
        .write(true)
        .open(target_dev)
        .with_context(|| format!("open target device {}", target_dev.display()))?;
    let dst_gpt = GptTable::read_from(&mut dst)
        .context("target device does not have a valid GPT partition table")?;
    if !dst_gpt.header_crc_valid || !dst_gpt.entries_crc_valid {
        bail!("target device GPT CRC validation failed; refusing to modify disk");
    }
    let dst_burnboot = dst_gpt
        .find_by_name("BURNBOOT")
        .ok_or_else(|| anyhow!("target device is missing BURNBOOT partition"))?
        .clone();

    if dst_burnboot.sector_len() < src_burnboot.sector_len() {
        bail!(
            "existing BURNBOOT partition ({} sectors) is smaller than source ({} sectors)",
            dst_burnboot.sector_len(),
            src_burnboot.sector_len()
        );
    }

    copy_range(
        &mut src,
        src_burnboot.byte_offset(),
        &mut dst,
        dst_burnboot.byte_offset(),
        src_burnboot.byte_len(),
    )
    .context("write updated BURNBOOT partition payload")?;
    dst.flush()?;
    sync_file_or_device(&dst).context("sync target device")?;
    Ok(())
}

/// Extract the UEFI bootloader binary (`/EFI/burnstick/grubx64.efi`, falling back to
/// `/EFI/BOOT/BOOTX64.EFI`) from the `BURNBOOT` partition of a burnstick image.
pub fn extract_burnboot_efi(source_img: &Path) -> Result<Option<Vec<u8>>> {
    let mut file =
        File::open(source_img).with_context(|| format!("open image {}", source_img.display()))?;
    let gpt = GptTable::read_from(&mut file)?;
    let burnboot = gpt
        .find_by_name("BURNBOOT")
        .ok_or_else(|| anyhow!("BURNBOOT partition not found in GPT"))?
        .clone();

    let slice = SliceIo::new(&mut file, burnboot.byte_offset(), burnboot.byte_len())?;
    let fs = FileSystem::new(slice, FsOptions::new()).context("open BURNBOOT FAT filesystem")?;
    let root = fs.root_dir();

    let Ok(efi_dir) = root.open_dir("EFI") else {
        return Ok(None);
    };

    if let Ok(bs_dir) = efi_dir.open_dir("burnstick") {
        if let Ok(mut f) = bs_dir.open_file("grubx64.efi") {
            let mut bytes = Vec::new();
            f.read_to_end(&mut bytes)?;
            return Ok(Some(bytes));
        }
    }

    if let Ok(boot_dir) = efi_dir.open_dir("BOOT") {
        if let Ok(mut f) = boot_dir.open_file("BOOTX64.EFI") {
            let mut bytes = Vec::new();
            f.read_to_end(&mut bytes)?;
            return Ok(Some(bytes));
        }
    }

    Ok(None)
}

/// Inspect the `BURNLOG` partition in an image: return `burnstick.conf` and whether `/extras/y-cruncher` exists.
pub fn inspect_burnlog(image_path: &Path) -> Result<(Option<String>, Option<u64>)> {
    let mut file =
        File::open(image_path).with_context(|| format!("open image {}", image_path.display()))?;
    let gpt = GptTable::read_from(&mut file)?;
    let burnlog = gpt
        .find_by_name("BURNLOG")
        .ok_or_else(|| anyhow!("BURNLOG partition not found in GPT"))?
        .clone();

    let slice = SliceIo::new(&mut file, burnlog.byte_offset(), burnlog.byte_len())?;
    let fs = FileSystem::new(slice, FsOptions::new()).context("open BURNLOG FAT filesystem")?;
    let root = fs.root_dir();

    let conf = match root.open_file("burnstick.conf") {
        Ok(mut f) => {
            let mut s = String::new();
            f.read_to_string(&mut s)?;
            Some(s)
        }
        Err(_) => None,
    };

    let ycruncher_size = match root.open_dir("extras") {
        Ok(extras) => match extras.open_file("y-cruncher") {
            Ok(mut f) => {
                let len = f.seek(SeekFrom::End(0))?;
                Some(len)
            }
            Err(_) => None,
        },
        Err(_) => None,
    };

    Ok((conf, ycruncher_size))
}

#[cfg(test)]
pub mod test_helpers {
    use super::*;
    use fatfs::{format_volume, FatType, FormatVolumeOptions};
    use std::io::Cursor;

    /// Create a minimal synthetic GPT image with FAT16/32 `BURNBOOT` and `BURNLOG` partitions.
    pub fn create_synthetic_image(path: &Path) -> Result<()> {
        // Total 40 MiB: LBA 0..81920
        // BURNBOOT: LBA 2048..10239 (4 MiB)
        // BURNLOG:  LBA 10240..81886 (~35 MiB, large enough for FAT32)
        let total_lbas: u64 = 81920;
        let total_bytes = total_lbas * SECTOR_SIZE;
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        file.set_len(total_bytes)?;

        // Protective MBR at LBA 0
        let mut mbr = [0u8; 512];
        mbr[446 + 4] = 0xEE;
        mbr[510] = 0x55;
        mbr[511] = 0xAA;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&mbr)?;

        // Partition entries at LBA 2 (128 entries * 128 bytes = 16384 bytes = 32 sectors)
        let mut entries = vec![0u8; 128 * 128];

        // Entry 0: BURNBOOT (EFI System Partition)
        {
            let e = &mut entries[0..128];
            e[0..16].copy_from_slice(&EFI_SYSTEM_PART_GUID);
            e[16..32].copy_from_slice(&[1u8; 16]);
            e[32..40].copy_from_slice(&2048u64.to_le_bytes());
            e[40..48].copy_from_slice(&10239u64.to_le_bytes());
            e[56..128].copy_from_slice(&encode_utf16le_name("BURNBOOT"));
        }

        // Entry 1: BURNLOG (Basic Data Partition)
        {
            let e = &mut entries[128..256];
            e[0..16].copy_from_slice(&BASIC_DATA_PART_GUID);
            e[16..32].copy_from_slice(&[2u8; 16]);
            e[32..40].copy_from_slice(&10240u64.to_le_bytes());
            e[40..48].copy_from_slice(&81886u64.to_le_bytes());
            e[56..128].copy_from_slice(&encode_utf16le_name("BURNLOG"));
        }

        let entries_crc = crc32fast::hash(&entries);
        file.seek(SeekFrom::Start(2 * SECTOR_SIZE))?;
        file.write_all(&entries)?;

        // Primary GPT header at LBA 1
        let mut hdr = [0u8; 512];
        hdr[0..8].copy_from_slice(GPT_SIGNATURE);
        hdr[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes()); // revision 1.0
        hdr[12..16].copy_from_slice(&92u32.to_le_bytes()); // header size
        hdr[24..32].copy_from_slice(&1u64.to_le_bytes()); // current LBA
        hdr[32..40].copy_from_slice(&(total_lbas - 1).to_le_bytes()); // backup LBA
        hdr[40..48].copy_from_slice(&34u64.to_le_bytes()); // first usable LBA
        hdr[48..56].copy_from_slice(&(total_lbas - 34).to_le_bytes()); // last usable LBA
        hdr[56..72].copy_from_slice(&[0x42u8; 16]); // disk GUID
        hdr[72..80].copy_from_slice(&2u64.to_le_bytes()); // partition entries LBA
        hdr[80..84].copy_from_slice(&128u32.to_le_bytes()); // num entries
        hdr[84..88].copy_from_slice(&128u32.to_le_bytes()); // entry size
        hdr[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        let hdr_crc = crc32fast::hash(&hdr[..92]);
        hdr[16..20].copy_from_slice(&hdr_crc.to_le_bytes());

        file.seek(SeekFrom::Start(SECTOR_SIZE))?;
        file.write_all(&hdr)?;

        // Format BURNBOOT (FAT16/FAT32)
        {
            let mut slice = SliceIo::new(
                &mut file,
                2048 * SECTOR_SIZE,
                (10239 - 2048 + 1) * SECTOR_SIZE,
            )?;
            format_volume(
                &mut slice,
                FormatVolumeOptions::new().volume_label(*b"BURNBOOT   "),
            )?;
        }

        // Format BURNLOG (FAT32)
        {
            let mut slice = SliceIo::new(
                &mut file,
                10240 * SECTOR_SIZE,
                (81886 - 10240 + 1) * SECTOR_SIZE,
            )?;
            format_volume(
                &mut slice,
                FormatVolumeOptions::new()
                    .fat_type(FatType::Fat32)
                    .volume_label(*b"BURNLOG    "),
            )?;
        }

        // Verify Cursor unused warning is avoided
        let _ = Cursor::new([0u8; 0]);

        sync_file_or_device(&file)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BurnstickConfig, Profile};
    use tempfile::tempdir;

    #[test]
    fn gpt_parse_and_burnlog_patch_round_trip() {
        let dir = tempdir().unwrap();
        let img = dir.path().join("test.img");
        test_helpers::create_synthetic_image(&img).unwrap();

        let mut f = File::open(&img).unwrap();
        let gpt = GptTable::read_from(&mut f).unwrap();
        assert!(gpt.header_crc_valid);
        assert!(gpt.entries_crc_valid);
        assert_eq!(gpt.partitions.len(), 2);

        let boot = gpt.find_by_name("BURNBOOT").unwrap();
        assert!(boot.is_efi_system());
        let log = gpt.find_by_name("BURNLOG").unwrap();
        assert!(!log.is_efi_system());

        let cfg = BurnstickConfig::for_profile(Profile::Quick);
        let conf_text = cfg.to_conf_string();
        let fake_ycruncher = b"\x7fELFfake-ycruncher-binary-payload";

        patch_burnlog(
            &img,
            &conf_text,
            Some("set MEMTEST_PASSES=1\n"),
            Some(fake_ycruncher),
        )
        .unwrap();

        let (read_conf, yc_size) = inspect_burnlog(&img).unwrap();
        assert_eq!(read_conf.as_deref(), Some(conf_text.as_str()));
        assert_eq!(yc_size, Some(fake_ycruncher.len() as u64));
    }

    /// Create a synthetic GPT disk mimicking a Ventoy USB with `Ventoy` + `VTOYEFI` partitions
    /// and configurable trailing unallocated space (`extra_mib`).
    fn create_synthetic_ventoy_disk(path: &Path, extra_mib: u64) -> Result<(Vec<u8>, Vec<u8>)> {
        let ventoy_start: u64 = 2048;
        let ventoy_end: u64 = 10239; // 4 MiB
        let vtoyefi_start: u64 = 10240;
        let vtoyefi_end: u64 = 14335; // 2 MiB
        let extra_sectors = extra_mib * 2048;
        let total_lbas = vtoyefi_end + 1 + extra_sectors + 2048;
        let total_bytes = total_lbas * SECTOR_SIZE;

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        file.set_len(total_bytes)?;

        // Protective MBR
        let mut mbr = [0u8; 512];
        mbr[446 + 4] = 0xEE;
        mbr[510] = 0x55;
        mbr[511] = 0xAA;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&mbr)?;

        // Write sentinel data into Ventoy and VTOYEFI so we can prove they stay untouched.
        let ventoy_sentinel = vec![0xA5u8; 4096];
        file.seek(SeekFrom::Start(ventoy_start * SECTOR_SIZE))?;
        file.write_all(&ventoy_sentinel)?;

        let vtoyefi_sentinel = vec![0x5Au8; 4096];
        file.seek(SeekFrom::Start(vtoyefi_start * SECTOR_SIZE))?;
        file.write_all(&vtoyefi_sentinel)?;

        let mut entries = vec![0u8; 128 * 128];
        {
            let e = &mut entries[0..128];
            e[0..16].copy_from_slice(&BASIC_DATA_PART_GUID);
            e[16..32].copy_from_slice(&[0x11u8; 16]);
            e[32..40].copy_from_slice(&ventoy_start.to_le_bytes());
            e[40..48].copy_from_slice(&ventoy_end.to_le_bytes());
            e[56..128].copy_from_slice(&encode_utf16le_name("Ventoy"));
        }
        {
            let e = &mut entries[128..256];
            e[0..16].copy_from_slice(&EFI_SYSTEM_PART_GUID);
            e[16..32].copy_from_slice(&[0x22u8; 16]);
            e[32..40].copy_from_slice(&vtoyefi_start.to_le_bytes());
            e[40..48].copy_from_slice(&vtoyefi_end.to_le_bytes());
            e[56..128].copy_from_slice(&encode_utf16le_name("VTOYEFI"));
        }

        let entries_crc = crc32fast::hash(&entries);
        let backup_lba = total_lbas - 1;
        let last_usable_lba = total_lbas - 34;

        file.seek(SeekFrom::Start(2 * SECTOR_SIZE))?;
        file.write_all(&entries)?;

        let mut hdr = [0u8; 512];
        hdr[0..8].copy_from_slice(GPT_SIGNATURE);
        hdr[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        hdr[12..16].copy_from_slice(&92u32.to_le_bytes());
        hdr[24..32].copy_from_slice(&1u64.to_le_bytes());
        hdr[32..40].copy_from_slice(&backup_lba.to_le_bytes());
        hdr[40..48].copy_from_slice(&34u64.to_le_bytes());
        hdr[48..56].copy_from_slice(&last_usable_lba.to_le_bytes());
        hdr[56..72].copy_from_slice(&[0x99u8; 16]);
        hdr[72..80].copy_from_slice(&2u64.to_le_bytes());
        hdr[80..84].copy_from_slice(&128u32.to_le_bytes());
        hdr[84..88].copy_from_slice(&128u32.to_le_bytes());
        hdr[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        let hdr_crc = crc32fast::hash(&hdr[..92]);
        hdr[16..20].copy_from_slice(&hdr_crc.to_le_bytes());

        file.seek(SeekFrom::Start(SECTOR_SIZE))?;
        file.write_all(&hdr)?;
        sync_file_or_device(&file)?;

        Ok((ventoy_sentinel, vtoyefi_sentinel))
    }

    #[test]
    fn gpt_free_space_install_preserves_existing_partitions_and_updates_in_place() {
        let dir = tempdir().unwrap();
        let src_img = dir.path().join("burnstick.img");
        let gpt_img = dir.path().join("gpt-existing.img");

        test_helpers::create_synthetic_image(&src_img).unwrap();
        let cfg = BurnstickConfig::for_profile(Profile::Quick);
        patch_burnlog(&src_img, &cfg.to_conf_string(), None, None).unwrap();

        let (ventoy_sentinel, vtoyefi_sentinel) =
            create_synthetic_ventoy_disk(&gpt_img, 48).unwrap();

        // Detection works with a matching threshold and rejects a threshold larger than free space.
        let detected = detect_gpt_free_space(&gpt_img, 40 * 1024 * 1024).unwrap();
        assert_eq!(detected.preserved_partitions.len(), 2);
        assert!(!detected.has_existing_burnstick);
        assert!(detect_gpt_free_space(&gpt_img, MIN_GPT_FREE_SPACE_BYTES).is_none());

        // Dedicated burnstick-only image has no other partitions to preserve.
        assert!(detect_gpt_free_space(&src_img, 1024).is_none());

        let report = install_into_gpt_free_space(&src_img, &gpt_img).unwrap();
        assert!(!report.updated_in_place);
        assert_eq!(report.preserved_partitions.len(), 2);
        assert!(report.burnboot.is_efi_system());
        assert!(!report.burnlog.is_efi_system());

        // Verify Ventoy and VTOYEFI data remain byte-for-byte intact.
        let mut vf = File::open(&gpt_img).unwrap();
        let gpt = GptTable::read_from(&mut vf).unwrap();
        assert!(gpt.header_crc_valid);
        assert!(gpt.entries_crc_valid);
        assert_eq!(gpt.partitions.len(), 4);

        let ventoy_part = gpt.find_by_name("Ventoy").unwrap();
        let mut buf = vec![0u8; 4096];
        vf.seek(SeekFrom::Start(ventoy_part.byte_offset())).unwrap();
        vf.read_exact(&mut buf).unwrap();
        assert_eq!(buf, ventoy_sentinel);

        let vtoyefi_part = gpt.find_by_name("VTOYEFI").unwrap();
        vf.seek(SeekFrom::Start(vtoyefi_part.byte_offset()))
            .unwrap();
        vf.read_exact(&mut buf).unwrap();
        assert_eq!(buf, vtoyefi_sentinel);

        // Verify BURNLOG on the target image is readable with our patched config.
        let (read_conf, _) = inspect_burnlog(&gpt_img).unwrap();
        assert_eq!(read_conf.as_deref(), Some(cfg.to_conf_string().as_str()));

        // Detection now reports an existing burnstick install ready for in-place update.
        let detected_update = detect_gpt_free_space(&gpt_img, MIN_GPT_FREE_SPACE_BYTES).unwrap();
        assert!(detected_update.has_existing_burnstick);
        assert_eq!(detected_update.preserved_partitions.len(), 2);

        // Re-running install_into_gpt_free_space updates in place cleanly.
        let report2 = install_into_gpt_free_space(&src_img, &gpt_img).unwrap();
        assert!(report2.updated_in_place);
        assert_eq!(report2.burnboot.first_lba, report.burnboot.first_lba);
        assert_eq!(report2.burnlog.first_lba, report.burnlog.first_lba);
    }

    #[test]
    fn gpt_free_space_install_rejects_insufficient_trailing_space() {
        let dir = tempdir().unwrap();
        let src_img = dir.path().join("burnstick.img");
        let gpt_img = dir.path().join("gpt-small.img");

        test_helpers::create_synthetic_image(&src_img).unwrap();
        create_synthetic_ventoy_disk(&gpt_img, 4).unwrap();

        let err = install_into_gpt_free_space(&src_img, &gpt_img).unwrap_err();
        assert!(
            err.to_string()
                .contains("not enough trailing unallocated space"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn unsupported_sync_error_classification() {
        assert!(is_unsupported_sync_error(&io::Error::from_raw_os_error(25))); // ENOTTY
        assert!(is_unsupported_sync_error(&io::Error::from_raw_os_error(22))); // EINVAL
        assert!(is_unsupported_sync_error(&io::Error::from_raw_os_error(45))); // ENOTSUP (macOS)
        assert!(is_unsupported_sync_error(&io::Error::from_raw_os_error(95))); // EOPNOTSUPP (Linux)
        assert!(is_unsupported_sync_error(&io::Error::new(
            ErrorKind::Unsupported,
            "unsupported",
        )));
        assert!(is_unsupported_sync_error(&io::Error::new(
            ErrorKind::InvalidInput,
            "invalid input",
        )));

        assert!(!is_unsupported_sync_error(&io::Error::from_raw_os_error(5))); // EIO
        assert!(!is_unsupported_sync_error(&io::Error::from_raw_os_error(
            28
        ))); // ENOSPC
        assert!(!is_unsupported_sync_error(&io::Error::from_raw_os_error(9))); // EBADF
    }
}
