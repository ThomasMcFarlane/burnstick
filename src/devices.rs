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

#[cfg(target_os = "linux")]
fn list_linux_devices() -> Result<Vec<BlockDevice>> {
    use std::fs;
    use std::process::Command;

    let mut out = Vec::new();
    let sys_block = Path::new("/sys/block");
    if sys_block.exists() {
        for entry in fs::read_dir(sys_block).context("read /sys/block")? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("loop")
                || name.starts_with("ram")
                || name.starts_with("dm-")
                || name.starts_with("sr")
                || name.starts_with("zram")
            {
                continue;
            }
            let base = entry.path();
            let removable = fs::read_to_string(base.join("removable"))
                .ok()
                .map(|s| s.trim() == "1")
                .unwrap_or(false);
            if !removable {
                continue;
            }
            let sectors: u64 = fs::read_to_string(base.join("size"))
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0);
            if sectors == 0 {
                continue;
            }
            let vendor = fs::read_to_string(base.join("device/vendor"))
                .unwrap_or_default()
                .trim()
                .to_string();
            let model = fs::read_to_string(base.join("device/model"))
                .unwrap_or_default()
                .trim()
                .to_string();
            let combined_model = [vendor, model]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let model_display = if combined_model.is_empty() {
                "USB Storage".to_string()
            } else {
                combined_model
            };
            out.push(BlockDevice {
                path: format!("/dev/{name}"),
                size_bytes: sectors * 512,
                model: model_display,
                removable: true,
            });
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        return Ok(out);
    }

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
    let output = Command::new("powershell")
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
        let num = dev_str
            .trim_start_matches(r"\\.\PhysicalDrive")
            .trim_start_matches(r"\\.\PHYSICALDRIVE");
        let ps = format!(
            "$vols = Get-Partition -DiskNumber {num} -ErrorAction SilentlyContinue | Where-Object {{ $_.DriveLetter }}; \
             $shell = New-Object -ComObject Shell.Application; \
             foreach ($v in $vols) {{ $shell.Namespace(17).ParseName(($v.DriveLetter + ':')).InvokeVerb('Eject') }}"
        );
        let out = Command::new("powershell")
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
