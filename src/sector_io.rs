//! Sector-aligned read-modify-write cache for raw disks.
//!
//! Windows `PhysicalDrive` and macOS `rdisk` handles reject I/O that is not aligned to a sector.
//! FAT and exFAT code reads and writes single bytes, so it must go through [`SectorIo`]. The cache
//! also records a SHA-256 digest of every block it writes, so that [`SectorIo::finish`] can prove
//! that the medium holds the data that Burnstick sent.

use crate::gpt_fat::{sync_file_or_device, SECTOR_SIZE};
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

/// Cache block size. Every transfer starts on a multiple of this size.
const BLOCK: u64 = 64 * 1024;
/// Cached blocks (4 MiB), enough to hold the FAT and directory blocks that a copy alternates between.
const MAX_BLOCKS: usize = 64;

/// Storage below the cache.
pub trait RawBlock: Read + Write + Seek {
    /// Flush written data to the medium.
    fn sync_storage(&mut self) -> io::Result<()> {
        self.flush()
    }

    /// Discard cached reads so that the next read comes from the medium.
    fn drop_read_cache(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl RawBlock for File {
    fn sync_storage(&mut self) -> io::Result<()> {
        sync_file_or_device(self)
    }

    fn drop_read_cache(&mut self) -> io::Result<()> {
        crate::target::drop_os_cache(self)
    }
}

struct Block {
    index: u64,
    data: Vec<u8>,
    dirty: bool,
    last_used: u64,
}

/// Seekable device view that sends only sector-aligned transfers to `T`.
pub struct SectorIo<T: RawBlock> {
    inner: T,
    len: u64,
    pos: u64,
    blocks: Vec<Block>,
    clock: u64,
    written: BTreeMap<u64, [u8; 32]>,
}

impl SectorIo<File> {
    /// Wrap an open image file or raw disk.
    pub fn from_file(file: File) -> Result<Self> {
        let len = crate::target::file_or_device_len(&file)?;
        Ok(Self::new(file, len))
    }
}

impl<T: RawBlock> SectorIo<T> {
    /// Wrap storage that holds `len` bytes.
    pub fn new(inner: T, len: u64) -> Self {
        Self {
            inner,
            len,
            pos: 0,
            blocks: Vec::new(),
            clock: 0,
            written: BTreeMap::new(),
        }
    }

    /// Total size in bytes.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Borrow the storage below the cache.
    pub fn inner(&self) -> &T {
        &self.inner
    }

    fn block_len(&self, index: u64) -> usize {
        (self.len - index * BLOCK).min(BLOCK) as usize
    }

    fn write_block(
        inner: &mut T,
        written: &mut BTreeMap<u64, [u8; 32]>,
        block: &mut Block,
    ) -> io::Result<()> {
        inner.seek(SeekFrom::Start(block.index * BLOCK))?;
        inner.write_all(&block.data)?;
        written.insert(block.index, Sha256::digest(&block.data).into());
        block.dirty = false;
        Ok(())
    }

    /// Return the position in `blocks` of the cached block `index`, reading it when needed.
    fn load(&mut self, index: u64) -> io::Result<usize> {
        self.clock += 1;
        if let Some(slot) = self.blocks.iter().position(|b| b.index == index) {
            self.blocks[slot].last_used = self.clock;
            return Ok(slot);
        }
        if self.blocks.len() >= MAX_BLOCKS {
            let oldest = (0..self.blocks.len())
                .min_by_key(|&i| self.blocks[i].last_used)
                .unwrap_or(0);
            if self.blocks[oldest].dirty {
                Self::write_block(&mut self.inner, &mut self.written, &mut self.blocks[oldest])?;
            }
            self.blocks.swap_remove(oldest);
        }
        let mut data = vec![0u8; self.block_len(index)];
        self.inner.seek(SeekFrom::Start(index * BLOCK))?;
        self.inner.read_exact(&mut data)?;
        self.blocks.push(Block {
            index,
            data,
            dirty: false,
            last_used: self.clock,
        });
        Ok(self.blocks.len() - 1)
    }

    /// Flush and sync all writes, then read every written block back from the medium and compare
    /// its SHA-256 digest with the data that was sent.
    pub fn finish(&mut self) -> Result<()> {
        self.flush().context("write remaining blocks")?;
        self.inner.sync_storage().context("sync target device")?;
        self.blocks.clear();
        self.inner
            .drop_read_cache()
            .context("drop cached device data before verification")?;

        let mut buf = vec![0u8; BLOCK as usize];
        for (&index, expected) in &self.written {
            let offset = index * BLOCK;
            let len = (self.len - offset).min(BLOCK) as usize;
            self.inner.seek(SeekFrom::Start(offset))?;
            self.inner
                .read_exact(&mut buf[..len])
                .with_context(|| format!("read back data at byte offset {offset}"))?;
            if <[u8; 32]>::from(Sha256::digest(&buf[..len])) != *expected {
                bail!(
                    "SHA-256 read-back verification failed at byte offset {offset} (LBA {}). The drive is faulty or reports a false capacity.",
                    offset / SECTOR_SIZE
                );
            }
        }
        self.written.clear();
        Ok(())
    }
}

impl<T: RawBlock> Drop for SectorIo<T> {
    /// Store pending writes when an operation stops early, so that filesystems stay consistent.
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

impl<T: RawBlock> Read for SectorIo<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let within = (self.pos % BLOCK) as usize;
        let slot = self.load(self.pos / BLOCK)?;
        let data = &self.blocks[slot].data[within..];
        let n = data.len().min(buf.len());
        buf[..n].copy_from_slice(&data[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl<T: RawBlock> Write for SectorIo<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.pos >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let index = self.pos / BLOCK;
        let within = (self.pos % BLOCK) as usize;
        let block_len = self.block_len(index);

        if within == 0 && buf.len() >= block_len {
            // Whole blocks need no read. Send the longest run in one transfer.
            let mut end = index;
            let mut n = 0usize;
            while end * BLOCK < self.len && buf.len() - n >= self.block_len(end) {
                let len = self.block_len(end);
                self.written
                    .insert(end, Sha256::digest(&buf[n..n + len]).into());
                n += len;
                end += 1;
            }
            self.blocks.retain(|b| b.index < index || b.index >= end);
            self.inner.seek(SeekFrom::Start(self.pos))?;
            self.inner.write_all(&buf[..n])?;
            self.pos += n as u64;
            return Ok(n);
        }

        let slot = self.load(index)?;
        let n = (block_len - within).min(buf.len());
        self.blocks[slot].data[within..within + n].copy_from_slice(&buf[..n]);
        self.blocks[slot].dirty = true;
        self.pos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.blocks.sort_unstable_by_key(|b| b.index);
        for block in self.blocks.iter_mut().filter(|b| b.dirty) {
            Self::write_block(&mut self.inner, &mut self.written, block)?;
        }
        self.inner.flush()
    }
}

impl<T: RawBlock> Seek for SectorIo<T> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(off) => self.len.checked_add_signed(off),
            SeekFrom::Current(off) => self.pos.checked_add_signed(off),
        };
        self.pos = target
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek out of range"))?;
        Ok(self.pos)
    }
}

