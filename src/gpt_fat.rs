use crate::config::{fill_missing_keys, merge_keys, BurnstickConfig};
use crate::sector_io::SectorIo;
use crate::ycruncher::{self, YCruncherBundle};
use anyhow::{anyhow, bail, ensure, Context, Result};
use fatfs::{Dir, FileSystem, FsOptions, ReadWriteSeek};
use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const SECTOR_SIZE: u64 = 512;
pub const GPT_SIGNATURE: &[u8; 8] = b"EFI PART";
/// Minimum trailing unallocated GPT space (520 MiB) required for auto-appending BURNBOOT + BURNLOG.
pub const MIN_GPT_FREE_SPACE_BYTES: u64 = 520 * 1024 * 1024;
/// The specification allows entry sizes of 128 * 2^n bytes. Real disks use 128.
const MAX_GPT_ENTRY_SIZE: usize = 4096;
/// Largest text file that Burnstick reads from a FAT partition.
const MAX_TEXT_BYTES: u64 = 1024 * 1024;
/// Largest EFI loader that Burnstick reads from `BURNBOOT`.
const MAX_EFI_BYTES: u64 = 64 * 1024 * 1024;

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
        self.first_lba.saturating_mul(SECTOR_SIZE)
    }

    pub fn byte_len(&self) -> u64 {
        self.sector_len().saturating_mul(SECTOR_SIZE)
    }

    pub fn sector_len(&self) -> u64 {
        (self.last_lba.saturating_add(1)).saturating_sub(self.first_lba)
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
        reader.seek(SeekFrom::Start(lba_offset(header_lba)?))?;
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

        if !(128..=MAX_GPT_ENTRY_SIZE).contains(&part_entry_size)
            || !part_entry_size.is_power_of_two()
            || !(1..=4096).contains(&num_part_entries)
        {
            bail!(
                "invalid GPT partition entry layout: count={num_part_entries}, size={part_entry_size}"
            );
        }

        let table_bytes_len = num_part_entries
            .checked_mul(part_entry_size)
            .ok_or_else(|| anyhow!("GPT entry table size overflow"))?;
        let mut table_bytes = vec![0u8; table_bytes_len];
        reader.seek(SeekFrom::Start(lba_offset(part_entries_lba)?))?;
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
            if first_lba > last_lba || first_lba < first_usable_lba || last_lba > last_usable_lba {
                bail!(
                    "GPT partition {} has an invalid range: LBA {first_lba}..{last_lba}, usable LBA {first_usable_lba}..{last_usable_lba}",
                    idx + 1
                );
            }
            lba_offset(last_lba.saturating_add(1))?;
            let name = decode_utf16le_name(&entry[56..128]);
            partitions.push(GptPartition {
                index: idx + 1,
                name,
                type_guid,
                first_lba,
                last_lba,
            });
        }

        let mut by_start: Vec<&GptPartition> = partitions.iter().collect();
        by_start.sort_by_key(|p| p.first_lba);
        if let Some(pair) = by_start
            .windows(2)
            .find(|pair| pair[0].last_lba >= pair[1].first_lba)
        {
            bail!(
                "GPT partitions {} and {} overlap",
                pair[0].index,
                pair[1].index
            );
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

fn lba_offset(lba: u64) -> Result<u64> {
    lba.checked_mul(SECTOR_SIZE)
        .ok_or_else(|| anyhow!("LBA {lba} is out of range"))
}

/// Create a random version 4 GUID in GPT byte order.
pub(crate) fn random_guid() -> Result<[u8; 16]> {
    let mut guid = [0u8; 16];
    getrandom::fill(&mut guid).map_err(|e| anyhow!("read random bytes: {e}"))?;
    // GPT stores the first three fields little-endian, so the version is in byte 7.
    guid[7] = (guid[7] & 0x0F) | 0x40;
    guid[8] = (guid[8] & 0x3F) | 0x80;
    Ok(guid)
}

/// Current UTC time in the form that FAT and exFAT store.
pub(crate) fn utc_now() -> (fatfs::Date, fatfs::Time) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    utc_from_unix(secs)
}

