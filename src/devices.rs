use anyhow::{bail, Context, Result};
use std::path::Path;

/// A removable USB block device discovered on the host OS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockDevice {
    pub path: String,
    pub size_bytes: u64,
    pub model: String,
    pub removable: bool,
}

impl BlockDevice {
    pub fn human_size(&self) -> String {
        const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
        const MIB: f64 = 1024.0 * 1024.0;
        if self.size_bytes as f64 >= GIB {
            format!("{:.1} GiB", self.size_bytes as f64 / GIB)
        } else {
            format!("{:.1} MiB", self.size_bytes as f64 / MIB)
        }
    }
}

/// Enumerate removable USB block devices on the current operating system.
pub fn list_removable_devices() -> Result<Vec<BlockDevice>> {
    #[cfg(target_os = "linux")]
    {
        list_linux_devices()
    }
    #[cfg(target_os = "macos")]
    {
        list_macos_devices()
    }
    #[cfg(target_os = "windows")]
    {
        list_windows_devices()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Ok(Vec::new())
    }
}

/// Check whether a target path is a removable block device.
pub fn is_device_removable(device_path: &Path) -> Result<bool> {
    let target = device_path.to_string_lossy();
    let devices = list_removable_devices()?;
    Ok(devices
        .iter()
        .any(|d| d.removable && normalize_dev_path(&d.path) == normalize_dev_path(&target)))
}

fn normalize_dev_path(p: &str) -> String {
    // On macOS, /dev/rdiskN and /dev/diskN refer to the same raw disk.
    #[cfg(target_os = "macos")]
    if let Some(rest) = p.strip_prefix("/dev/rdisk") {
        return format!("/dev/disk{rest}");
    }
    p.to_string()
}

