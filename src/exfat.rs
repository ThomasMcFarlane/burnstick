//! Minimal exFAT formatter and file writer for the `Ventoy` partition.
//!
//! Supports what Burnstick needs: format a volume, read a small file, and create or replace a file.
//! It never moves or deletes other files. File names are limited to ASCII.

use crate::gpt_fat::align_up;
use anyhow::{anyhow, bail, ensure, Context, Result};
use std::io::{Read, Seek, SeekFrom, Write};

/// Up-case table from the exFAT specification, in its compressed form.
const UPCASE_TABLE: &[u8] = include_bytes!("exfat_upcase.bin");
const UPCASE_CHECKSUM: u32 = 0xE619_D30D;

const SECTOR: u64 = 512;
const ENTRY: usize = 32;
const FAT_END: u32 = 0xFFFF_FFFF;
const FAT_BAD: u32 = 0xFFFF_FFF7;
/// Largest directory that the specification allows.
const MAX_DIR_BYTES: u64 = 256 * 1024 * 1024;

const TYPE_FILE: u8 = 0x85;
const TYPE_STREAM: u8 = 0xC0;
const TYPE_NAME: u8 = 0xC1;
const TYPE_BITMAP: u8 = 0x81;
const ATTR_DIRECTORY: u16 = 0x10;
const ATTR_ARCHIVE: u16 = 0x20;
const FLAG_ALLOCATED: u8 = 0x01;
const FLAG_NO_FAT_CHAIN: u8 = 0x02;
const VOLUME_DIRTY: u16 = 0x02;

/// Return `true` when the boot sector belongs to an exFAT volume.
pub fn is_exfat(boot_sector: &[u8]) -> bool {
    boot_sector.get(3..11) == Some(b"EXFAT   ".as_slice())
}

fn boot_checksum(sectors: &[u8]) -> u32 {
    sectors
        .iter()
        .enumerate()
        .filter(|(i, _)| !matches!(i, 106 | 107 | 112))
        .fold(0u32, |sum, (_, &b)| {
            sum.rotate_right(1).wrapping_add(u32::from(b))
        })
}

fn sum16(bytes: impl Iterator<Item = u8>) -> u16 {
    bytes.fold(0u16, |sum, b| {
        sum.rotate_right(1).wrapping_add(u16::from(b))
    })
}

fn set_entry_checksum(set: &mut [u8]) {
    let sum = sum16(
        set.iter()
            .enumerate()
            .filter(|(i, _)| !matches!(i, 2 | 3))
            .map(|(_, &b)| b),
    );
    set[2..4].copy_from_slice(&sum.to_le_bytes());
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from(u32_at(b, at)) | u64::from(u32_at(b, at + 4)) << 32
}

/// Position of an entry set: its directory and the index of its first entry.
#[derive(Debug, Clone)]
struct SetLocation {
    dir_clusters: Vec<u32>,
    index: usize,
    entries: usize,
}

#[derive(Debug, Clone)]
struct Node {
    location: SetLocation,
    attributes: u16,
    clusters: Vec<u32>,
    length: u64,
    valid_length: u64,
}

struct Directory {
    clusters: Vec<u32>,
    /// Entry set of the directory itself. `None` for the root directory.
    location: Option<SetLocation>,
}

/// Open exFAT volume inside a partition window.
pub struct ExfatVolume<T: Read + Write + Seek> {
    io: T,
    fat_offset: u64,
    heap_offset: u64,
    cluster_size: u64,
    cluster_count: u32,
    root: Vec<u32>,
    bitmap: Vec<u8>,
    bitmap_clusters: Vec<u32>,
    timestamp: u32,
}