fn utc_from_unix(secs: u64) -> (fatfs::Date, fatfs::Time) {
    // FAT dates cover 1980 to 2107.
    let secs = secs.clamp(315_532_800, 4_354_819_199);
    // Civil date from a day count, with years that start in March.
    let days = secs / 86_400 + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let date = fatfs::Date {
        year: (year_of_era + era * 400 + u64::from(month <= 2)) as u16,
        month: month as u16,
        day: (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u16,
    };
    let time = fatfs::Time {
        hour: (secs / 3600 % 24) as u16,
        min: (secs / 60 % 60) as u16,
        sec: (secs % 60) as u16,
        millis: 0,
    };
    (date, time)
}

#[derive(Debug)]
struct UtcClock;

impl fatfs::TimeProvider for UtcClock {
    fn get_current_date(&self) -> fatfs::Date {
        utc_now().0
    }

    fn get_current_date_time(&self) -> fatfs::DateTime {
        let (date, time) = utc_now();
        fatfs::DateTime { date, time }
    }
}

fn fat_options() -> FsOptions {
    FsOptions::new().time_provider(&UtcClock)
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

/// Details about a GPT disk that Burnstick can use without erasing it.
#[derive(Debug, Clone)]
pub struct GptFreeSpaceInfo {
    pub preserved_partitions: Vec<GptPartition>,
    pub trailing_free_bytes: u64,
    pub has_existing_burnstick: bool,
}

/// What the target disk holds before a flash.
#[derive(Debug, Clone)]
pub enum TargetLayout {
    /// No data was found, so nothing can be lost.
    Blank,
    /// Burnstick can update or append its partitions without touching the others.
    Usable(GptFreeSpaceInfo),
    /// The disk holds data that only an explicit whole-disk wipe may replace.
    NeedsWipe(String),
}

fn is_burnstick_partition(part: &GptPartition) -> bool {
    part.name.eq_ignore_ascii_case("BURNBOOT") || part.name.eq_ignore_ascii_case("BURNLOG")
}

/// Return `true` when no data is found. Reads the first and last MiB, where partition tables and
/// filesystem, encryption, RAID and LVM headers sit, plus evenly spaced samples between them.
fn is_blank<D: Read + Seek>(dev: &mut D, len: u64) -> Result<bool> {
    const EDGE: u64 = 1024 * 1024;
    const SAMPLE: u64 = 64 * 1024;
    const SAMPLES: u64 = 256;
    let edges = [(0, EDGE), (len.saturating_sub(EDGE), EDGE)];
    let samples = (1..SAMPLES).map(|i| (len / SAMPLES * i / SAMPLE * SAMPLE, SAMPLE));
    let mut buf = vec![0u8; EDGE as usize];
    for (start, size) in edges.into_iter().chain(samples) {
        let n = (len - start).min(size) as usize;
        dev.seek(SeekFrom::Start(start))?;
        dev.read_exact(&mut buf[..n])
            .context("read the target disk")?;
        if buf[..n].iter().any(|&b| b != 0) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Decide how Burnstick can use a disk of `len` bytes that is not explicitly wiped.
pub fn inspect_target<D: Read + Seek>(
    dev: &mut D,
    len: u64,
    min_free_bytes: u64,
) -> Result<TargetLayout> {
    if is_blank(dev, len)? {
        return Ok(TargetLayout::Blank);
    }
    let needs_wipe = |reason: String| Ok(TargetLayout::NeedsWipe(reason));
    let gpt = match GptTable::read_from(dev) {
        Ok(gpt) => gpt,
        Err(err) => return needs_wipe(format!("it has no usable GPT partition table ({err})")),
    };
    if !gpt.header_crc_valid || !gpt.entries_crc_valid {
        return needs_wipe("its GPT checksums are invalid".into());
    }

    let preserved_partitions: Vec<GptPartition> = gpt
        .partitions
        .iter()
        .filter(|p| !is_burnstick_partition(p))
        .cloned()
        .collect();
    match (
        gpt.find_by_name("BURNBOOT").is_some(),
        gpt.find_by_name("BURNLOG").is_some(),
    ) {
        (true, true) => {
            return Ok(TargetLayout::Usable(GptFreeSpaceInfo {
                preserved_partitions,
                trailing_free_bytes: 0,
                has_existing_burnstick: true,
            }));
        }
        (true, false) | (false, true) => {
            return needs_wipe("it holds only one of the BURNBOOT and BURNLOG partitions".into());
        }
        (false, false) => {}
    }
    if free_entry_slots(&gpt).len() < 2 {
        return needs_wipe("its GPT has fewer than 2 free partition entries".into());
    }
    let trailing_free_bytes = first_free_lba(&gpt)
        .filter(|start| *start <= gpt.last_usable_lba)
        .map_or(0, |start| (gpt.last_usable_lba - start + 1) * SECTOR_SIZE);
    if trailing_free_bytes < min_free_bytes {
        let mib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
        return needs_wipe(format!(
            "it has {:.1} MiB of free space after the last partition, and Burnstick needs {:.1} MiB",
            mib(trailing_free_bytes),
            mib(min_free_bytes)
        ));
    }
    Ok(TargetLayout::Usable(GptFreeSpaceInfo {
        preserved_partitions,
        trailing_free_bytes,
        has_existing_burnstick: false,
    }))
}

/// First 1 MiB-aligned LBA after the last partition.
fn first_free_lba(gpt: &GptTable) -> Option<u64> {
    let after_last = gpt
        .partitions
        .iter()
        .map(|p| p.last_lba)
        .max()
        .map_or(Some(gpt.first_usable_lba), |last| last.checked_add(1))?;
    after_last
        .checked_next_multiple_of(2048)
        .map(|lba| lba.max(gpt.first_usable_lba))
}

fn free_entry_slots(gpt: &GptTable) -> Vec<usize> {
    gpt.raw_entries
        .chunks_exact(gpt.part_entry_size)
        .enumerate()
        .filter(|(_, entry)| entry[0..16].iter().all(|&b| b == 0))
        .map(|(slot, _)| slot)
        .collect()
}

/// Summary returned after installing or updating `BURNBOOT` and `BURNLOG`.
#[derive(Debug, Clone)]
pub struct GptFreeSpaceInstallReport {
    pub preserved_partitions: Vec<GptPartition>,
    pub burnboot: GptPartition,
    pub burnlog: GptPartition,
}

/// `BURNBOOT` and `BURNLOG` of a staged burnstick image.
pub(crate) struct SourceImage {
    pub(crate) file: File,
    pub(crate) burnboot: GptPartition,
    pub(crate) burnlog: GptPartition,
}

pub(crate) fn open_source_image(source_img: &Path) -> Result<SourceImage> {
    let mut file =
        File::open(source_img).with_context(|| format!("open source {}", source_img.display()))?;
    let gpt = GptTable::read_from(&mut file).context("parse source burnstick GPT")?;
    if !gpt.header_crc_valid || !gpt.entries_crc_valid {
        bail!("source burnstick image has invalid GPT CRCs");
    }
    let find = |name: &str| {
        gpt.find_by_name(name)
            .cloned()
            .ok_or_else(|| anyhow!("source image is missing the {name} partition"))
    };
    Ok(SourceImage {
        burnboot: find("BURNBOOT")?,
        burnlog: find("BURNLOG")?,
        file,
    })
}

/// Read the GPT of a disk that Burnstick is about to change.
fn read_target_gpt<D: Read + Seek>(dev: &mut D) -> Result<GptTable> {
    let gpt = GptTable::read_from(dev)
        .context("target device does not have a valid GPT partition table")?;
    if !gpt.header_crc_valid || !gpt.entries_crc_valid {
        bail!("target device GPT CRC validation failed; refusing to modify disk");
    }
    Ok(gpt)
}

fn find_partition(gpt: &GptTable, name: &str) -> Result<GptPartition> {
    gpt.find_by_name(name)
        .cloned()
        .ok_or_else(|| anyhow!("{name} partition not found in GPT"))
}

/// Append `BURNBOOT` and `BURNLOG` from a staged burnstick image to the free space at the end of a
/// GPT disk. Existing partitions are never modified. The caller must call [`SectorIo::finish`].
pub fn append_to_gpt<D: Read + Write + Seek>(
    source_img: &Path,
    dev: &mut D,
) -> Result<GptFreeSpaceInstallReport> {
    let mut src = open_source_image(source_img)?;
    let gpt = read_target_gpt(dev)?;
    if gpt.partitions.iter().any(is_burnstick_partition) {
        bail!("target disk already holds a BURNBOOT or BURNLOG partition");
    }

    let slots = free_entry_slots(&gpt);
    let [boot_slot, log_slot, ..] = slots[..] else {
        bail!("target GPT has fewer than 2 free partition slots");
    };
    let boot_first = first_free_lba(&gpt)
        .ok_or_else(|| anyhow!("target GPT ends beyond the addressable range"))?;
    let boot_last = boot_first + src.burnboot.sector_len() - 1;
    let log_first = align_up(boot_last + 1, 2048);
    let log_last = log_first + src.burnlog.sector_len() - 1;
    if log_last > gpt.last_usable_lba {
        let available = (gpt.last_usable_lba + 1).saturating_sub(boot_first);
        let required = log_last - boot_first + 1;
        bail!(
            "not enough trailing unallocated space: available {:.1} MiB, required {:.1} MiB. Shrink an existing partition or pass --wipe to overwrite the entire disk.",
            (available * SECTOR_SIZE) as f64 / (1024.0 * 1024.0),
            (required * SECTOR_SIZE) as f64 / (1024.0 * 1024.0),
        );
    }

    copy_range(
        &mut src.file,
        src.burnboot.byte_offset(),
        dev,
        boot_first * SECTOR_SIZE,
        src.burnboot.byte_len(),
    )
    .context("write BURNBOOT partition payload")?;
    copy_range(
        &mut src.file,
        src.burnlog.byte_offset(),
        dev,
        log_first * SECTOR_SIZE,
        src.burnlog.byte_len(),
    )
    .context("write BURNLOG partition payload")?;

    let mut entries = gpt.raw_entries.clone();
    for (slot, type_guid, first, last, name) in [
        (
            boot_slot,
            EFI_SYSTEM_PART_GUID,
            boot_first,
            boot_last,
            "BURNBOOT",
        ),
        (
            log_slot,
            BASIC_DATA_PART_GUID,
            log_first,
            log_last,
            "BURNLOG",
        ),
    ] {
        let start = slot * gpt.part_entry_size;
        write_gpt_entry(
            &mut entries[start..start + gpt.part_entry_size],
            &type_guid,
            &random_guid()?,
            first,
            last,
            name,
        );
    }
    write_updated_gpt(dev, &gpt, &entries)?;

    let verified = read_target_gpt(dev).context("verify primary GPT after install")?;
    Ok(GptFreeSpaceInstallReport {
        preserved_partitions: gpt.partitions,
        burnboot: find_partition(&verified, "BURNBOOT")?,
        burnlog: find_partition(&verified, "BURNLOG")?,
    })
}

/// Store new partition entries in the backup GPT and then in the primary GPT.
fn write_updated_gpt<D: Read + Write + Seek>(
    dev: &mut D,
    gpt: &GptTable,
    entries: &[u8],
) -> Result<()> {
    let entries_crc = crc32fast::hash(entries);
    let entries_sectors = (entries.len() as u64).div_ceil(SECTOR_SIZE);
    let header = |current: u64, other: u64, entries_lba: u64| {
        let mut hdr = gpt.raw_header;
        hdr[24..32].copy_from_slice(&current.to_le_bytes());
        hdr[32..40].copy_from_slice(&other.to_le_bytes());
        hdr[72..80].copy_from_slice(&entries_lba.to_le_bytes());
        hdr[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        hdr[16..20].fill(0);
        let crc = crc32fast::hash(&hdr[..gpt.header_size]);
        hdr[16..20].copy_from_slice(&crc.to_le_bytes());
        hdr
    };

    let backup_entries_lba = gpt
        .backup_lba
        .checked_sub(entries_sectors)
        .filter(|lba| *lba > gpt.last_usable_lba)
        .ok_or_else(|| anyhow!("the backup GPT overlaps the usable disk area"))?;
    for (offset_lba, bytes, what) in [
        (backup_entries_lba, entries, "backup GPT partition entries"),
        (
            gpt.backup_lba,
            &header(gpt.backup_lba, 1, backup_entries_lba)[..],
            "backup GPT header",
        ),
        (
            gpt.part_entries_lba,
            entries,
            "primary GPT partition entries",
        ),
        (
            1,
            &header(1, gpt.backup_lba, gpt.part_entries_lba)[..],
            "primary GPT header",
        ),
    ] {
        dev.seek(SeekFrom::Start(lba_offset(offset_lba)?))?;
        dev.write_all(bytes)
            .with_context(|| format!("write {what}"))?;
    }
    dev.flush()?;
    Ok(())
}

pub(crate) fn write_gpt_entry(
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

/// Replace the contents of `BURNBOOT` on an existing burnstick disk. No other partition and no
/// partition table changes. The caller must call [`SectorIo::finish`].
pub fn replace_burnboot<D: Read + Write + Seek>(
    source_img: &Path,
    dev: &mut D,
) -> Result<GptFreeSpaceInstallReport> {
    let mut src = open_source_image(source_img)?;
    let gpt = read_target_gpt(dev)?;
    let burnboot = find_partition(&gpt, "BURNBOOT")?;
    let burnlog = find_partition(&gpt, "BURNLOG")?;
    if burnboot.sector_len() < src.burnboot.sector_len() {
        bail!(
            "existing BURNBOOT partition ({} sectors) is smaller than source ({} sectors)",
            burnboot.sector_len(),
            src.burnboot.sector_len()
        );
    }
    copy_range(
        &mut src.file,
        src.burnboot.byte_offset(),
        dev,
        burnboot.byte_offset(),
        src.burnboot.byte_len(),
    )
    .context("write updated BURNBOOT partition payload")?;
    dev.flush()?;
    Ok(GptFreeSpaceInstallReport {
        preserved_partitions: gpt
            .partitions
            .into_iter()
            .filter(|p| !is_burnstick_partition(p))
            .collect(),
        burnboot,
        burnlog,
    })
}

pub(crate) fn copy_range<S: Read + Seek, D: Write + Seek>(
    src: &mut S,
    src_offset: u64,
    dst: &mut D,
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
    crate::logs::sanitize_terminal(&String::from_utf16_lossy(&units))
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
        ensure!(
            start
                .checked_add(len)
                .is_some_and(|end| end <= i64::MAX as u64),
            "partition range is out of bounds"
        );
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
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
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
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.pos >= self.len {
            return Ok(0);
        }
        let max_write = (self.len - self.pos).min(buf.len() as u64) as usize;
        let n = self.inner.write(&buf[..max_write])?;
        self.pos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<T: Seek> Seek for SliceIo<T> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let new_pos = match pos {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(off) => self.len.checked_add_signed(off),
            SeekFrom::Current(off) => self.pos.checked_add_signed(off),
        };
        let clamped = new_pos
            .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "seek outside the partition"))?
            .min(self.len);
        self.inner.seek(SeekFrom::Start(self.start + clamped))?;
        self.pos = clamped;
        Ok(self.pos)
    }
}

/// How to combine a new configuration with the one already on `BURNLOG`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigMerge {
    /// The user chose these values, so they replace the stored ones.
    Replace,
    /// These are defaults, so they only fill in missing keys.
    KeepExisting,
}

/// Changes to apply to `BURNLOG`. Machine and run history is never touched.
#[derive(Default)]
pub struct BurnlogUpdate<'a> {
    pub config: Option<(&'a BurnstickConfig, ConfigMerge)>,
    pub ycruncher: Option<&'a YCruncherBundle>,
    pub remove_ycruncher: bool,
}

/// Apply `update` to `BURNLOG` in place. Returns `true` if y-cruncher was removed.
/// The caller must call [`SectorIo::finish`].
pub fn update_burnlog<D: Read + Write + Seek>(
    dev: &mut D,
    update: &BurnlogUpdate<'_>,
) -> Result<bool> {
    let burnlog = find_partition(&GptTable::read_from(dev)?, "BURNLOG")?;
    let slice = SliceIo::new(&mut *dev, burnlog.byte_offset(), burnlog.byte_len())?;
    let fs = FileSystem::new(slice, fat_options()).context("open BURNLOG FAT filesystem")?;
    let mut removed = false;
    {
        let root = fs.root_dir();
        if let Some((config, merge)) = update.config {
            let existing = read_text(&root, "burnstick.conf")?.unwrap_or_default();
            let wanted = config.to_conf_string();
            let merged = match merge {
                ConfigMerge::Replace => merge_keys(&existing, &wanted),
                ConfigMerge::KeepExisting => fill_missing_keys(&existing, &wanted),
            };
            write_fat_file(&root, "burnstick.conf", merged.as_bytes())?;

            // GRUB must use the values that are really stored.
            let effective =
                BurnstickConfig::from_conf_str(&merged).unwrap_or_else(|_| config.clone());
            let existing = read_text(&root, "grubenv")?.unwrap_or_default();
            write_fat_file(&root, "grubenv", &effective.to_grubenv(&existing))?;
        }
        if update.remove_ycruncher {
            removed = ycruncher::remove(&root)?;
        } else if let Some(bundle) = update.ycruncher {
            let needed = bundle.space_needed(u64::from(fs.cluster_size()));
            ycruncher::remove(&root)?;
            let stats = fs.stats().context("read free space on BURNLOG")?;
            let free = u64::from(stats.free_clusters()) * u64::from(stats.cluster_size());
            ensure!(
                free >= needed,
                "BURNLOG has {:.1} MiB free, but y-cruncher needs {:.1} MiB. Delete old runs and try again.",
                free as f64 / (1024.0 * 1024.0),
                needed as f64 / (1024.0 * 1024.0)
            );
            ycruncher::install(&root, bundle)?;
        }
    }
    fs.unmount().context("flush BURNLOG filesystem")?;
    if update.ycruncher.is_some() {
        let mut slice = SliceIo::new(&mut *dev, burnlog.byte_offset(), burnlog.byte_len())?;
        repair_dot_entries(&mut slice, b"EXTRAS     ").context("finish /extras on BURNLOG")?;
    }
    dev.flush()?;
    Ok(removed)
}

/// Correct the `.` and `..` entries below one root directory of a FAT32 volume.
///
/// `fatfs` 0.3 gives these entries long names, which `fsck.fat` and Windows report as damage.
/// `short_name` is the 11-byte name of the directory.
fn repair_dot_entries<T: Read + Write + Seek>(vol: &mut T, short_name: &[u8; 11]) -> Result<()> {
    const DIR_ENTRY: usize = 32;
    const LFN_ATTR: u8 = 0x0F;
    let mut bpb = [0u8; 512];
    vol.seek(SeekFrom::Start(0))?;
    vol.read_exact(&mut bpb)?;
    let u16_at = |b: &[u8], at: usize| u64::from(u16::from_le_bytes([b[at], b[at + 1]]));
    let u32_at = |b: &[u8], at: usize| u16_at(b, at) | u16_at(b, at + 2) << 16;
    if u16_at(&bpb, 22) != 0 {
        return Ok(()); // FAT12 or FAT16
    }
    let sector = u16_at(&bpb, 11);
    let cluster_len = sector * u64::from(bpb[13]);
    let fat_offset = u16_at(&bpb, 14) * sector;
    let data_offset = fat_offset + u64::from(bpb[16]) * u32_at(&bpb, 36) * sector;
    let root = u32_at(&bpb, 44);
    ensure!(cluster_len >= 512, "invalid FAT32 cluster size");
    let entry_cluster = |e: &[u8]| u16_at(e, 20) << 16 | u16_at(e, 26);

    // Directory clusters still to visit, with the parent of each directory.
    let mut pending = vec![(root, None)];
    let mut visited = 0;
    while let Some((first, parent)) = pending.pop() {
        let mut cluster = first;
        let mut at_end = false;
        while (2..0x0FFF_FFF7).contains(&cluster) && !at_end {
            visited += 1;
            ensure!(visited <= 65_536, "the FAT directory tree is damaged");
            let offset = data_offset + (cluster - 2) * cluster_len;
            let mut data = vec![0u8; cluster_len as usize];
            vol.seek(SeekFrom::Start(offset))?;
            vol.read_exact(&mut data)?;

            // fatfs writes: long ".", short ".", long "..", short "..".
            let dots = cluster == first && data[11] == LFN_ATTR && data[32..43] == *b".          ";
            if let (true, Some(parent)) = (dots && data[96..107] == *b"..         ", parent) {
                data.copy_within(32..64, 0);
                data.copy_within(96..128, 32);
                // The root directory is always cluster 0 in a ".." entry.
                let up: u64 = if parent == root { 0 } else { parent };
                data[52..54].copy_from_slice(&((up >> 16) as u16).to_le_bytes());
                data[58..60].copy_from_slice(&(up as u16).to_le_bytes());
                data[64] = 0xE5;
                data[96] = 0xE5;
                vol.seek(SeekFrom::Start(offset))?;
                vol.write_all(&data[..128])?;
            }

            for entry in data.as_chunks::<DIR_ENTRY>().0 {
                if entry[0] == 0 {
                    at_end = true;
                    break;
                }
                let is_dir = entry[11] & 0x18 == 0x10;
                let wanted = parent.is_some() || entry[..11] == *short_name;
                if is_dir && wanted && entry[0] != 0xE5 && entry[0] != b'.' {
                    pending.push((entry_cluster(entry), Some(first)));
                }
            }
            let mut next = [0u8; 4];
            vol.seek(SeekFrom::Start(fat_offset + cluster * 4))?;
            vol.read_exact(&mut next)?;
            cluster = u64::from(u32::from_le_bytes(next) & 0x0FFF_FFFF);
        }
    }
    vol.flush()?;
    Ok(())
}

pub(crate) fn write_fat_file<T: ReadWriteSeek>(
    dir: &Dir<'_, T>,
    name: &str,
    data: &[u8],
) -> Result<()> {
    let write = || -> io::Result<()> {
        let mut file = dir.create_file(name)?;
        file.truncate()?;
        file.write_all(data)?;
        file.flush()
    };
    write().with_context(|| format!("write {name}"))
}

/// Read a file of at most `max_len` bytes. Returns `None` when it does not exist.
pub(crate) fn read_fat_file<T: ReadWriteSeek>(
    dir: &Dir<'_, T>,
    name: &str,
    max_len: u64,
) -> Result<Option<Vec<u8>>> {
    let file = match dir.open_file(name) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("open {name}")),
    };
    let mut bytes = Vec::new();
    file.take(max_len + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read {name}"))?;
    ensure!(
        bytes.len() as u64 <= max_len,
        "{name} is larger than {max_len} bytes"
    );
    Ok(Some(bytes))
}

fn read_text<T: ReadWriteSeek>(dir: &Dir<'_, T>, name: &str) -> Result<Option<String>> {
    let bytes = read_fat_file(dir, name, MAX_TEXT_BYTES)?;
    Ok(bytes.map(|b| String::from_utf8_lossy(&b).into_owned()))
}

/// Extract the UEFI bootloader binary (`/EFI/burnstick/grubx64.efi`, falling back to
/// `/EFI/BOOT/BOOTX64.EFI`) from the `BURNBOOT` partition of a burnstick image.
pub fn extract_burnboot_efi(source_img: &Path) -> Result<Option<Vec<u8>>> {
    let file =
        File::open(source_img).with_context(|| format!("open image {}", source_img.display()))?;
    let mut dev = SectorIo::from_file(file)?;
    let burnboot = find_partition(&GptTable::read_from(&mut dev)?, "BURNBOOT")?;
    let slice = SliceIo::new(&mut dev, burnboot.byte_offset(), burnboot.byte_len())?;
    let fs = FileSystem::new(slice, FsOptions::new()).context("open BURNBOOT FAT filesystem")?;
    let root = fs.root_dir();
    for path in ["EFI/burnstick/grubx64.efi", "EFI/BOOT/BOOTX64.EFI"] {
        if let Some(bytes) = read_fat_file(&root, path, MAX_EFI_BYTES)? {
            return Ok(Some(bytes));
        }
    }
    Ok(None)
}

/// Inspect the `BURNLOG` partition in an image: return `burnstick.conf` and the size of
/// `/extras/y-cruncher`.
pub fn inspect_burnlog(image_path: &Path) -> Result<(Option<String>, Option<u64>)> {
    let file =
        File::open(image_path).with_context(|| format!("open image {}", image_path.display()))?;
    let mut dev = SectorIo::from_file(file)?;
    let burnlog = find_partition(&GptTable::read_from(&mut dev)?, "BURNLOG")?;
    let slice = SliceIo::new(&mut dev, burnlog.byte_offset(), burnlog.byte_len())?;
    let fs = FileSystem::new(slice, FsOptions::new()).context("open BURNLOG FAT filesystem")?;
    let root = fs.root_dir();
    let conf = read_text(&root, "burnstick.conf")?;
    let ycruncher_size = match root.open_file("extras/y-cruncher") {
        Ok(mut f) => Some(f.seek(SeekFrom::End(0))?),
        Err(_) => None,
    };
    Ok((conf, ycruncher_size))
}

#[cfg(test)]
pub mod test_helpers {
    use super::*;
    use fatfs::{format_volume, FatType, FormatVolumeOptions};
    use std::fs::OpenOptions;

    /// Create files, and their parent directories, in a FAT partition of an image.
    pub(crate) fn write_partition_files(img: &Path, partition: &str, files: &[(&str, &[u8])]) {
        let file = OpenOptions::new().read(true).write(true).open(img).unwrap();
        let mut dev = SectorIo::from_file(file).unwrap();
        let part = find_partition(&GptTable::read_from(&mut dev).unwrap(), partition).unwrap();
        let slice = SliceIo::new(&mut dev, part.byte_offset(), part.byte_len()).unwrap();
        let fs = FileSystem::new(slice, FsOptions::new()).unwrap();
        for (path, bytes) in files {
            let mut dir = fs.root_dir();
            let (parents, name) = path.rsplit_once('/').unwrap_or(("", path));
            for parent in parents.split('/').filter(|p| !p.is_empty()) {
                dir = dir.create_dir(parent).unwrap();
            }
            write_fat_file(&dir, name, bytes).unwrap();
        }
        fs.unmount().unwrap();
    }

    /// Read one file from a FAT partition.
    pub(crate) fn read_partition_file<D: Read + Write + Seek>(
        dev: &mut D,
        partition: &str,
        path: &str,
    ) -> Option<Vec<u8>> {
        let part = find_partition(&GptTable::read_from(dev).unwrap(), partition).unwrap();
        let slice = SliceIo::new(dev, part.byte_offset(), part.byte_len()).unwrap();
        let fs = FileSystem::new(slice, FsOptions::new()).unwrap();
        let bytes = read_fat_file(&fs.root_dir(), path, u64::MAX - 1).unwrap();
        bytes
    }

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

        sync_file_or_device(&file)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::test_helpers::{read_partition_file, write_partition_files};
    use super::*;
    use crate::config::Profile;
    use crate::sector_io::test_device::StrictDevice;
    use std::fs::OpenOptions;
    use tempfile::tempdir;

    const MIB: u64 = 1024 * 1024;

    /// Load an image into a device that rejects unaligned I/O, like a Windows `PhysicalDrive`.
    fn strict(img: &Path) -> SectorIo<StrictDevice> {
        let data = std::fs::read(img).unwrap();
        let len = data.len() as u64;
        let mut device = StrictDevice::new(0);
        device.data = data;
        SectorIo::new(device, len)
    }

    fn partition_bytes(dev: &SectorIo<StrictDevice>, part: &GptPartition) -> Vec<u8> {
        let start = part.byte_offset() as usize;
        dev.inner().data[start..start + part.byte_len() as usize].to_vec()
    }

    #[test]
    fn burnlog_update_round_trip() {
        let dir = tempdir().unwrap();
        let img = dir.path().join("test.img");
        test_helpers::create_synthetic_image(&img).unwrap();
        let bundle = crate::ycruncher::tests::fake_bundle();
        let cfg = BurnstickConfig::for_profile(Profile::Quick);

        let mut dev = strict(&img);
        update_burnlog(
            &mut dev,
            &BurnlogUpdate {
                config: Some((&cfg, ConfigMerge::Replace)),
                ycruncher: Some(&bundle),
                ..Default::default()
            },
        )
        .unwrap();
        dev.finish().unwrap();
        let mut read = |path: &str| read_partition_file(&mut dev, "BURNLOG", path);
        assert_eq!(
            read("burnstick.conf").unwrap(),
            cfg.to_conf_string().as_bytes()
        );
        assert_eq!(read("extras/y-cruncher").unwrap(), b"\x7fELF launcher");
        assert_eq!(
            read("extras/Binaries/05-A64 ~ Kasumi").unwrap(),
            b"\x7fELF kasumi"
        );
        assert_eq!(
            read("extras/Binaries/Digits/Gamma(\u{2153}).txt").unwrap(),
            b"digits"
        );
        // No directory may hold a long name for "." or "..".
        let long_dot = |unit: u8| [0x41, b'.', 0, unit, 0];
        for pattern in [long_dot(0), long_dot(b'.')] {
            let found = dev
                .inner()
                .data
                .as_chunks::<32>()
                .0
                .iter()
                .any(|e| e.starts_with(&pattern) && e[11] == 0x0F);
            assert!(!found, "a directory has a long name for a dot entry");
        }

        let removed = update_burnlog(
            &mut dev,
            &BurnlogUpdate {
                remove_ycruncher: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(removed);
        assert!(read_partition_file(&mut dev, "BURNLOG", "extras/y-cruncher").is_none());
        assert!(
            read_partition_file(&mut dev, "BURNLOG", "extras/Binaries/05-A64 ~ Kasumi").is_none()
        );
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
    fn append_preserves_existing_partitions() {
        let dir = tempdir().unwrap();
        let src_img = dir.path().join("burnstick.img");
        let gpt_img = dir.path().join("gpt-existing.img");
        test_helpers::create_synthetic_image(&src_img).unwrap();
        let (ventoy_sentinel, vtoyefi_sentinel) =
            create_synthetic_ventoy_disk(&gpt_img, 48).unwrap();

        let mut dev = strict(&gpt_img);
        let len = dev.len();
        let TargetLayout::Usable(info) = inspect_target(&mut dev, len, 40 * MIB).unwrap() else {
            panic!("free space was not found");
        };
        assert_eq!(info.preserved_partitions.len(), 2);
        assert!(!info.has_existing_burnstick);

        let report = append_to_gpt(&src_img, &mut dev).unwrap();
        dev.finish().unwrap();
        assert!(report.burnboot.is_efi_system());
        assert!(!report.burnlog.is_efi_system());

        let gpt = GptTable::read_from(&mut dev).unwrap();
        assert!(gpt.header_crc_valid && gpt.entries_crc_valid);
        assert_eq!(gpt.partitions.len(), 4);
        let backup = GptTable::read_at_lba(&mut dev, gpt.backup_lba).unwrap();
        assert!(backup.header_crc_valid && backup.entries_crc_valid);
        assert_eq!(backup.raw_entries, gpt.raw_entries);

        let ventoy = partition_bytes(&dev, gpt.find_by_name("Ventoy").unwrap());
        assert!(ventoy.starts_with(&ventoy_sentinel));
        let vtoyefi = partition_bytes(&dev, gpt.find_by_name("VTOYEFI").unwrap());
        assert!(vtoyefi.starts_with(&vtoyefi_sentinel));

        // A second append must not add another pair.
        assert!(append_to_gpt(&src_img, &mut dev).is_err());
    }

    #[test]
    fn update_in_place_keeps_burnlog_history() {
        let dir = tempdir().unwrap();
        let old = dir.path().join("stick.img");
        let new = dir.path().join("new.img");
        test_helpers::create_synthetic_image(&old).unwrap();
        test_helpers::create_synthetic_image(&new).unwrap();
        write_partition_files(&new, "BURNBOOT", &[("EFI/BOOT/BOOTX64.EFI", b"new loader")]);
        let run = "machines/abc/runs/20261210T010000Z/summary.json";
        write_partition_files(
            &old,
            "BURNLOG",
            &[
                (run, b"history"),
                (
                    "burnstick.conf",
                    b"PROFILE=quick\nMEMTEST_PASSES=9\nUI_MODE=tui\nDISPLAY_ROTATION=90\n",
                ),
                (
                    "grubenv",
                    b"# GRUB Environment Block\nnext_boot=memtest\nsaved_entry=linux\n####",
                ),
            ],
        );

        let mut dev = strict(&old);
        let len = dev.len();
        assert!(matches!(
            inspect_target(&mut dev, len, MIN_GPT_FREE_SPACE_BYTES).unwrap(),
            TargetLayout::Usable(info) if info.has_existing_burnstick
        ));
        let defaults = BurnstickConfig::for_profile(Profile::Standard);
        update_burnlog(
            &mut dev,
            &BurnlogUpdate {
                config: Some((&defaults, ConfigMerge::KeepExisting)),
                ..Default::default()
            },
        )
        .unwrap();
        replace_burnboot(&new, &mut dev).unwrap();
        dev.finish().unwrap();

        assert_eq!(
            read_partition_file(&mut dev, "BURNLOG", run).unwrap(),
            b"history"
        );
        assert_eq!(
            read_partition_file(&mut dev, "BURNBOOT", "EFI/BOOT/BOOTX64.EFI").unwrap(),
            b"new loader"
        );
        let conf = read_partition_file(&mut dev, "BURNLOG", "burnstick.conf").unwrap();
        let conf = String::from_utf8(conf).unwrap();
        assert!(
            conf.starts_with("PROFILE=quick\nMEMTEST_PASSES=9\nUI_MODE=tui\nDISPLAY_ROTATION=90\n")
        );
        // GRUB follows the stored value, not the new default.
        let grubenv = read_partition_file(&mut dev, "BURNLOG", "grubenv").unwrap();
        assert_eq!(grubenv.len(), 1024);
        assert!(grubenv.starts_with(
            b"# GRUB Environment Block\nnext_boot=linux\nMEMTEST_PASSES=9\nsaved_entry=linux\n###"
        ));
        assert!(read_partition_file(&mut dev, "BURNLOG", "grub-override.cfg").is_none());
    }

    #[test]
    fn disks_with_data_always_need_a_wipe() {
        let dir = tempdir().unwrap();
        let img = dir.path().join("disk.img");
        let reason = |dev: &mut SectorIo<StrictDevice>| {
            let len = dev.len();
            match inspect_target(dev, len, 40 * MIB).unwrap() {
                TargetLayout::NeedsWipe(reason) => reason,
                other => panic!("expected NeedsWipe, found {other:?}"),
            }
        };

        let mut blank = SectorIo::new(StrictDevice::new(64 * MIB), 64 * MIB);
        assert!(matches!(
            inspect_target(&mut blank, 64 * MIB, 1).unwrap(),
            TargetLayout::Blank
        ));

        // An MBR disk, or a filesystem without a partition table.
        blank.seek(SeekFrom::Start(510)).unwrap();
        blank.write_all(&[0x55, 0xAA]).unwrap();
        assert!(reason(&mut blank).contains("no usable GPT"));

        // Not enough free space.
        create_synthetic_ventoy_disk(&img, 4).unwrap();
        let mut dev = strict(&img);
        assert!(reason(&mut dev).contains("free space"));

        // A damaged partition table.
        dev.seek(SeekFrom::Start(2 * SECTOR_SIZE + 40)).unwrap();
        dev.write_all(&[0]).unwrap();
        assert!(reason(&mut dev).contains("checksums"));

        // Only one of the two Burnstick partitions.
        test_helpers::create_synthetic_image(&img).unwrap();
        let mut dev = strict(&img);
        let gpt = GptTable::read_from(&mut dev).unwrap();
        let mut entries = gpt.raw_entries.clone();
        entries[128..256].fill(0);
        write_updated_gpt(&mut dev, &gpt, &entries).unwrap();
        assert!(reason(&mut dev).contains("only one"));
    }

    #[test]
    fn append_rejects_insufficient_trailing_space() {
        let dir = tempdir().unwrap();
        let src_img = dir.path().join("burnstick.img");
        let gpt_img = dir.path().join("gpt-small.img");
        test_helpers::create_synthetic_image(&src_img).unwrap();
        create_synthetic_ventoy_disk(&gpt_img, 4).unwrap();

        let mut dev = strict(&gpt_img);
        let before = dev.inner().data.clone();
        let err = append_to_gpt(&src_img, &mut dev).unwrap_err();
        assert!(
            err.to_string()
                .contains("not enough trailing unallocated space"),
            "unexpected error: {err}"
        );
        dev.finish().unwrap();
        assert!(dev.inner().data == before, "a refused append wrote data");
    }

    #[test]
    fn crafted_partition_ranges_are_refused() {
        let dir = tempdir().unwrap();
        let img = dir.path().join("test.img");
        test_helpers::create_synthetic_image(&img).unwrap();
        let parse_with = |ranges: [(u64, u64); 2]| {
            let mut dev = strict(&img);
            let gpt = GptTable::read_from(&mut dev).unwrap();
            let mut entries = gpt.raw_entries.clone();
            for (i, (first, last)) in ranges.into_iter().enumerate() {
                entries[i * 128 + 32..i * 128 + 40].copy_from_slice(&first.to_le_bytes());
                entries[i * 128 + 40..i * 128 + 48].copy_from_slice(&last.to_le_bytes());
            }
            write_updated_gpt(&mut dev, &gpt, &entries).unwrap();
            GptTable::read_from(&mut dev).map(|_| ())
        };
        parse_with([(2048, 10239), (10240, 81886)]).unwrap();
        for ranges in [
            [(10239, 2048), (10240, 81886)],
            [(2048, 10240), (10240, 81886)],
            [(1, 10239), (10240, 81886)],
            [(2048, 10239), (10240, u64::MAX)],
            [(u64::MAX, u64::MAX), (10240, 81886)],
        ] {
            assert!(parse_with(ranges).is_err(), "accepted {ranges:?}");
        }
        assert!(SliceIo::new(std::io::Cursor::new(vec![0u8; 512]), u64::MAX, 2).is_err());
    }

    #[test]
    fn file_reads_have_a_size_limit() {
        let dir = tempdir().unwrap();
        let img = dir.path().join("test.img");
        test_helpers::create_synthetic_image(&img).unwrap();
        let large = vec![b'x'; MAX_TEXT_BYTES as usize + 1];
        write_partition_files(&img, "BURNLOG", &[("burnstick.conf", &large)]);
        let err = inspect_burnlog(&img).unwrap_err();
        assert!(err.to_string().contains("larger than"));
    }

    #[test]
    fn random_guids_are_version_4_and_unique() {
        let a = random_guid().unwrap();
        let b = random_guid().unwrap();
        assert_ne!(a, b);
        for guid in [a, b] {
            assert_eq!(guid[7] >> 4, 4);
            assert_eq!(guid[8] >> 6, 0b10);
        }
    }

    #[test]
    fn converts_unix_time_to_fat_dates() {
        let parts = |secs| {
            let (d, t) = utc_from_unix(secs);
            (d.year, d.month, d.day, t.hour, t.min, t.sec)
        };
        assert_eq!(parts(0), (1980, 1, 1, 0, 0, 0));
        assert_eq!(parts(951_827_696), (2000, 2, 29, 12, 34, 56));
        assert_eq!(parts(1_798_761_599), (2026, 12, 31, 23, 59, 59));
        assert_eq!(parts(u64::MAX), (2107, 12, 31, 23, 59, 59));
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
