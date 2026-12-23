//! Safe access to the disk or image file that Burnstick writes to.
//!
//! The caller identifies the target with [`probe`], asks the user, finishes all downloads and only
//! then calls [`open`]. `open` unmounts the disk, takes one exclusive handle, and checks on that
//! handle that the disk is still the one the user confirmed. All writes use the same handle.

use crate::sector_io::{RawBlock, SectorIo};
use anyhow::{bail, Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// What a target path points to. Two equal values mean the same disk, plugged in once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceIdentity {
    /// `true` for a disk, `false` for a regular image file.
    pub is_disk: bool,
    pub size_bytes: u64,
    /// The disk is removable or attached over USB.
    pub removable: bool,
    pub model: String,
    pub serial: String,
    /// Identifier of this attachment, which changes when the disk is unplugged (where the OS has one).
    pub attachment: String,
    pub sector_size: u64,
}

impl DeviceIdentity {
    fn image_file(size_bytes: u64) -> Self {
        Self {
            is_disk: false,
            size_bytes,
            removable: false,
            model: String::new(),
            serial: String::new(),
            attachment: String::new(),
            sector_size: crate::gpt_fat::SECTOR_SIZE,
        }
    }

    /// One-line description for confirmation prompts.
    pub fn describe(&self) -> String {
        let gib = self.size_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        if !self.is_disk {
            return format!("image file, {gib:.1} GiB");
        }
        let mut text = if self.model.is_empty() {
            "unknown model".to_string()
        } else {
            self.model.clone()
        };
        if !self.serial.is_empty() {
            text.push_str(&format!(", S/N {}", self.serial));
        }
        format!("{text}, {gib:.1} GiB")
    }
}

/// Exclusively opened target.
pub struct TargetDevice {
    file: File,
    is_disk: bool,
    path: PathBuf,
    /// macOS raw node used to read back data without the buffer cache.
    reader: Option<File>,
    /// Windows volume handles that stay locked while the disk is written.
    #[cfg(windows)]
    _locked_volumes: Vec<File>,
}

/// Return `true` when `path` names a device node, even if it does not exist.
fn is_device_path(path: &Path) -> bool {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        raw.starts_with(r"\\.\") || raw.starts_with(r"\\?\GLOBALROOT")
    }
    #[cfg(not(windows))]
    {
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let resolved = match (absolute.parent(), absolute.file_name()) {
            (Some(parent), Some(name)) => fs::canonicalize(parent)
                .map(|p| p.join(name))
                .unwrap_or(absolute),
            _ => absolute,
        };
        let mut parts = resolved.components();
        parts.next() == Some(std::path::Component::RootDir)
            && parts.next() == Some(std::path::Component::Normal("dev".as_ref()))
    }
}

/// Identify the target without writing to it. Returns `None` when `path` does not exist and is a
/// valid place for a new image file.
pub fn probe(path: &Path) -> Result<Option<DeviceIdentity>> {
    #[cfg(windows)]
    if is_device_path(path) {
        let file = File::open(path)
            .with_context(|| format!("open {} (run as Administrator)", path.display()))?;
        return imp::identity(&file, path).map(Some);
    }
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if is_device_path(path) {
                bail!("device {} does not exist", path.display());
            }
            return Ok(None);
        }
        Err(err) => return Err(err).with_context(|| format!("inspect {}", path.display())),
    };
    if meta.is_file() && !is_device_path(path) {
        return Ok(Some(DeviceIdentity::image_file(meta.len())));
    }
    #[cfg(unix)]
    if is_disk_node(&meta) {
        return imp::identity(&meta, path).map(Some);
    }
    bail!("{} is not a disk or an image file", path.display())
}

#[cfg(unix)]
fn is_disk_node(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::FileTypeExt;
    let kind = meta.file_type();
    kind.is_block_device() || (cfg!(target_os = "macos") && kind.is_char_device())
}