/// Format `volume_len` bytes as exFAT. `partition_lba` is the first sector of the partition.
///
/// The cluster sizes match the official Ventoy installer.
pub fn format<T: Read + Write + Seek>(
    io: &mut T,
    volume_len: u64,
    partition_lba: u64,
    label: &str,
) -> Result<()> {
    let sectors = volume_len / SECTOR;
    let cluster_shift: u32 = if volume_len > 32 << 30 { 8 } else { 6 };
    let cluster_sectors = 1u64 << cluster_shift;
    let align = if volume_len >= 64 << 20 { 2048 } else { 64 };

    let fat_offset = align;
    let max_clusters = sectors.saturating_sub(fat_offset) / cluster_sectors;
    let fat_sectors = ((max_clusters + 2) * 4).div_ceil(SECTOR);
    let heap_offset = align_up(fat_offset + fat_sectors, align);
    let cluster_count = sectors.saturating_sub(heap_offset) / cluster_sectors;
    ensure!(
        (16..=0xFFFF_FFF5).contains(&cluster_count),
        "partition of {volume_len} bytes cannot hold an exFAT filesystem"
    );
    let cluster_count = cluster_count as u32;
    let label: Vec<u16> = label.encode_utf16().collect();
    ensure!(
        label.len() <= 11,
        "exFAT label is longer than 11 characters"
    );

    let cluster_size = cluster_sectors * SECTOR;
    let bitmap_len = u64::from(cluster_count).div_ceil(8);
    let bitmap_clusters = bitmap_len.div_ceil(cluster_size) as u32;
    let upcase_clusters = (UPCASE_TABLE.len() as u64).div_ceil(cluster_size) as u32;
    let upcase_first = 2 + bitmap_clusters;
    let root_first = upcase_first + upcase_clusters;
    let used = bitmap_clusters + upcase_clusters + 1;

    // Clear the FAT and the system clusters, so that no old data shows through.
    zero_range(io, fat_offset * SECTOR, fat_sectors * SECTOR)?;
    zero_range(io, heap_offset * SECTOR, u64::from(used) * cluster_size)?;

    let mut fat = vec![0xFFFF_FFF8u32, FAT_END];
    for len in [bitmap_clusters, upcase_clusters, 1] {
        let first = fat.len() as u32;
        fat.extend((1..len).map(|i| first + i));
        fat.push(FAT_END);
    }
    let fat_bytes: Vec<u8> = fat.iter().flat_map(|e| e.to_le_bytes()).collect();
    write_at(io, fat_offset * SECTOR, &fat_bytes)?;

    let cluster_offset =
        |cluster: u32| heap_offset * SECTOR + u64::from(cluster - 2) * cluster_size;
    let mut bitmap = vec![0u8; (used as usize).div_ceil(8)];
    for i in 0..used as usize {
        bitmap[i / 8] |= 1 << (i % 8);
    }
    write_at(io, cluster_offset(2), &bitmap)?;
    write_at(io, cluster_offset(upcase_first), UPCASE_TABLE)?;

    let mut root = [0u8; ENTRY * 3];
    root[0] = 0x83;
    root[1] = label.len() as u8;
    for (i, unit) in label.iter().enumerate() {
        root[2 + i * 2..4 + i * 2].copy_from_slice(&unit.to_le_bytes());
    }
    root[32] = TYPE_BITMAP;
    root[52..56].copy_from_slice(&2u32.to_le_bytes());
    root[56..64].copy_from_slice(&bitmap_len.to_le_bytes());
    root[64] = 0x82;
    root[68..72].copy_from_slice(&UPCASE_CHECKSUM.to_le_bytes());
    root[84..88].copy_from_slice(&upcase_first.to_le_bytes());
    root[88..96].copy_from_slice(&(UPCASE_TABLE.len() as u64).to_le_bytes());
    write_at(io, cluster_offset(root_first), &root)?;

    let mut serial = [0u8; 4];
    getrandom::fill(&mut serial).map_err(|e| anyhow!("read random bytes: {e}"))?;

    let mut region = vec![0u8; 12 * SECTOR as usize];
    region[0..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
    region[3..11].copy_from_slice(b"EXFAT   ");
    region[64..72].copy_from_slice(&partition_lba.to_le_bytes());
    region[72..80].copy_from_slice(&sectors.to_le_bytes());
    region[80..84].copy_from_slice(&(fat_offset as u32).to_le_bytes());
    region[84..88].copy_from_slice(&(fat_sectors as u32).to_le_bytes());
    region[88..92].copy_from_slice(&(heap_offset as u32).to_le_bytes());
    region[92..96].copy_from_slice(&cluster_count.to_le_bytes());
    region[96..100].copy_from_slice(&root_first.to_le_bytes());
    region[100..104].copy_from_slice(&serial);
    region[104..106].copy_from_slice(&0x0100u16.to_le_bytes());
    region[108] = SECTOR.trailing_zeros() as u8;
    region[109] = cluster_shift as u8;
    region[110] = 1;
    region[111] = 0x80;
    region[112] = 0xFF;
    region[120..510].fill(0xF4);
    for sector in 0..9 {
        let end = (sector + 1) * SECTOR as usize;
        region[end - 2..end].copy_from_slice(&[0x55, 0xAA]);
    }
    let checksum = boot_checksum(&region[..11 * SECTOR as usize]).to_le_bytes();
    for word in region[11 * SECTOR as usize..].as_chunks_mut::<4>().0 {
        word.copy_from_slice(&checksum);
    }
    write_at(io, 12 * SECTOR, &region)?;
    write_at(io, 0, &region)?;
    io.flush()?;
    Ok(())
}

fn write_at<T: Write + Seek>(io: &mut T, offset: u64, bytes: &[u8]) -> Result<()> {
    io.seek(SeekFrom::Start(offset))?;
    io.write_all(bytes)?;
    Ok(())
}

fn zero_range<T: Write + Seek>(io: &mut T, offset: u64, len: u64) -> Result<()> {
    io.seek(SeekFrom::Start(offset))?;
    std::io::copy(&mut std::io::repeat(0).take(len), io)?;
    Ok(())
}

impl<T: Read + Write + Seek> ExfatVolume<T> {
    /// Open a volume that occupies `volume_len` bytes of `io`.
    pub fn open(mut io: T, volume_len: u64) -> Result<Self> {
        let mut region = vec![0u8; 512];
        io.seek(SeekFrom::Start(0))?;
        io.read_exact(&mut region)?;
        ensure!(
            is_exfat(&region) && region[510..512] == [0x55, 0xAA],
            "not an exFAT volume"
        );
        let sector_shift = u32::from(region[108]);
        let cluster_shift = u32::from(region[109]);
        ensure!(
            (9..=12).contains(&sector_shift) && sector_shift + cluster_shift <= 25,
            "invalid exFAT sector or cluster size"
        );
        ensure!(region[105] == 1, "unsupported exFAT revision");
        ensure!(region[110] == 1, "TexFAT volumes are not supported");

        let mut boot = vec![0u8; 12 << sector_shift];
        io.seek(SeekFrom::Start(0))?;
        io.read_exact(&mut boot)?;
        ensure!(
            boot_checksum(&boot[..11 << sector_shift]) == u32_at(&boot, 11 << sector_shift),
            "the exFAT boot region is damaged"
        );
        if u16_at(&boot, 106) & VOLUME_DIRTY != 0 {
            bail!("the exFAT volume was not ejected cleanly. Check it for errors first");
        }

        let cluster_size = 1u64 << (sector_shift + cluster_shift);
        let fat_offset = u64::from(u32_at(&boot, 80)) << sector_shift;
        let fat_len = u64::from(u32_at(&boot, 84)) << sector_shift;
        let heap_offset = u64::from(u32_at(&boot, 88)) << sector_shift;
        let cluster_count = u32_at(&boot, 92);
        ensure!(
            cluster_count > 0
                && fat_len >= (u64::from(cluster_count) + 2) * 4
                && fat_offset >= 24 << sector_shift
                && fat_offset + fat_len <= heap_offset
                && heap_offset + u64::from(cluster_count) * cluster_size <= volume_len,
            "invalid exFAT layout"
        );

        let mut volume = Self {
            io,
            fat_offset,
            heap_offset,
            cluster_size,
            cluster_count,
            root: Vec::new(),
            bitmap: Vec::new(),
            bitmap_clusters: Vec::new(),
            timestamp: timestamp_now(),
        };
        volume.root = volume.fat_chain(u32_at(&boot, 96), MAX_DIR_BYTES)?;
        let root = volume.read_clusters(&volume.root.clone(), u64::MAX)?;
        let entry = root
            .as_chunks::<ENTRY>()
            .0
            .iter()
            .take_while(|e| e[0] != 0)
            .find(|e| e[0] == TYPE_BITMAP)
            .ok_or_else(|| anyhow!("the exFAT allocation bitmap is missing"))?;
        let bitmap_len = u64::from(cluster_count).div_ceil(8);
        ensure!(
            u64_at(entry, 24) >= bitmap_len,
            "the exFAT allocation bitmap is too short"
        );
        volume.bitmap_clusters = volume.fat_chain(u32_at(entry, 20), bitmap_len)?;
        volume.bitmap = volume.read_clusters(&volume.bitmap_clusters.clone(), bitmap_len)?;
        ensure!(
            volume.bitmap.len() as u64 == bitmap_len,
            "the exFAT allocation bitmap is truncated"
        );
        Ok(volume)
    }

    fn cluster_offset(&self, cluster: u32) -> Result<u64> {
        ensure!(
            cluster >= 2 && cluster - 2 < self.cluster_count,
            "exFAT cluster {cluster} is out of range"
        );
        Ok(self.heap_offset + u64::from(cluster - 2) * self.cluster_size)
    }

    /// Follow a FAT chain, up to the clusters that `max_len` bytes need.
    fn fat_chain(&mut self, first: u32, max_len: u64) -> Result<Vec<u32>> {
        let limit = max_len
            .div_ceil(self.cluster_size)
            .min(u64::from(self.cluster_count));
        let mut chain = Vec::new();
        let mut cluster = first;
        while cluster != FAT_END {
            self.cluster_offset(cluster)?;
            ensure!(cluster < FAT_BAD, "bad cluster in an exFAT chain");
            if chain.len() as u64 == limit {
                break;
            }
            chain.push(cluster);
            let mut next = [0u8; 4];
            self.io
                .seek(SeekFrom::Start(self.fat_offset + u64::from(cluster) * 4))?;
            self.io.read_exact(&mut next)?;
            cluster = u32::from_le_bytes(next);
        }
        Ok(chain)
    }

    fn write_fat_chain(&mut self, clusters: &[u32]) -> Result<()> {
        for (i, &cluster) in clusters.iter().enumerate() {
            let next = clusters.get(i + 1).copied().unwrap_or(FAT_END);
            write_at(
                &mut self.io,
                self.fat_offset + u64::from(cluster) * 4,
                &next.to_le_bytes(),
            )?;
        }
        Ok(())
    }

    fn read_clusters(&mut self, clusters: &[u32], max_len: u64) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        for &cluster in clusters {
            let n = self.cluster_size.min(max_len - out.len() as u64);
            let offset = self.cluster_offset(cluster)?;
            self.io.seek(SeekFrom::Start(offset))?;
            let start = out.len();
            out.resize(start + n as usize, 0);
            self.io.read_exact(&mut out[start..])?;
        }
        Ok(out)
    }

    fn write_clusters(&mut self, clusters: &[u32], bytes: &[u8]) -> Result<()> {
        for (&cluster, chunk) in clusters
            .iter()
            .zip(bytes.chunks(self.cluster_size as usize))
        {
            let offset = self.cluster_offset(cluster)?;
            write_at(&mut self.io, offset, chunk)?;
        }
        Ok(())
    }

    fn is_used(&self, cluster: u32) -> bool {
        let bit = (cluster - 2) as usize;
        self.bitmap[bit / 8] >> (bit % 8) & 1 == 1
    }

    /// Mark clusters as used or free and store the bitmap.
    fn mark(&mut self, clusters: &[u32], used: bool) -> Result<()> {
        for &cluster in clusters {
            self.cluster_offset(cluster)?;
            let bit = (cluster - 2) as usize;
            if used {
                self.bitmap[bit / 8] |= 1 << (bit % 8);
            } else {
                self.bitmap[bit / 8] &= !(1 << (bit % 8));
            }
        }
        let bitmap = std::mem::take(&mut self.bitmap);
        let stored = self.write_clusters(&self.bitmap_clusters.clone(), &bitmap);
        self.bitmap = bitmap;
        stored
    }

    /// Reserve space for `len` bytes, in one contiguous run when possible.
    fn allocate(&mut self, len: u64) -> Result<Vec<u32>> {
        let wanted = len.div_ceil(self.cluster_size) as usize;
        if wanted == 0 {
            return Ok(Vec::new());
        }
        let mut run: Vec<u32> = Vec::new();
        let mut scattered: Vec<u32> = Vec::new();
        for cluster in 2..self.cluster_count + 2 {
            if self.is_used(cluster) {
                run.clear();
                continue;
            }
            run.push(cluster);
            if scattered.len() < wanted {
                scattered.push(cluster);
            }
            if run.len() == wanted {
                break;
            }
        }
        let chosen = if run.len() == wanted { run } else { scattered };
        ensure!(
            chosen.len() == wanted,
            "the Ventoy partition does not have {len} bytes of free space"
        );
        self.mark(&chosen, true)?;
        self.write_fat_chain(&chosen)?;
        Ok(chosen)
    }

    fn set_bytes(&mut self, location: &SetLocation) -> Result<Vec<u8>> {
        let bytes = self.read_clusters(&location.dir_clusters, u64::MAX)?;
        let start = location.index * ENTRY;
        Ok(bytes[start..start + location.entries * ENTRY].to_vec())
    }

    fn store_set(&mut self, location: &SetLocation, set: &[u8]) -> Result<()> {
        let per_cluster = self.cluster_size as usize / ENTRY;
        for (i, entry) in set.as_chunks::<ENTRY>().0.iter().enumerate() {
            let at = location.index + i;
            let cluster = location.dir_clusters[at / per_cluster];
            let offset = self.cluster_offset(cluster)? + (at % per_cluster * ENTRY) as u64;
            write_at(&mut self.io, offset, entry)?;
        }
        Ok(())
    }

    fn find(&mut self, dir: &[u32], name: &str) -> Result<Option<Node>> {
        let bytes = self.read_clusters(dir, u64::MAX)?;
        let mut index = 0;
        while let Some(&[kind, secondary, ..]) = bytes.get(index * ENTRY..(index + 1) * ENTRY) {
            if kind == 0 {
                break;
            }
            let entries = usize::from(secondary) + 1;
            let set = bytes
                .get(index * ENTRY..(index + entries) * ENTRY)
                .filter(|set| kind == TYPE_FILE && entries >= 3 && set[ENTRY] == TYPE_STREAM);
            let Some(set) = set else {
                index += 1;
                continue;
            };
            if set_name(set).eq_ignore_ascii_case(name) {
                let location = SetLocation {
                    dir_clusters: dir.to_vec(),
                    index,
                    entries,
                };
                return self.load_node(location, set).map(Some);
            }
            index += entries;
        }
        Ok(None)
    }

    fn load_node(&mut self, location: SetLocation, set: &[u8]) -> Result<Node> {
        let first = u32_at(set, ENTRY + 20);
        let length = u64_at(set, ENTRY + 24);
        let count = length.div_ceil(self.cluster_size);
        ensure!(
            count <= u64::from(self.cluster_count),
            "invalid exFAT file size"
        );
        let clusters = if count == 0 {
            Vec::new()
        } else if set[ENTRY + 1] & FLAG_NO_FAT_CHAIN != 0 {
            let last = u64::from(first) + count - 1;
            ensure!(
                first >= 2 && last < u64::from(self.cluster_count) + 2,
                "invalid exFAT file extent"
            );
            (first..=last as u32).collect()
        } else {
            self.fat_chain(first, length)?
        };
        ensure!(
            clusters.len() as u64 == count,
            "truncated exFAT cluster chain"
        );
        Ok(Node {
            location,
            attributes: u16_at(set, 4),
            clusters,
            length,
            valid_length: u64_at(set, ENTRY + 8),
        })
    }

    /// Return the index of `count` consecutive unused entries, and extend the directory if needed.
    fn free_entries(&mut self, dir: &mut Directory, count: usize) -> Result<usize> {
        loop {
            let bytes = self.read_clusters(&dir.clusters, u64::MAX)?;
            let mut run = 0;
            let mut after_end = false;
            for (i, entry) in bytes.as_chunks::<ENTRY>().0.iter().enumerate() {
                after_end |= entry[0] == 0;
                run = if after_end || entry[0] & 0x80 == 0 {
                    run + 1
                } else {
                    0
                };
                if run == count {
                    return Ok(i + 1 - count);
                }
            }
            ensure!(
                bytes.len() as u64 + self.cluster_size <= MAX_DIR_BYTES,
                "the exFAT directory is full"
            );
            let added = self.allocate(self.cluster_size)?;
            self.write_clusters(&added, &vec![0u8; self.cluster_size as usize])?;
            dir.clusters.extend(added);
            self.write_fat_chain(&dir.clusters.clone())?;
            match &dir.location {
                Some(location) => {
                    let len = dir.clusters.len() as u64 * self.cluster_size;
                    self.point_set_at(&location.clone(), &dir.clusters.clone(), len)?;
                }
                None => self.root = dir.clusters.clone(),
            }
        }
    }

    /// Change the data that an existing entry set refers to.
    fn point_set_at(
        &mut self,
        location: &SetLocation,
        clusters: &[u32],
        length: u64,
    ) -> Result<()> {
        let mut set = self.set_bytes(location)?;
        set[12..16].copy_from_slice(&self.timestamp.to_le_bytes());
        set[21] = 0;
        set[23] = 0x80;
        fill_stream(&mut set[ENTRY..ENTRY * 2], clusters, length);
        set_entry_checksum(&mut set);
        self.store_set(location, &set)
    }

    fn add_entry(
        &mut self,
        dir: &mut Directory,
        name: &str,
        attributes: u16,
        clusters: &[u32],
        length: u64,
    ) -> Result<SetLocation> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let name_entries = units.len().div_ceil(15);
        let mut set = vec![0u8; ENTRY * (2 + name_entries)];
        set[0] = TYPE_FILE;
        set[1] = 1 + name_entries as u8;
        set[4..6].copy_from_slice(&attributes.to_le_bytes());
        for at in [8, 12, 16] {
            set[at..at + 4].copy_from_slice(&self.timestamp.to_le_bytes());
        }
        // UTC offset of zero, marked as valid.
        set[22..25].fill(0x80);
        set[32] = TYPE_STREAM;
        set[35] = units.len() as u8;
        let hash = sum16(
            units
                .iter()
                .flat_map(|&u| u16::from((u as u8).to_ascii_uppercase()).to_le_bytes()),
        );
        set[36..38].copy_from_slice(&hash.to_le_bytes());
        fill_stream(&mut set[ENTRY..ENTRY * 2], clusters, length);
        for (chunk, entry) in units
            .chunks(15)
            .zip(set[ENTRY * 2..].as_chunks_mut::<ENTRY>().0)
        {
            entry[0] = TYPE_NAME;
            for (i, unit) in chunk.iter().enumerate() {
                entry[2 + i * 2..4 + i * 2].copy_from_slice(&unit.to_le_bytes());
            }
        }
        set_entry_checksum(&mut set);

        let index = self.free_entries(dir, set.len() / ENTRY)?;
        let location = SetLocation {
            dir_clusters: dir.clusters.clone(),
            index,
            entries: set.len() / ENTRY,
        };
        self.store_set(&location, &set)?;
        Ok(location)
    }

    /// Open the parent directory of `path`. Returns `None` when it is missing and `create` is off.
    fn parent<'p>(&mut self, path: &'p str, create: bool) -> Result<Option<(Directory, &'p str)>> {
        let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let name = parts.pop().ok_or_else(|| anyhow!("empty exFAT path"))?;
        for part in parts.iter().chain([&name]) {
            let valid = |b: u8| (0x20..0x7F).contains(&b) && !b"\"*/:<>?\\|".contains(&b);
            ensure!(
                part.len() <= 255 && part.bytes().all(valid),
                "unsupported exFAT file name '{part}'"
            );
        }
        let mut dir = Directory {
            clusters: self.root.clone(),
            location: None,
        };
        for part in parts {
            dir = match self.find(&dir.clusters, part)? {
                Some(node) => {
                    ensure!(
                        node.attributes & ATTR_DIRECTORY != 0,
                        "/{part} on the Ventoy partition is not a directory"
                    );
                    Directory {
                        clusters: node.clusters,
                        location: Some(node.location),
                    }
                }
                None if !create => return Ok(None),
                None => {
                    let clusters = self.allocate(self.cluster_size)?;
                    self.write_clusters(&clusters, &vec![0u8; self.cluster_size as usize])?;
                    let location = self.add_entry(
                        &mut dir,
                        part,
                        ATTR_DIRECTORY,
                        &clusters,
                        self.cluster_size,
                    )?;
                    Directory {
                        clusters,
                        location: Some(location),
                    }
                }
            };
        }
        Ok(Some((dir, name)))
    }

    /// Read a file of at most `max_len` bytes. Returns `None` when it does not exist.
    pub fn read_file(&mut self, path: &str, max_len: u64) -> Result<Option<Vec<u8>>> {
        let Some((dir, name)) = self.parent(path, false)? else {
            return Ok(None);
        };
        let Some(node) = self.find(&dir.clusters, name)? else {
            return Ok(None);
        };
        ensure!(
            node.attributes & ATTR_DIRECTORY == 0,
            "{path} on the Ventoy partition is a directory"
        );
        ensure!(
            node.length <= max_len,
            "{path} on the Ventoy partition is larger than {max_len} bytes"
        );
        let mut bytes = self.read_clusters(&node.clusters, node.length)?;
        // Bytes after the valid length read as zero.
        let valid = node.valid_length.min(bytes.len() as u64) as usize;
        bytes[valid..].fill(0);
        Ok(Some(bytes))
    }

    /// Create or replace a file, and create its parent directories.
    ///
    /// The new data is stored before the directory entry changes, so an interrupted write keeps the
    /// old file.
    pub fn write_file(&mut self, path: &str, data: &[u8]) -> Result<()> {
        // Reject a bad path before anything changes.
        self.parent(path, false)?;
        self.set_dirty(true)?;
        let clusters = match self.allocate(data.len() as u64) {
            Ok(clusters) => clusters,
            Err(err) => {
                self.set_dirty(false)?;
                return Err(err);
            }
        };
        self.write_clusters(&clusters, data)?;
        self.io.flush()?;
        // An error from here on leaves the dirty flag set, so that the OS checks the volume.
        self.link_file(path, &clusters, data.len() as u64)
            .with_context(|| format!("write {path} on the Ventoy partition"))?;
        self.set_dirty(false)
    }

    /// Store the volume-dirty flag before or after a change. The boot checksum excludes it.
    fn set_dirty(&mut self, dirty: bool) -> Result<()> {
        self.io.flush()?;
        let flags = if dirty { VOLUME_DIRTY } else { 0 };
        write_at(&mut self.io, 106, &flags.to_le_bytes())?;
        // 0xFF means that the used-space percentage is unknown.
        write_at(&mut self.io, 112, &[0xFF])?;
        self.io.flush()?;
        Ok(())
    }

    fn link_file(&mut self, path: &str, clusters: &[u32], length: u64) -> Result<()> {
        let (mut dir, name) = self
            .parent(path, true)?
            .ok_or_else(|| anyhow!("cannot create the parent directory"))?;
        match self.find(&dir.clusters, name)? {
            Some(old) => {
                ensure!(
                    old.attributes & ATTR_DIRECTORY == 0,
                    "the path is a directory"
                );
                self.point_set_at(&old.location, clusters, length)?;
                self.mark(&old.clusters, false)?;
            }
            None => {
                self.add_entry(&mut dir, name, ATTR_ARCHIVE, clusters, length)?;
            }
        }
        self.io.flush()?;
        Ok(())
    }
}