#[cfg(test)]
pub(crate) mod test_device {
    use super::*;

    /// In-memory disk that rejects unaligned I/O, like a Windows `PhysicalDrive` handle, and can
    /// corrupt one byte on its way to the medium.
    pub(crate) struct StrictDevice {
        pub(crate) data: Vec<u8>,
        pos: u64,
        pub(crate) corrupt_at: Option<u64>,
    }

    impl StrictDevice {
        pub(crate) fn new(len: u64) -> Self {
            Self {
                data: vec![0; len as usize],
                pos: 0,
                corrupt_at: None,
            }
        }

        fn check(&self, len: usize) -> io::Result<usize> {
            if !self.pos.is_multiple_of(SECTOR_SIZE) || !(len as u64).is_multiple_of(SECTOR_SIZE) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unaligned I/O: offset {}, length {len}", self.pos),
                ));
            }
            Ok(len.min(self.data.len().saturating_sub(self.pos as usize)))
        }
    }

    impl Read for StrictDevice {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.check(buf.len())?;
            let at = self.pos as usize;
            buf[..n].copy_from_slice(&self.data[at..at + n]);
            self.pos += n as u64;
            Ok(n)
        }
    }

    impl Write for StrictDevice {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let n = self.check(buf.len())?;
            let at = self.pos as usize;
            self.data[at..at + n].copy_from_slice(&buf[..n]);
            if let Some(bad) = self.corrupt_at.map(|b| b as usize) {
                if (at..at + n).contains(&bad) {
                    self.data[bad] ^= 0x01;
                }
            }
            self.pos += n as u64;
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Seek for StrictDevice {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            let SeekFrom::Start(n) = pos else {
                return Err(io::ErrorKind::Unsupported.into());
            };
            self.pos = n;
            Ok(n)
        }
    }

    impl RawBlock for StrictDevice {}
}