/// Refuse a target that is not the disk the user confirmed.
fn ensure_unchanged(
    path: &Path,
    confirmed: &DeviceIdentity,
    current: &DeviceIdentity,
    allow_non_removable: bool,
) -> Result<()> {
    if confirmed != current {
        bail!(
            "{} changed after it was checked: expected {}, found {}. Nothing was written.",
            path.display(),
            confirmed.describe(),
            current.describe()
        );
    }
    if !current.is_disk {
        return Ok(());
    }
    if !current.removable && !allow_non_removable {
        bail!(
            "refusing to write to {}: the disk is not removable. Pass --allow-non-removable to override.",
            path.display()
        );
    }
    if current.size_bytes == 0 {
        bail!("{} has no medium", path.display());
    }
    if current.sector_size != crate::gpt_fat::SECTOR_SIZE {
        bail!(
            "{} uses {}-byte sectors. Burnstick images need a disk with 512-byte logical sectors.",
            path.display(),
            current.sector_size
        );
    }
    Ok(())
}

/// Unmount the target, open it once for exclusive use, and verify it on the open handle.
///
/// `confirmed` is the value that [`probe`] returned before the user confirmed the operation. An image
/// file that is shorter than `min_image_len` grows to that size.
pub fn open(
    path: &Path,
    confirmed: &DeviceIdentity,
    allow_non_removable: bool,
    min_image_len: u64,
) -> Result<SectorIo<TargetDevice>> {
    if !confirmed.is_disk {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("open target image {}", path.display()))?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            bail!("{} is no longer an image file", path.display());
        }
        let current = DeviceIdentity::image_file(meta.len());
        ensure_unchanged(path, confirmed, &current, allow_non_removable)?;
        let len = meta.len().max(min_image_len);
        if len != meta.len() {
            file.set_len(len)?;
        }
        return Ok(image_target(file, path, len));
    }

    let mut device = imp::open_disk(path)?;
    let current = device.current_identity()?;
    ensure_unchanged(path, confirmed, &current, allow_non_removable)?;
    device.seek(SeekFrom::Start(0))?;
    Ok(SectorIo::new(device, current.size_bytes))
}

/// Create a new image file. Never replaces an existing path.
pub fn create_image(path: &Path, size_bytes: u64) -> Result<SectorIo<TargetDevice>> {
    if is_device_path(path) {
        bail!("device {} does not exist", path.display());
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("create image file {}", path.display()))?;
    file.set_len(size_bytes)?;
    Ok(image_target(file, path, size_bytes))
}

fn image_target(file: File, path: &Path, len: u64) -> SectorIo<TargetDevice> {
    SectorIo::new(
        TargetDevice {
            file,
            is_disk: false,
            path: path.to_path_buf(),
            reader: None,
            #[cfg(windows)]
            _locked_volumes: Vec::new(),
        },
        len,
    )
}

impl TargetDevice {
    pub fn is_disk(&self) -> bool {
        self.is_disk
    }

    fn current_identity(&self) -> Result<DeviceIdentity> {
        #[cfg(unix)]
        {
            let meta = self.file.metadata()?;
            if !is_disk_node(&meta) {
                bail!("{} is no longer a disk", self.path.display());
            }
            let identity = imp::identity(&meta, &self.path)?;
            let handle_size = file_or_device_len(&self.file)?;
            if handle_size != identity.size_bytes {
                bail!("{} changed size while it was opened", self.path.display());
            }
            Ok(identity)
        }
        #[cfg(not(unix))]
        {
            imp::identity(&self.file, &self.path)
        }
    }

    /// Ask the OS to read the new partition table. The data is already on the disk, so a failure is
    /// only a warning.
    pub fn reload_partitions(&self) {
        if !self.is_disk {
            return;
        }
        if let Err(err) = imp::reload_partitions(&self.file) {
            eprintln!(
                "Warning: the OS did not reload the partition table of {} ({err}). Unplug the drive and plug it in again.",
                self.path.display()
            );
        }
    }
}

impl Read for TargetDevice {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match &mut self.reader {
            Some(reader) => reader.read(buf),
            None => self.file.read(buf),
        }
    }
}

impl Write for TargetDevice {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Seek for TargetDevice {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        if let Some(reader) = &mut self.reader {
            reader.seek(pos)?;
        }
        self.file.seek(pos)
    }
}

impl RawBlock for TargetDevice {
    fn sync_storage(&mut self) -> io::Result<()> {
        crate::gpt_fat::sync_file_or_device(&self.file)
    }