fn set_name(set: &[u8]) -> String {
    let len = usize::from(set[35]);
    let units: Vec<u16> = set[ENTRY * 2..]
        .as_chunks::<ENTRY>()
        .0
        .iter()
        .filter(|e| e[0] == TYPE_NAME)
        .flat_map(|e| {
            e[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|u| u16::from_le_bytes(*u))
        })
        .take(len)
        .collect();
    String::from_utf16_lossy(&units)
}

fn fill_stream(stream: &mut [u8], clusters: &[u32], length: u64) {
    stream[1] = if clusters.is_empty() {
        0
    } else {
        FLAG_ALLOCATED
    };
    stream[8..16].copy_from_slice(&length.to_le_bytes());
    stream[20..24].copy_from_slice(&clusters.first().copied().unwrap_or(0).to_le_bytes());
    stream[24..32].copy_from_slice(&length.to_le_bytes());
}

fn timestamp_now() -> u32 {
    let (date, time) = crate::gpt_fat::utc_now();
    u32::from(date.year - 1980) << 25
        | u32::from(date.month) << 21
        | u32::from(date.day) << 16
        | u32::from(time.hour) << 11
        | u32::from(time.min) << 5
        | u32::from(time.sec / 2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use tempfile::NamedTempFile;

    /// In-memory disk that stores only the pages that were written. NTFS allocates large image
    /// files in full, so a real file would need the whole 40 GiB on Windows.
    #[derive(Default)]
    struct SparseDisk {
        pages: std::collections::BTreeMap<u64, Vec<u8>>,
        pos: u64,
    }

    const PAGE: u64 = 4096;

    impl SparseDisk {
        fn span(&self, len: usize) -> (u64, std::ops::Range<usize>) {
            let start = (self.pos % PAGE) as usize;
            (self.pos / PAGE, start..(start + len).min(PAGE as usize))
        }
    }

    impl Read for SparseDisk {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let (page, span) = self.span(buf.len());
            let n = span.len();
            match self.pages.get(&page) {
                Some(data) => buf[..n].copy_from_slice(&data[span]),
                None => buf[..n].fill(0),
            }
            self.pos += n as u64;
            Ok(n)
        }
    }

    impl Write for SparseDisk {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let (page, span) = self.span(buf.len());
            let n = span.len();
            let data = self
                .pages
                .entry(page)
                .or_insert_with(|| vec![0; PAGE as usize]);
            data[span].copy_from_slice(&buf[..n]);
            self.pos += n as u64;
            Ok(n)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Seek for SparseDisk {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            let SeekFrom::Start(offset) = pos else {
                return Err(std::io::ErrorKind::Unsupported.into());
            };
            self.pos = offset;
            Ok(offset)
        }
    }

    fn image(len: u64) -> NamedTempFile {
        let file = NamedTempFile::new().unwrap();
        file.as_file().set_len(len).unwrap();
        file
    }

    fn formatted(len: u64) -> (NamedTempFile, ExfatVolume<File>) {
        let mut img = image(len);
        format(img.as_file_mut(), len, 2048, "Ventoy").unwrap();
        let volume = ExfatVolume::open(img.reopen().unwrap(), len).unwrap();
        (img, volume)
    }

    #[test]
    fn embedded_upcase_table_matches_the_specification() {
        let sum = UPCASE_TABLE.iter().fold(0u32, |sum, &b| {
            sum.rotate_right(1).wrapping_add(u32::from(b))
        });
        assert_eq!(sum, UPCASE_CHECKSUM);
    }

    #[test]
    fn files_are_created_replaced_and_read_back() {
        let len = 64 << 20;
        let (img, mut volume) = formatted(len);
        let large: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
        volume.write_file("ventoy/ventoy.json", b"{}").unwrap();
        volume.write_file("burnstick.efi", &large).unwrap();
        volume.write_file("empty", b"").unwrap();
        let used = |v: &ExfatVolume<File>| v.bitmap.iter().map(|b| b.count_ones()).sum::<u32>();
        let before = used(&volume);
        volume.write_file("BURNSTICK.EFI", &large[..100]).unwrap();
        assert_eq!(used(&volume), before - 6, "old clusters are freed");

        let mut volume = ExfatVolume::open(img.reopen().unwrap(), len).unwrap();
        assert_eq!(
            volume.read_file("/burnstick.efi", 1024).unwrap().unwrap(),
            &large[..100]
        );
        assert_eq!(
            volume.read_file("Ventoy/VENTOY.json", 1024).unwrap(),
            Some(b"{}".to_vec())
        );
        assert_eq!(volume.read_file("empty", 1).unwrap(), Some(Vec::new()));
        assert_eq!(volume.read_file("missing/file", 1).unwrap(), None);
        assert!(volume.read_file("burnstick.efi", 10).is_err());
        assert!(volume.write_file("bad:name", b"x").is_err());
    }

    #[test]
    fn holds_a_windows_iso_larger_than_4_gib() {
        let len = 40 << 30;
        let iso = 5 << 30;
        let mut disk = SparseDisk::default();
        format(&mut disk, len, 2048, "Ventoy").unwrap();
        let mut volume = ExfatVolume::open(disk, len).unwrap();
        assert_eq!(volume.cluster_size, 128 * 1024);
        // Only the metadata of the file is written.
        let clusters = volume.allocate(iso).unwrap();
        volume.link_file("windows.iso", &clusters, iso).unwrap();
        let node = volume
            .find(&volume.root.clone(), "windows.iso")
            .unwrap()
            .unwrap();
        assert_eq!(node.length, iso);
        assert_eq!(node.clusters, clusters);
    }

    #[test]
    fn full_directories_grow() {
        let len = 256 << 20;
        let (img, mut volume) = formatted(len);
        // Three entries per file and 1024 entries per cluster.
        for dir in ["", "ventoy/"] {
            for i in 0..400 {
                volume
                    .write_file(&format!("{dir}file{i}"), &[i as u8])
                    .unwrap();
            }
        }
        let mut volume = ExfatVolume::open(img.reopen().unwrap(), len).unwrap();
        assert_eq!(volume.root.len(), 2);
        for i in 0..400 {
            assert_eq!(
                volume.read_file(&format!("ventoy/file{i}"), 1).unwrap(),
                Some(vec![i as u8])
            );
        }
    }

    #[test]
    fn dirty_full_or_damaged_volumes_are_refused() {
        let len = 8 << 20;
        let (img, mut volume) = formatted(len);
        assert!(volume.write_file("big", &vec![0; 9 << 20]).is_err());
        let mut file = img.reopen().unwrap();
        write_at(&mut file, 106, &[0x02]).unwrap();
        let err = ExfatVolume::open(file, len).err().unwrap();
        assert!(err.to_string().contains("not ejected cleanly"));
        let mut file = img.reopen().unwrap();
        write_at(&mut file, 106, &[0]).unwrap();
        write_at(&mut file, 92, &[0xFF; 4]).unwrap();
        assert!(ExfatVolume::open(file, len).is_err());
    }
}