#[cfg(test)]
mod tests {
    use super::test_device::StrictDevice;
    use super::*;

    #[test]
    fn unaligned_access_reaches_the_device_aligned() {
        // The last block is shorter than the cache block size.
        let len = 5 * BLOCK + 3 * SECTOR_SIZE;
        assert!(StrictDevice::new(len).write(&[1, 2, 3]).is_err());

        let mut io = SectorIo::new(StrictDevice::new(len), len);
        let mut model = vec![0u8; len as usize];
        for (offset, size) in [
            (1u64, 3usize),
            (511, 2),
            (BLOCK - 7, 20),
            (BLOCK + 100, 3 * BLOCK as usize),
            (2 * BLOCK, BLOCK as usize),
            (len - 5, 5),
        ] {
            let bytes: Vec<u8> = (0..size).map(|i| (i as u64 + offset) as u8 | 1).collect();
            io.seek(SeekFrom::Start(offset)).unwrap();
            io.write_all(&bytes).unwrap();
            model[offset as usize..offset as usize + size].copy_from_slice(&bytes);
        }
        let mut readback = vec![0u8; len as usize];
        io.seek(SeekFrom::Start(0)).unwrap();
        io.read_exact(&mut readback).unwrap();
        assert!(readback == model);
        io.finish().unwrap();
        assert!(io.inner().data == model);
    }

    #[test]
    fn writes_past_the_end_fail() {
        let mut io = SectorIo::new(StrictDevice::new(1024), 1024);
        io.seek(SeekFrom::Start(1020)).unwrap();
        assert!(io.write_all(&[7; 8]).is_err());
    }

    #[test]
    fn eviction_keeps_dirty_blocks() {
        let len = (MAX_BLOCKS as u64 + 10) * BLOCK;
        let mut io = SectorIo::new(StrictDevice::new(len), len);
        for index in 0..MAX_BLOCKS as u64 + 10 {
            io.seek(SeekFrom::Start(index * BLOCK + 9)).unwrap();
            io.write_all(&[index as u8 + 1]).unwrap();
        }
        io.finish().unwrap();
        for index in 0..MAX_BLOCKS + 10 {
            assert_eq!(io.inner().data[index * BLOCK as usize + 9], index as u8 + 1);
        }
    }

    #[test]
    fn read_back_detects_one_corrupt_byte() {
        let len = 4 * BLOCK;
        let mut device = StrictDevice::new(len);
        device.corrupt_at = Some(BLOCK + 12_345);
        let mut io = SectorIo::new(device, len);
        io.write_all(&vec![0x5A; len as usize]).unwrap();
        let err = io.finish().unwrap_err().to_string();
        assert!(err.contains("verification failed"), "unexpected: {err}");
    }
}