    fn drop_read_cache(&mut self) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        if self.is_disk && self.reader.is_none() {
            // The /dev/rdiskN node of the open disk bypasses the buffer cache.
            let raw = self
                .path
                .to_string_lossy()
                .replacen("/dev/disk", "/dev/rdisk", 1);
            self.reader = File::open(raw).ok();
        }
        drop_os_cache(&mut self.file)
    }
}

/// Discard cached pages so that the next read comes from the medium.
pub(crate) fn drop_os_cache(file: &mut File) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::FileTypeExt;
        // SAFETY: the descriptor is open. Both calls only advise the kernel.
        unsafe {
            libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
            if file.metadata()?.file_type().is_block_device() {
                const BLKFLSBUF: u32 = 0x1261;
                libc::ioctl(file.as_raw_fd(), BLKFLSBUF as _, 0);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor is open and F_NOCACHE takes an int argument.
        unsafe {
            libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1);
        }
    }
    // Raw disk handles are not cached on Windows.
    let _ = file;
    Ok(())
}

/// Return the byte length of an open image file or disk.
pub(crate) fn file_or_device_len(file: &File) -> Result<u64> {
    if let Ok(meta) = file.metadata() {
        if meta.is_file() && meta.len() > 0 {
            return Ok(meta.len());
        }
    }
    imp::disk_len(file).context("read the size of the target device")
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::process::Command;
    use std::time::Duration;

    /// Mount points that prove that a disk belongs to the running system.
    const SYSTEM_MOUNTS: &[&str] = &["/", "/boot", "/efi", "/etc", "/home", "/usr", "/var"];

    fn read_trimmed(path: &Path) -> String {
        fs::read_to_string(path)
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }

    fn device_number(meta: &fs::Metadata) -> String {
        let dev = meta.rdev();
        format!("{}:{}", libc::major(dev), libc::minor(dev))
    }

    pub(super) fn identity(meta: &fs::Metadata, path: &Path) -> Result<DeviceIdentity> {
        identity_from_sysfs(Path::new("/sys"), &device_number(meta))
            .with_context(|| format!("identify {}", path.display()))
    }

    pub(super) fn identity_from_sysfs(sys: &Path, number: &str) -> Result<DeviceIdentity> {
        let node = fs::canonicalize(sys.join("dev/block").join(number))
            .context("the kernel does not list this block device")?;
        let disk = if node.join("partition").exists() {
            node.parent().unwrap_or(&node).to_path_buf()
        } else {
            node.clone()
        };
        let usb = disk
            .ancestors()
            .find(|dir| dir.join("idVendor").exists())
            .map(Path::to_path_buf);
        let serial = [
            disk.join("device/serial"),
            disk.join("device/wwid"),
            disk.join("wwid"),
        ]
        .iter()
        .map(|p| read_trimmed(p))
        .chain(usb.iter().map(|dir| read_trimmed(&dir.join("serial"))))
        .find(|s| !s.is_empty())
        .unwrap_or_default();
        let model = [
            read_trimmed(&disk.join("device/vendor")),
            read_trimmed(&disk.join("device/model")),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
        let sectors: u64 = read_trimmed(&node.join("size"))
            .parse()
            .context("read the disk size")?;
        Ok(DeviceIdentity {
            is_disk: true,
            size_bytes: sectors.saturating_mul(512),
            removable: read_trimmed(&disk.join("removable")) == "1"
                || crate::devices::is_usb_sysfs_path(&disk),
            model: crate::logs::sanitize_terminal(&model),
            serial: crate::logs::sanitize_terminal(&serial),
            attachment: format!("{} {}", node.display(), read_trimmed(&disk.join("diskseq"))),
            sector_size: read_trimmed(&disk.join("queue/logical_block_size"))
                .parse()
                .unwrap_or(512),
        })
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(super) struct Mount {
        pub(super) number: String,
        pub(super) source: String,
        pub(super) point: PathBuf,
    }

    fn unescape(field: &str) -> PathBuf {
        let bytes = field.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            let octal = (bytes[i] == b'\\')
                .then(|| field.get(i + 1..i + 4))
                .flatten()
                .and_then(|digits| u8::from_str_radix(digits, 8).ok());
            match octal {
                Some(byte) => {
                    out.push(byte);
                    i += 4;
                }
                None => {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
        }
        PathBuf::from(std::ffi::OsStr::from_bytes(&out))
    }

    pub(super) fn parse_mountinfo(text: &str) -> Vec<Mount> {
        text.lines()
            .filter_map(|line| {
                let (left, right) = line.split_once(" - ")?;
                let left: Vec<&str> = left.split(' ').collect();
                Some(Mount {
                    number: left.get(2)?.to_string(),
                    source: right.split(' ').nth(1)?.to_string(),
                    point: unescape(left.get(4)?),
                })
            })
            .collect()
    }

    /// Return the mounts of the disk and its partitions, newest first. Refuses a system disk.
    pub(super) fn mounts_to_release(
        mounts: Vec<Mount>,
        nodes: &[(String, String)],
    ) -> Result<Vec<Mount>> {
        let mut found: Vec<Mount> = mounts
            .into_iter()
            .filter(|m| {
                nodes
                    .iter()
                    .any(|(name, number)| m.number == *number || m.source == format!("/dev/{name}"))
            })
            .collect();
        if let Some(system) = found.iter().find(|m| {
            SYSTEM_MOUNTS
                .iter()
                .any(|s| m.point == Path::new(s) || (*s == "/boot" && m.point.starts_with(s)))
        }) {
            bail!(
                "refusing to write: the disk holds the mounted system path {}",
                system.point.display()
            );
        }
        found.reverse();
        Ok(found)
    }

    fn disk_nodes(number: &str) -> Result<Vec<(String, String)>> {
        let node = fs::canonicalize(Path::new("/sys/dev/block").join(number))?;
        let name = |p: &Path| {
            p.file_name()
                .map(|n| n.to_string_lossy().replace('!', "/"))
                .unwrap_or_default()
        };
        let mut nodes = vec![(name(&node), number.to_string())];
        for entry in fs::read_dir(&node)?.flatten() {
            let path = entry.path();
            if path.join("partition").exists() {
                nodes.push((name(&path), read_trimmed(&path.join("dev"))));
            }
        }
        Ok(nodes)
    }

    fn unmount_all(path: &Path) -> Result<()> {
        let nodes = disk_nodes(&device_number(&fs::metadata(path)?))
            .with_context(|| format!("list partitions of {}", path.display()))?;
        let info =
            fs::read_to_string("/proc/self/mountinfo").context("read mounted filesystems")?;
        for mount in mounts_to_release(parse_mountinfo(&info), &nodes)? {
            println!("Unmounting {}...", mount.point.display());
            let point = CString::new(mount.point.as_os_str().as_bytes())?;
            // SAFETY: `point` is a valid NUL-terminated path.
            if unsafe { libc::umount2(point.as_ptr(), 0) } == 0 {
                continue;
            }
            let err = io::Error::last_os_error();
            let released = err.raw_os_error() == Some(libc::EPERM)
                && Command::new("udisksctl")
                    .args(["unmount", "--no-user-interaction", "-b", &mount.source])
                    .status()
                    .is_ok_and(|s| s.success());
            if !released {
                bail!(
                    "cannot unmount {} ({err}). Close the programs that use it and try again.",
                    mount.point.display()
                );
            }
        }
        Ok(())
    }

    pub(super) fn open_disk(path: &Path) -> Result<TargetDevice> {
        unmount_all(path)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_EXCL)
            .open(path)
            .map_err(|err| {
                let hint = match err.raw_os_error() {
                    Some(libc::EBUSY) => {
                        " (the disk is still in use, for example by LVM, RAID, encryption or swap)"
                    }
                    Some(libc::EACCES | libc::EPERM) => " (run with sudo)",
                    _ => "",
                };
                anyhow::Error::new(err).context(format!(
                    "open {} for exclusive access{hint}",
                    path.display()
                ))
            })?;
        Ok(TargetDevice {
            file,
            is_disk: true,
            path: path.to_path_buf(),
            reader: None,
        })
    }

    pub(super) fn reload_partitions(file: &File) -> io::Result<()> {
        const BLKRRPART: u32 = 0x125F;
        for attempt in 0.. {
            // SAFETY: the descriptor is an open block device and BLKRRPART takes no argument.
            if unsafe { libc::ioctl(file.as_raw_fd(), BLKRRPART as _) } == 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            // udev opens new disks for a moment, so a busy disk is worth a retry.
            if err.raw_os_error() != Some(libc::EBUSY) || attempt == 15 {
                return Err(err);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        unreachable!("the loop returns")
    }

    pub(super) fn disk_len(file: &File) -> io::Result<u64> {
        let mut handle = file;
        let before = handle.stream_position()?;
        let end = handle.seek(SeekFrom::End(0))?;
        handle.seek(SeekFrom::Start(before))?;
        Ok(end)
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    use std::process::Command;

    fn block_node(path: &Path) -> String {
        path.to_string_lossy()
            .replacen("/dev/rdisk", "/dev/disk", 1)
    }

    pub(super) fn identity(meta: &fs::Metadata, path: &Path) -> Result<DeviceIdentity> {
        let node = block_node(path);
        // The path must still name the node that `meta` describes.
        if fs::metadata(path)?.rdev() != meta.rdev() {
            bail!("{} now names another disk", path.display());
        }
        let info = crate::devices::macos_disk_info(&node)
            .with_context(|| format!("identify {}", path.display()))?;
        Ok(DeviceIdentity {
            is_disk: true,
            size_bytes: info.size_bytes,
            removable: crate::devices::is_device_removable(path).unwrap_or(false),
            model: info.model,
            serial: String::new(),
            attachment: format!("{} {}", meta.rdev(), info.device_tree_path),
            sector_size: info.block_size,
        })
    }

    pub(super) fn open_disk(path: &Path) -> Result<TargetDevice> {
        let node = block_node(path);
        let out = Command::new("/usr/sbin/diskutil")
            .args(["unmountDisk", "force", &node])
            .output()
            .context("run diskutil unmountDisk")?;
        if !out.status.success() {
            bail!(
                "cannot unmount {node}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("open {} for writing", path.display()))?;
        Ok(TargetDevice {
            file,
            is_disk: true,
            path: path.to_path_buf(),
            reader: None,
        })
    }

    pub(super) fn reload_partitions(_file: &File) -> io::Result<()> {
        // macOS probes the disk again when the last writer closes it.
        Ok(())
    }

    pub(super) fn disk_len(file: &File) -> io::Result<u64> {
        const DKIOCGETBLOCKSIZE: libc::c_ulong = 0x4004_6418;
        const DKIOCGETBLOCKCOUNT: libc::c_ulong = 0x4008_6419;
        let mut size = 0u32;
        let mut count = 0u64;
        // SAFETY: both requests write one integer of the given type.
        let ok = unsafe {
            libc::ioctl(file.as_raw_fd(), DKIOCGETBLOCKSIZE, &mut size) == 0
                && libc::ioctl(file.as_raw_fd(), DKIOCGETBLOCKCOUNT, &mut count) == 0
        };
        if !ok {
            return Err(io::Error::last_os_error());
        }
        Ok(count.saturating_mul(u64::from(size)))
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::ptr;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        BusTypeUsb, FindFirstVolumeW, FindNextVolumeW, FindVolumeClose,
        IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
    };
    use windows_sys::Win32::System::Ioctl::{
        PropertyStandardQuery, StorageDeviceProperty, DISK_EXTENT, DISK_GEOMETRY,
        FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, GET_LENGTH_INFORMATION,
        IOCTL_DISK_GET_DRIVE_GEOMETRY, IOCTL_DISK_GET_LENGTH_INFO, IOCTL_DISK_UPDATE_PROPERTIES,
        IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_DEVICE_DESCRIPTOR,
        STORAGE_DEVICE_NUMBER, STORAGE_PROPERTY_QUERY, VOLUME_DISK_EXTENTS,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    /// Send a control code. `input` and `output` are plain C buffers.
    fn control(file: &File, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
        let mut returned = 0u32;
        let input_ptr = if input.is_empty() {
            ptr::null()
        } else {
            input.as_ptr().cast::<c_void>()
        };
        let output_ptr = if output.is_empty() {
            ptr::null_mut()
        } else {
            output.as_mut_ptr().cast::<c_void>()
        };
        // SAFETY: the handle is open and both pointers match their stated lengths.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                code,
                input_ptr,
                input.len() as u32,
                output_ptr,
                output.len() as u32,
                &mut returned,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(returned as usize)
    }

    /// Run a query that fills one fixed-size C struct of integers.
    fn query<T: Copy>(file: &File, code: u32) -> io::Result<T> {
        let mut bytes = vec![0u8; size_of::<T>()];
        if control(file, code, &[], &mut bytes)? < bytes.len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        // SAFETY: the call filled `size_of::<T>()` bytes, and T is a plain C struct of integers.
        Ok(unsafe { ptr::read_unaligned(bytes.as_ptr().cast::<T>()) })
    }

    pub(super) fn identity(file: &File, path: &Path) -> Result<DeviceIdentity> {
        let mut request = vec![0u8; size_of::<STORAGE_PROPERTY_QUERY>()];
        request[0..4].copy_from_slice(&StorageDeviceProperty.to_le_bytes());
        request[4..8].copy_from_slice(&PropertyStandardQuery.to_le_bytes());
        let mut reply = vec![0u8; 4096];
        let n = control(file, IOCTL_STORAGE_QUERY_PROPERTY, &request, &mut reply)
            .with_context(|| format!("identify {}", path.display()))?;
        reply.truncate(n);
        if n < size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
            bail!("incomplete device description for {}", path.display());
        }
        let u32_at = |field: usize| {
            u32::from_le_bytes([
                reply[field],
                reply[field + 1],
                reply[field + 2],
                reply[field + 3],
            ])
        };
        let text = |field: usize| {
            let start = u32_at(field) as usize;
            if start == 0 || start >= reply.len() {
                return String::new();
            }
            let raw = &reply[start..];
            let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            crate::logs::sanitize_terminal(String::from_utf8_lossy(&raw[..end]).trim())
        };
        let model = [
            text(std::mem::offset_of!(
                STORAGE_DEVICE_DESCRIPTOR,
                VendorIdOffset
            )),
            text(std::mem::offset_of!(
                STORAGE_DEVICE_DESCRIPTOR,
                ProductIdOffset
            )),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
        let bus = u32_at(std::mem::offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType)) as i32;
        let removable = reply[std::mem::offset_of!(STORAGE_DEVICE_DESCRIPTOR, RemovableMedia)] != 0;
        let geometry: DISK_GEOMETRY = query(file, IOCTL_DISK_GET_DRIVE_GEOMETRY)
            .with_context(|| format!("read the geometry of {}", path.display()))?;
        Ok(DeviceIdentity {
            is_disk: true,
            size_bytes: disk_len(file)
                .with_context(|| format!("read the size of {}", path.display()))?,
            removable: removable || bus == BusTypeUsb,
            model,
            serial: text(std::mem::offset_of!(
                STORAGE_DEVICE_DESCRIPTOR,
                SerialNumberOffset
            )),
            attachment: disk_number(file)?.to_string(),
            sector_size: u64::from(geometry.BytesPerSector),
        })
    }

    fn disk_number(file: &File) -> Result<u32> {
        let number: STORAGE_DEVICE_NUMBER =
            query(file, IOCTL_STORAGE_GET_DEVICE_NUMBER).context("read the disk number")?;
        Ok(number.DeviceNumber)
    }

    pub(super) fn disk_len(file: &File) -> io::Result<u64> {
        let info: GET_LENGTH_INFORMATION = query(file, IOCTL_DISK_GET_LENGTH_INFO)?;
        Ok(info.Length.max(0) as u64)
    }

    fn volume_names() -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        let mut buf = [0u16; 260];
        // SAFETY: `buf` is writable for its stated length during each call.
        unsafe {
            let search = FindFirstVolumeW(buf.as_mut_ptr(), buf.len() as u32);
            if search == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            loop {
                let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                names.push(
                    String::from_utf16_lossy(&buf[..end])
                        .trim_end_matches('\\')
                        .to_string(),
                );
                if FindNextVolumeW(search, buf.as_mut_ptr(), buf.len() as u32) == 0 {
                    break;
                }
            }
            FindVolumeClose(search);
        }
        Ok(names)
    }

    fn volume_is_on_disk(volume: &File, disk: u32) -> bool {
        const MAX_EXTENTS: usize = 32;
        let extent_size = size_of::<DISK_EXTENT>();
        let first = std::mem::offset_of!(VOLUME_DISK_EXTENTS, Extents);
        let mut reply = vec![0u8; first + MAX_EXTENTS * extent_size];
        let Ok(n) = control(
            volume,
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            &[],
            &mut reply,
        ) else {
            return false;
        };
        reply[first.min(n)..n]
            .chunks_exact(extent_size)
            .any(|e| u32::from_le_bytes([e[0], e[1], e[2], e[3]]) == disk)
    }

    fn lock_volume(name: &str) -> Result<File> {
        let volume = OpenOptions::new()
            .read(true)
            .write(true)
            .open(name)
            .with_context(|| format!("open volume {name}"))?;
        for attempt in 0.. {
            match control(&volume, FSCTL_LOCK_VOLUME, &[], &mut []) {
                Ok(_) => break,
                Err(err) if attempt == 20 => {
                    return Err(err).with_context(|| {
                        format!("lock volume {name}. Close the programs that use the drive and try again")
                    });
                }
                Err(_) => std::thread::sleep(Duration::from_millis(250)),
            }
        }
        control(&volume, FSCTL_DISMOUNT_VOLUME, &[], &mut [])
            .with_context(|| format!("dismount volume {name}"))?;
        Ok(volume)
    }

    pub(super) fn open_disk(path: &Path) -> Result<TargetDevice> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("open {} (run as Administrator)", path.display()))?;
        let disk = disk_number(&file)?;
        let mut locked = Vec::new();
        for name in volume_names().context("list volumes")? {
            // Volumes without a readable medium, such as empty card readers, cannot be opened.
            let on_disk = File::open(&name).is_ok_and(|v| volume_is_on_disk(&v, disk));
            if on_disk {
                locked.push(lock_volume(&name)?);
            }
        }
        Ok(TargetDevice {
            file,
            is_disk: true,
            path: path.to_path_buf(),
            reader: None,
            _locked_volumes: locked,
        })
    }

    pub(super) fn reload_partitions(file: &File) -> io::Result<()> {
        control(file, IOCTL_DISK_UPDATE_PROPERTIES, &[], &mut []).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn usb_disk() -> DeviceIdentity {
        DeviceIdentity {
            is_disk: true,
            size_bytes: 32 << 30,
            removable: true,
            model: "Acme Stick".into(),
            serial: "SN1".into(),
            attachment: "sdb 7".into(),
            sector_size: 512,
        }
    }

    #[test]
    fn a_swapped_or_fixed_disk_is_refused() {
        let path = Path::new("/dev/sdb");
        let disk = usb_disk();
        ensure_unchanged(path, &disk, &disk, false).unwrap();

        for changed in [
            DeviceIdentity {
                serial: "SN2".into(),
                ..disk.clone()
            },
            DeviceIdentity {
                size_bytes: 64 << 30,
                ..disk.clone()
            },
            // The same stick, unplugged and plugged in again.
            DeviceIdentity {
                attachment: "sdb 8".into(),
                ..disk.clone()
            },
        ] {
            let err = ensure_unchanged(path, &disk, &changed, true).unwrap_err();
            assert!(err.to_string().contains("Nothing was written"));
        }

        let fixed = DeviceIdentity {
            removable: false,
            ..disk.clone()
        };
        assert!(ensure_unchanged(path, &fixed, &fixed, false).is_err());
        ensure_unchanged(path, &fixed, &fixed, true).unwrap();

        let large_sectors = DeviceIdentity {
            sector_size: 4096,
            ..disk
        };
        assert!(ensure_unchanged(path, &large_sectors, &large_sectors, true).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn mistyped_device_paths_never_create_files() {
        let path = Path::new("/dev/burnstick-test-missing-disk");
        assert!(probe(path).is_err());
        assert!(create_image(path, 1024).is_err());
        assert!(!path.exists());

        // A path that only resolves to /dev is refused too.
        let dir = tempdir().unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink("/dev", &link).unwrap();
        assert!(create_image(&link.join("burnstick-test-missing-disk"), 1024).is_err());
        // Character devices such as /dev/null are not disks.
        #[cfg(target_os = "linux")]
        assert!(probe(Path::new("/dev/null")).is_err());
    }

    #[test]
    fn image_files_can_be_created_once_and_reopened() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("new.img");
        assert_eq!(probe(&path).unwrap(), None);
        create_image(&path, 4096).unwrap();
        assert!(create_image(&path, 4096).is_err());

        let identity = probe(&path).unwrap().unwrap();
        assert_eq!(open(&path, &identity, true, 0).unwrap().len(), 4096);
        // The file changed after the check.
        fs::write(&path, vec![0u8; 8192]).unwrap();
        assert!(open(&path, &identity, true, 0).is_err());
    }

    #[cfg(target_os = "linux")]
    mod linux {
        use super::super::imp::{identity_from_sysfs, mounts_to_release, parse_mountinfo};
        use super::*;
        use std::os::unix::fs::symlink;

        const MOUNTS: &str = "\
22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw\n\
40 22 8:17 / /run/media/me/My\\040Stick rw,nosuid shared:9 - vfat /dev/sdb1 rw\n\
41 22 0:55 /@ /mnt/btrfs rw - btrfs /dev/sdb2 rw\n\
42 40 8:18 / /run/media/me/My\\040Stick/sub rw - ext4 /dev/sdb2 rw\n";

        fn nodes(disk: &str, major_minor: &[(&str, &str)]) -> Vec<(String, String)> {
            major_minor
                .iter()
                .map(|(part, number)| (format!("{disk}{part}"), number.to_string()))
                .collect()
        }

        #[test]
        fn finds_every_mount_of_the_disk_and_refuses_system_disks() {
            let sdb = nodes("sdb", &[("", "8:16"), ("1", "8:17"), ("2", "8:18")]);
            let found = mounts_to_release(parse_mountinfo(MOUNTS), &sdb).unwrap();
            let points: Vec<_> = found.iter().map(|m| m.point.to_str().unwrap()).collect();
            // Nested mounts come first. The btrfs mount has an anonymous device number.
            assert_eq!(
                points,
                [
                    "/run/media/me/My Stick/sub",
                    "/mnt/btrfs",
                    "/run/media/me/My Stick"
                ]
            );

            let sda = nodes("sda", &[("", "8:0"), ("2", "8:2")]);
            let err = mounts_to_release(parse_mountinfo(MOUNTS), &sda).unwrap_err();
            assert!(err.to_string().contains("system path /"));
        }

        #[test]
        fn reads_identity_from_sysfs() {
            let dir = tempdir().unwrap();
            let sys = dir.path();
            let usb = sys.join("devices/pci0000:00/usb1/1-2");
            let disk = usb.join("1-2:1.0/host6/target6:0:0/6:0:0:0/block/sdb");
            fs::create_dir_all(disk.join("queue")).unwrap();
            fs::create_dir_all(disk.join("device")).unwrap();
            fs::create_dir_all(sys.join("dev/block")).unwrap();
            for (path, text) in [
                (usb.join("idVendor"), "0781"),
                (usb.join("serial"), "4C530001"),
                (disk.join("removable"), "0"),
                (disk.join("size"), "2048"),
                (disk.join("diskseq"), "41"),
                (disk.join("queue/logical_block_size"), "512"),
                (disk.join("device/model"), "Portable\u{1b}[2J SSD"),
            ] {
                fs::write(path, format!("{text}\n")).unwrap();
            }
            symlink(&disk, sys.join("dev/block/8:16")).unwrap();

            let first = identity_from_sysfs(sys, "8:16").unwrap();
            assert!(first.removable, "a USB SSD counts as removable");
            assert_eq!(first.serial, "4C530001");
            assert_eq!(first.size_bytes, 1024 * 1024);
            assert!(!first.model.contains('\u{1b}'));

            fs::write(disk.join("diskseq"), "42\n").unwrap();
            assert_ne!(first, identity_from_sysfs(sys, "8:16").unwrap());
        }
    }
}