/// Return `true` when a canonical sysfs path runs through a USB host controller.
#[cfg(target_os = "linux")]
pub(crate) fn is_usb_sysfs_path(path: &Path) -> bool {
    path.components().any(|part| {
        part.as_os_str()
            .to_str()
            .and_then(|name| name.strip_prefix("usb"))
            .is_some_and(|bus| !bus.is_empty() && bus.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// List removable disks, and USB disks that report themselves as fixed (USB SSDs and enclosures).
#[cfg(target_os = "linux")]
fn list_sysfs_devices(sys_block: &Path) -> Result<Vec<BlockDevice>> {
    use std::fs;

    let read = |path: std::path::PathBuf| {
        fs::read_to_string(path)
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    for entry in fs::read_dir(sys_block).context("read /sys/block")? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if ["loop", "ram", "dm-", "sr", "zram"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            continue;
        }
        let base = entry.path();
        let removable = read(base.join("removable")) == "1";
        let usb = fs::canonicalize(&base).is_ok_and(|p| is_usb_sysfs_path(&p));
        if !removable && !usb {
            continue;
        }
        let sectors: u64 = read(base.join("size")).parse().unwrap_or(0);
        if sectors == 0 {
            continue;
        }
        let mut model = [
            read(base.join("device/vendor")),
            read(base.join("device/model")),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
        if model.is_empty() {
            model = "USB Storage".to_string();
        }
        if !removable {
            model.push_str(" (USB SSD or hard disk)");
        }
        out.push(BlockDevice {
            path: format!("/dev/{name}"),
            size_bytes: sectors.saturating_mul(512),
            model: crate::logs::sanitize_terminal(&model),
            removable: true,
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

#[cfg(target_os = "linux")]
fn list_linux_devices() -> Result<Vec<BlockDevice>> {
    use std::process::Command;

    let sys_block = Path::new("/sys/block");
    if sys_block.exists() {
        return list_sysfs_devices(sys_block);
    }

    let mut out = Vec::new();
    // Fallback to lsblk if /sys/block is unavailable.
    let output = Command::new("lsblk")
        .args(["-b", "-d", "-n", "-o", "NAME,SIZE,RM,TRAN,MODEL"])
        .output()
        .context("run lsblk")?;
    if !output.status.success() {
        return Ok(out);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 4 {
            continue;
        }
        let rm = parts[2] == "1";
        let tran = parts[3];
        if !rm && !tran.eq_ignore_ascii_case("usb") {
            continue;
        }
        let size_bytes: u64 = parts[1].parse().unwrap_or(0);
        let model = if parts.len() > 4 {
            parts[4..].join(" ")
        } else {
            "USB Storage".to_string()
        };
        out.push(BlockDevice {
            path: format!("/dev/{}", parts[0]),
            size_bytes,
            model,
            removable: true,
        });
    }
    Ok(out)
}

/// Disk details from `diskutil info -plist`.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MacDiskInfo {
    pub(crate) model: String,
    pub(crate) size_bytes: u64,
    pub(crate) block_size: u64,
    pub(crate) device_tree_path: String,
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_disk_info(plist: &str) -> Result<MacDiskInfo> {
    let value = |key: &str| {
        let (_, rest) = plist.split_once(&format!("<key>{key}</key>"))?;
        let (_, rest) = rest.split_once('>')?;
        rest.split_once('<').map(|(text, _)| text.to_string())
    };
    let number = |key: &str| {
        value(key)
            .and_then(|v| v.parse::<u64>().ok())
            .with_context(|| format!("diskutil did not report {key}"))
    };
    Ok(MacDiskInfo {
        model: crate::logs::sanitize_terminal(&value("MediaName").unwrap_or_default()),
        size_bytes: number("TotalSize").or_else(|_| number("Size"))?,
        block_size: number("DeviceBlockSize")?,
        device_tree_path: value("DeviceTreePath").unwrap_or_default(),
    })
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_disk_info(node: &str) -> Result<MacDiskInfo> {
    let out = std::process::Command::new("/usr/sbin/diskutil")
        .args(["info", "-plist", node])
        .output()
        .context("run diskutil info")?;
    if !out.status.success() {
        bail!("diskutil does not know {node}");
    }
    parse_macos_disk_info(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(target_os = "macos")]
fn list_macos_devices() -> Result<Vec<BlockDevice>> {
    use std::process::Command;

    let output = Command::new("diskutil")
        .args(["list", "external", "physical"])
        .output()
        .context("run diskutil list")?;
    if !output.status.success() {
        return Ok(Vec::new());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut disks = Vec::new();
    for line in stdout.lines() {
        if let Some(dev) = line.split_whitespace().next() {
            if dev.starts_with("/dev/disk") {
                disks.push(dev.to_string());
            }
        }
    }

    let mut out = Vec::new();
    for disk in disks {
        let info = Command::new("diskutil")
            .args(["info", &disk])
            .output()
            .context("run diskutil info")?;
        if !info.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&info.stdout);
        let mut model = "External USB".to_string();
        let mut size_bytes = 0u64;
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("Device / Media Name:") {
                model = rest.trim().to_string();
            } else if let Some(rest) = trimmed.strip_prefix("Disk Size:") {
                if let Some(start) = rest.find('(') {
                    if let Some(bytes_str) = rest[start + 1..].split_whitespace().next() {
                        size_bytes = bytes_str.parse().unwrap_or(0);
                    }
                }
            }
        }
        out.push(BlockDevice {
            path: disk,
            size_bytes,
            model,
            removable: true,
        });
    }
    Ok(out)
}

/// Absolute path of Windows PowerShell. A bare name could run a planted `powershell.exe` that sits
/// beside Burnstick.
#[cfg(target_os = "windows")]
fn powershell_path() -> Result<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

    let mut buf = [0u16; 512];
    // SAFETY: `buf` is writable for its stated length.
    let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        bail!("cannot find the Windows system directory");
    }
    let system = std::path::PathBuf::from(std::ffi::OsString::from_wide(&buf[..len]));
    Ok(system.join(r"WindowsPowerShell\v1.0\powershell.exe"))
}

/// Read the disk number of a `\\.\PhysicalDriveN` path.
#[cfg(any(target_os = "windows", test))]
fn physical_drive_number(path: &str) -> Result<u32> {
    const PREFIX: &str = r"\\.\PhysicalDrive";
    path.get(..PREFIX.len())
        .filter(|prefix| prefix.eq_ignore_ascii_case(PREFIX))
        .map(|_| &path[PREFIX.len()..])
        .filter(|digits| digits.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|digits| digits.parse().ok())
        .with_context(|| format!("'{path}' is not a \\\\.\\PhysicalDriveN path"))
}

#[cfg(target_os = "windows")]
fn list_windows_devices() -> Result<Vec<BlockDevice>> {
    use serde::Deserialize;
    use std::process::Command;

    #[derive(Deserialize)]
    struct PsDisk {
        #[serde(rename = "Number")]
        number: u32,
        #[serde(rename = "FriendlyName")]
        friendly_name: Option<String>,
        #[serde(rename = "Size")]
        size: Option<u64>,
    }

    let script = "Get-Disk | Where-Object { $_.BusType -eq 'USB' -or $_.IsRemovable -eq $true } | Select-Object Number,FriendlyName,Size | ConvertTo-Json -Compress";
    let output = Command::new(powershell_path()?)
        .args(["-NoProfile", "-Command", script])
        .output()
        .context("run PowerShell Get-Disk")?;
    if !output.status.success() {
        return Ok(Vec::new());
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout.is_empty() {
        return Ok(Vec::new());
    }
    let parsed: Vec<PsDisk> = if stdout.starts_with('[') {
        serde_json::from_str(&stdout).unwrap_or_default()
    } else if let Ok(single) = serde_json::from_str::<PsDisk>(&stdout) {
        vec![single]
    } else {
        Vec::new()
    };

    Ok(parsed
        .into_iter()
        .map(|d| BlockDevice {
            path: format!(r"\\.\PhysicalDrive{}", d.number),
            size_bytes: d.size.unwrap_or(0),
            model: d.friendly_name.unwrap_or_else(|| "USB Storage".to_string()),
            removable: true,
        })
        .collect())
}

/// Safely flush and eject a removable block device so the user can unplug it.
pub fn eject_device(device: &Path) -> Result<String> {
    use std::process::Command;

    if device.is_file() {
        bail!(
            "Cannot eject a regular disk image file ({}).",
            device.display()
        );
    }

    #[cfg(target_os = "macos")]
    {
        let raw = device.to_string_lossy();
        let normalized = raw
            .strip_prefix("/dev/rdisk")
            .map(|rest| format!("/dev/disk{rest}"))
            .unwrap_or_else(|| raw.to_string());
        let out = Command::new("diskutil")
            .args(["eject", &normalized])
            .output()
            .with_context(|| format!("run diskutil eject {normalized}"))?;
        if out.status.success() {
            return Ok(format!("Safe to unplug: {normalized} has been ejected."));
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        bail!("diskutil eject {normalized} failed: {detail}");
    }

    #[cfg(target_os = "linux")]
    {
        let _ = Command::new("sync").status();
        let dev_str = device.to_string_lossy().to_string();
        if let Ok(out) = Command::new("udisksctl")
            .args(["power-off", "-b", &dev_str])
            .output()
        {
            if out.status.success() {
                return Ok(format!(
                    "Safe to unplug: {dev_str} has been powered off and ejected."
                ));
            }
        }
        let out = Command::new("eject")
            .arg(&dev_str)
            .output()
            .with_context(|| format!("run eject {dev_str}"))?;
        if out.status.success() {
            return Ok(format!("Safe to unplug: {dev_str} has been ejected."));
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        bail!("eject {dev_str} failed: {stderr}");
    }

    #[cfg(target_os = "windows")]
    {
        let dev_str = device.to_string_lossy().to_string();
        let num = physical_drive_number(&dev_str)?;
        let ps = format!(
            "$vols = Get-Partition -DiskNumber {num} -ErrorAction SilentlyContinue | Where-Object {{ $_.DriveLetter }}; \
             $shell = New-Object -ComObject Shell.Application; \
             foreach ($v in $vols) {{ $shell.Namespace(17).ParseName(($v.DriveLetter + ':')).InvokeVerb('Eject') }}"
        );
        let out = Command::new(powershell_path()?)
            .args(["-NoProfile", "-Command", &ps])
            .output()
            .context("run PowerShell eject")?;
        if out.status.success() {
            return Ok(format!("Safe to unplug: {dev_str} has been ejected."));
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        bail!("Windows eject failed for {dev_str}: {stderr}");
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        bail!(
            "Eject is not supported on this platform for {}.",
            device.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eject_accepts_only_numeric_disk_paths() {
        assert_eq!(physical_drive_number(r"\\.\PhysicalDrive12").unwrap(), 12);
        assert_eq!(physical_drive_number(r"\\.\PHYSICALDRIVE1").unwrap(), 1);
        for path in [
            r"\\.\PhysicalDrive1; Remove-Item C:\",
            r"\\.\PhysicalDrive",
            r"\\.\PhysicalDrive+1",
            r"\\.\PhysicalDrive99999999999",
            r"\\.\PhysicalDrive1 ",
            r"C:\disk1",
            "",
        ] {
            assert!(physical_drive_number(path).is_err(), "accepted {path:?}");
        }
    }

    #[test]
    fn reads_diskutil_plist_values() {
        let plist = "<dict>\n<key>DeviceBlockSize</key>\n<integer>512</integer>\n\
            <key>DeviceTreePath</key>\n<string>IODeviceTree:/usb/1</string>\n\
            <key>MediaName</key>\n<string>Ultra</string>\n\
            <key>TotalSize</key>\n<integer>30752000000</integer>\n</dict>";
        assert_eq!(
            parse_macos_disk_info(plist).unwrap(),
            MacDiskInfo {
                model: "Ultra".into(),
                size_bytes: 30_752_000_000,
                block_size: 512,
                device_tree_path: "IODeviceTree:/usb/1".into(),
            }
        );
        assert!(parse_macos_disk_info("<dict></dict>").is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lists_usb_disks_that_report_as_fixed() {
        use std::fs;
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let block = dir.path().join("block");
        fs::create_dir_all(&block).unwrap();
        for (name, parent, removable) in [
            ("sda", "devices/pci0000:00/ata1/host0", "0"),
            ("sdb", "devices/pci0000:00/usb2/2-1/host6", "0"),
            ("sdc", "devices/pci0000:00/usb1/1-4/host7", "1"),
            ("nvme0n1", "devices/pci0000:00/nvme/nvme0", "0"),
        ] {
            let disk = dir.path().join(parent).join("block").join(name);
            fs::create_dir_all(disk.join("device")).unwrap();
            fs::write(disk.join("removable"), removable).unwrap();
            fs::write(disk.join("size"), "2048\n").unwrap();
            fs::write(disk.join("device/model"), format!("Model-{name}\n")).unwrap();
            symlink(&disk, block.join(name)).unwrap();
        }
        let found = list_sysfs_devices(&block).unwrap();
        let names: Vec<_> = found
            .iter()
            .map(|d| (d.path.as_str(), d.model.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("/dev/sdb", "Model-sdb (USB SSD or hard disk)"),
                ("/dev/sdc", "Model-sdc"),
            ]
        );
        assert!(found.iter().all(|d| d.removable));
    }
}
