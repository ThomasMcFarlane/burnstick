use crate::config::{read_cmdline_boot_uuid, write_file_atomic};
use serde_json::{json, Value};
use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;

const BOOTABLE_EXTENSIONS: &[&str] = &["iso", "img", "wim", "vhd", "vhdx", "efi"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootImageEntry {
    pub name: String,
    /// Path relative to the Ventoy partition root, always starting with `/` (e.g. `/arch.iso`).
    pub rel_path: String,
    pub size_bytes: u64,
}

impl BootImageEntry {
    pub fn size_label(&self) -> String {
        format_bytes(self.size_bytes)
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;
    if bytes as f64 >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB)
    } else if bytes as f64 >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB)
    } else if bytes as f64 >= KIB {
        format!("{:.0} KiB", bytes as f64 / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn is_mounted(mount_dir: &Path) -> bool {
    let target = mount_dir.to_string_lossy();
    if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
        for line in mounts.lines() {
            if let Some(mp) = line.split_whitespace().nth(1) {
                if mp == target.as_ref() {
                    return true;
                }
            }
        }
    }
    mount_dir.join("ventoy").exists() || mount_dir.join("burnstick.efi").exists()
}

/// Mount the `Ventoy` data partition at `mount_dir` if present.
pub fn ensure_ventoy_mounted(mount_dir: &Path) -> bool {
    if is_mounted(mount_dir) {
        return true;
    }
    let _ = fs::create_dir_all(mount_dir);

    let tags = ["LABEL=Ventoy", "LABEL=VENTOY", "PARTLABEL=Ventoy"];
    let Some(dev) = tags.into_iter().find_map(find_boot_disk_partition) else {
        return false;
    };

    for args in [
        vec!["-o", "sync,flush,utf8", &dev],
        vec!["-o", "sync", &dev],
        vec![&dev],
    ] {
        let mut cmd = Command::new("mount");
        cmd.args(&args);
        cmd.arg(mount_dir);
        if cmd.status().map(|s| s.success()).unwrap_or(false) {
            return true;
        }
    }
    false
}

/// Find the partition with `tag` (`LABEL=...` or `PARTLABEL=...`) on the disk that booted
/// Burnstick, so an internal disk with the same label is never mounted.
pub fn find_boot_disk_partition(tag: &str) -> Option<String> {
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let boot_devs =
        read_cmdline_boot_uuid(&cmdline).map(|uuid| blkid_devices(&format!("UUID={uuid}")));
    select_partition(boot_devs.as_deref(), &blkid_devices(tag), parent_disk)
}

fn select_partition(
    boot_devs: Option<&[String]>,
    candidates: &[String],
    parent_of: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let Some(boot_devs) = boot_devs else {
        // GRUB passed no boot partition: accept the label only when it is unambiguous.
        return match candidates {
            [only] => Some(only.clone()),
            _ => None,
        };
    };
    boot_devs.iter().find_map(|boot| {
        let disk = parent_of(boot)?;
        candidates
            .iter()
            .find(|c| parent_of(c).as_ref() == Some(&disk))
            .cloned()
    })
}

fn blkid_devices(tag: &str) -> Vec<String> {
    Command::new("blkid")
        .args(["-c", "/dev/null", "-o", "device", "-t", tag])
        .output()
        .map(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Name of the whole disk that holds partition `dev`, from sysfs.
fn parent_disk(dev: &str) -> Option<String> {
    let dev = fs::canonicalize(dev).ok()?;
    let sys = fs::canonicalize(Path::new("/sys/class/block").join(dev.file_name()?)).ok()?;
    if !sys.join("partition").exists() {
        return None;
    }
    Some(sys.parent()?.file_name()?.to_string_lossy().into_owned())
}

/// Scan `mount_dir` recursively (up to depth 4) for Ventoy-bootable ISO/IMG/WIM/VHD/EFI files.
pub fn scan_boot_images(mount_dir: &Path) -> Vec<BootImageEntry> {
    let mut results = Vec::new();
    if !mount_dir.exists() {
        return results;
    }
    walk_dir(mount_dir, mount_dir, 0, &mut results);
    results.sort_by(|a, b| {
        a.rel_path
            .to_ascii_lowercase()
            .cmp(&b.rel_path.to_ascii_lowercase())
    });
    results
}

fn walk_dir(root: &Path, dir: &Path, depth: usize, out: &mut Vec<BootImageEntry>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();

        if name_str.starts_with('.') {
            continue;
        }
        let lower_name = name_str.to_ascii_lowercase();
        if path.is_dir() {
            if matches!(
                lower_name.as_str(),
                "ventoy" | "system volume information" | "$recycle.bin" | "lost+found"
            ) {
                continue;
            }
            walk_dir(root, &path, depth + 1, out);
            continue;
        }

        if depth == 0 && lower_name == "burnstick.efi" {
            continue;
        }

        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let lower_ext = ext.to_ascii_lowercase();
        if !BOOTABLE_EXTENSIONS.contains(&lower_ext.as_str()) {
            continue;
        }

        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_str = format!("/{}", rel.to_string_lossy().replace('\\', "/"));
        let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
        out.push(BootImageEntry {
            name: name_str.to_string(),
            rel_path: rel_str,
            size_bytes,
        });
    }
}

/// Update `<mount_dir>/ventoy/ventoy.json` with `VTOY_DEFAULT_IMAGE` and `VTOY_MENU_TIMEOUT`,
/// preserving every other key. A file that does not parse is left untouched and reported as an
/// error. A file that already holds both values is not rewritten.
pub fn write_ventoy_default_image(
    mount_dir: &Path,
    image_path: &str,
    timeout_secs: u32,
) -> io::Result<()> {
    let ventoy_dir = mount_dir.join("ventoy");
    let json_path = ventoy_dir.join("ventoy.json");
    let invalid = |msg: String| io::Error::new(io::ErrorKind::InvalidData, msg);

    let mut root: Value = match fs::read(&json_path) {
        Ok(raw) => serde_json::from_slice(&raw)
            .map_err(|e| invalid(format!("ventoy.json is not valid JSON: {e}")))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => json!({
            "theme": { "display_mode": "CLI" },
            "menu_alias": [
                { "image": "/burnstick.efi", "alias": "Burnstick Hardware Burn-In" }
            ]
        }),
        Err(e) => return Err(e),
    };
    let obj = root
        .as_object_mut()
        .ok_or_else(|| invalid("ventoy.json is not an object".to_string()))?;
    let control = obj.entry("control").or_insert_with(|| json!([]));
    let control = control
        .as_array_mut()
        .ok_or_else(|| invalid("ventoy.json \"control\" is not an array".to_string()))?;

    let wanted = [
        ("VTOY_DEFAULT_IMAGE", json!(image_path)),
        ("VTOY_MENU_TIMEOUT", json!(timeout_secs.to_string())),
    ];
    let is_current = wanted.iter().all(|(key, val)| {
        let mut found = control.iter().filter_map(|item| item.get(key));
        found.next() == Some(val) && found.next().is_none()
    });
    if is_current {
        return Ok(());
    }

    // Drop only our two keys, so other keys in the same control object survive.
    control.retain_mut(|item| match item.as_object_mut() {
        Some(entry) => {
            let removed = wanted
                .iter()
                .filter(|(key, _)| entry.remove(*key).is_some())
                .count();
            removed == 0 || !entry.is_empty()
        }
        None => true,
    });
    control.extend(wanted.into_iter().map(|(key, val)| json!({ key: val })));

    let serialized = serde_json::to_string_pretty(&root)? + "\n";
    fs::create_dir_all(&ventoy_dir)?;
    write_file_atomic(&json_path, serialized.as_bytes())
}

/// Reset Ventoy's default boot target back to `/burnstick.efi` (1s timeout) on startup.
pub fn reset_ventoy_default_to_burnstick(mount_dir: &Path) {
    if mount_dir.join("ventoy").exists() || mount_dir.join("burnstick.efi").exists() {
        if let Err(e) = write_ventoy_default_image(mount_dir, "/burnstick.efi", 1) {
            eprintln!("[burnstick] Left the Ventoy configuration unchanged: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(prefix: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("burnstick-iso-{prefix}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn scans_bootable_images_and_skips_burnstick_and_ventoy_dir() {
        let dir = temp_dir("scan");
        fs::create_dir_all(dir.join("ventoy")).unwrap();
        fs::create_dir_all(dir.join("Linux")).unwrap();
        fs::write(dir.join("burnstick.efi"), b"efi").unwrap();
        fs::write(dir.join("ventoy/ventoy.json"), b"{}").unwrap();
        fs::write(dir.join("archlinux-2026.12.01-x86_64.iso"), vec![0u8; 2048]).unwrap();
        fs::write(dir.join("Linux/ubuntu-24.04.iso"), vec![0u8; 4096]).unwrap();
        fs::write(dir.join("notes.txt"), b"ignore").unwrap();

        let entries = scan_boot_images(&dir);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].rel_path, "/archlinux-2026.12.01-x86_64.iso");
        assert_eq!(entries[1].rel_path, "/Linux/ubuntu-24.04.iso");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn updates_ventoy_json_default_image_preserving_aliases() {
        let dir = temp_dir("json");
        write_ventoy_default_image(&dir, "/archlinux-2026.12.01-x86_64.iso", 1).unwrap();
        let raw = fs::read_to_string(dir.join("ventoy/ventoy.json")).unwrap();
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            v["control"][0]["VTOY_DEFAULT_IMAGE"],
            "/archlinux-2026.12.01-x86_64.iso"
        );
        assert_eq!(v["control"][1]["VTOY_MENU_TIMEOUT"], "1");
        assert_eq!(v["menu_alias"][0]["image"], "/burnstick.efi");

        // Reset back to Burnstick and verify no duplicate control keys.
        reset_ventoy_default_to_burnstick(&dir);
        let raw2 = fs::read_to_string(dir.join("ventoy/ventoy.json")).unwrap();
        let v2: Value = serde_json::from_str(&raw2).unwrap();
        assert_eq!(v2["control"].as_array().unwrap().len(), 2);
        assert_eq!(v2["control"][0]["VTOY_DEFAULT_IMAGE"], "/burnstick.efi");
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn unparseable_ventoy_json_is_left_untouched() {
        let dir = temp_dir("badjson");
        let path = dir.join("ventoy/ventoy.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let raw = "{ \"control\": [ { \"VTOY_MENU_TIMEOUT\": \"9\" }, ] }";
        fs::write(&path, raw).unwrap();
        reset_ventoy_default_to_burnstick(&dir);
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        assert!(write_ventoy_default_image(&dir, "/a.iso", 1).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn ventoy_json_is_written_only_on_change_and_keeps_other_keys() {
        let dir = temp_dir("nochange");
        let path = dir.join("ventoy/ventoy.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Same values in the user's own layout: the bytes must not change.
        let raw = r#"{"control":[{"VTOY_MENU_TIMEOUT":"1","VTOY_TREE_VIEW_MENU_STYLE":"1"},{"VTOY_DEFAULT_IMAGE":"/burnstick.efi"}]}"#;
        fs::write(&path, raw).unwrap();
        reset_ventoy_default_to_burnstick(&dir);
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);

        write_ventoy_default_image(&dir, "/a.iso", 1).unwrap();
        let v: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            v["control"],
            json!([
                { "VTOY_TREE_VIEW_MENU_STYLE": "1" },
                { "VTOY_DEFAULT_IMAGE": "/a.iso" },
                { "VTOY_MENU_TIMEOUT": "1" }
            ])
        );
        assert!(!dir.join("ventoy/ventoy.json.tmp").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn only_partitions_of_the_boot_disk_are_selected() {
        let parent = |dev: &str| {
            dev.strip_prefix("/dev/")
                .map(|d| d.trim_end_matches(|c: char| c.is_ascii_digit()).to_string())
        };
        let devs = |list: &[&str]| list.iter().map(|d| d.to_string()).collect::<Vec<_>>();
        let burnlog = devs(&["/dev/sda3", "/dev/sdb4"]);
        assert_eq!(
            select_partition(Some(&devs(&["/dev/sdb3"])), &burnlog, parent),
            Some("/dev/sdb4".to_string())
        );
        assert_eq!(
            select_partition(Some(&devs(&["/dev/sdc1"])), &burnlog, parent),
            None
        );
        assert_eq!(select_partition(Some(&[]), &burnlog, parent), None);
        // Without a boot UUID, only an unambiguous label is accepted.
        assert_eq!(select_partition(None, &burnlog, parent), None);
        assert_eq!(
            select_partition(None, &burnlog[1..], parent),
            Some("/dev/sdb4".to_string())
        );
    }
}
