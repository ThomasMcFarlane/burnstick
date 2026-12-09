use anyhow::{anyhow, bail, Context, Result};
use fatfs::{FileSystem, FsOptions};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

pub const SECTOR_SIZE: u64 = 512;
pub const GPT_SIGNATURE: &[u8; 8] = b"EFI PART";

/// EFI System Partition type GUID: C12A7328-F81F-11D2-BA4B-00A0C93EC93B (mixed-endian).
pub const EFI_SYSTEM_PART_GUID: [u8; 16] = [
    0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B,
];

/// Microsoft Basic Data Partition type GUID: EBD0A0A2-B9E5-4433-87C0-68B6B72699C7 (mixed-endian).
#[cfg(test)]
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

    pub fn is_efi_system(&self) -> bool {
        self.type_guid == EFI_SYSTEM_PART_GUID
    }
}

/// Parsed primary GPT header and non-empty partitions.
#[derive(Debug, Clone)]
pub struct GptTable {
    pub header_crc_valid: bool,
    pub entries_crc_valid: bool,
    pub disk_guid: [u8; 16],
    pub partitions: Vec<GptPartition>,
}

impl GptTable {
    /// Parse and validate the primary GPT at LBA 1 of a disk image.
    pub fn read_from<R: Read + Seek>(reader: &mut R) -> Result<Self> {
        reader.seek(SeekFrom::Start(SECTOR_SIZE))?;
        let mut header = [0u8; 512];
        reader
            .read_exact(&mut header)
            .context("read GPT primary header at LBA 1")?;

        if &header[0..8] != GPT_SIGNATURE {
            bail!("missing EFI PART signature at LBA 1");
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
            disk_guid,
            partitions,
        })
    }

    pub fn find_by_name(&self, name: &str) -> Option<&GptPartition> {
        self.partitions
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
    }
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

    let slice = SliceIo::new(&mut file, burnlog.byte_offset(), burnlog.byte_len())?;
    let fs = FileSystem::new(slice, FsOptions::new()).context("open BURNLOG FAT filesystem")?;
    {
        let root = fs.root_dir();

        {
            let mut conf_file = root
                .create_file("burnstick.conf")
                .context("create /burnstick.conf in BURNLOG")?;
            conf_file.truncate()?;
            conf_file.write_all(burnstick_conf.as_bytes())?;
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

        if let Some(binary_bytes) = ycruncher_binary {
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
    file.sync_all()?;
    Ok(())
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

    fn encode_utf16le_name(name: &str) -> [u8; 72] {
        let mut out = [0u8; 72];
        for (i, u) in name.encode_utf16().take(36).enumerate() {
            let b = u.to_le_bytes();
            out[i * 2] = b[0];
            out[i * 2 + 1] = b[1];
        }
        out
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

        // Verify Cursor unused warning is avoided
        let _ = Cursor::new([0u8; 0]);

        file.sync_all()?;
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
}
