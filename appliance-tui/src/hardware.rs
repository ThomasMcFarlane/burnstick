use crate::time_util::utc_iso8601_now;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HardwareInfo {
    pub machine_hash: String,
    pub product_uuid: String,
    pub product_name: String,
    pub board_vendor: String,
    pub board_name: String,
    pub board_serial: String,
    pub bios_version: String,
    pub cpu_model: String,
    pub cpu_cores: u32,
    pub ram_total_mb: u64,
    pub dimm_count: u32,
    #[serde(default)]
    pub dimm_sizes: Vec<String>,
    pub dimm_serials: Vec<String>,
    pub pci_gpus: Vec<String>,
    pub first_seen: String,
    pub last_seen: String,
}

impl HardwareInfo {
    /// Compute deterministic 12-character hex `MACHINE_HASH` from DMI, CPU, DIMMs, and GPUs.
    /// Swapping even a single DIMM (size or serial) changes the hash.
    pub fn compute_hash(&self) -> String {
        let mut sizes = self.dimm_sizes.clone();
        sizes.sort();
        let mut serials = self.dimm_serials.clone();
        serials.sort();
        let mut gpus = self.pci_gpus.clone();
        gpus.sort();

        let canonical = format!(
            "product_uuid={}\nboard_serial={}\nboard_name={}\ncpu_model={}\ndimm_count={}\ndimm_sizes={}\ndimm_serials={}\npci_gpus={}\n",
            self.product_uuid,
            self.board_serial,
            self.board_name,
            self.cpu_model,
            self.dimm_count,
            sizes.join(","),
            serials.join(","),
            gpus.join(","),
        );
        let digest = Sha256::digest(canonical.as_bytes());
        hex::encode(digest)[..12].to_string()
    }

    pub fn summary_line(&self) -> String {
        let cpu = if self.cpu_model.is_empty() {
            "Unknown CPU"
        } else {
            &self.cpu_model
        };
        let board = if !self.board_name.is_empty() {
            &self.board_name
        } else if !self.product_name.is_empty() {
            &self.product_name
        } else {
            "Unknown Board"
        };
        let ram_gb = (self.ram_total_mb as f64) / 1024.0;
        format!(
            "{cpu} ({}c) | {ram_gb:.1} GiB RAM | {board}",
            self.cpu_cores
        )
    }
}

/// Parse `dmidecode -t memory` output into `(dimm_count, dimm_sizes, dimm_serials)`.
pub fn parse_dmidecode_memory(output: &str) -> (u32, Vec<String>, Vec<String>) {
    let mut dimm_count = 0u32;
    let mut sizes = Vec::new();
    let mut serials = Vec::new();

    let mut in_device = false;
    let mut current_size: Option<String> = None;
    let mut current_serial = String::new();

    let flush = |in_dev: bool,
                 cur_size: &mut Option<String>,
                 cur_serial: &mut String,
                 count: &mut u32,
                 out_sizes: &mut Vec<String>,
                 out_serials: &mut Vec<String>| {
        if in_dev {
            if let Some(sz) = cur_size.take() {
                *count += 1;
                out_sizes.push(sz);
                let trimmed = cur_serial.trim();
                let ignored = matches!(
                    trimmed,
                    "" | "Not Specified" | "None" | "Unknown" | "NO DIMM" | "00000000"
                );
                if !ignored {
                    out_serials.push(trimmed.to_string());
                }
            }
        }
        cur_serial.clear();
    };

    for line in output.lines() {
        if line.starts_with("Memory Device") {
            flush(
                in_device,
                &mut current_size,
                &mut current_serial,
                &mut dimm_count,
                &mut sizes,
                &mut serials,
            );
            in_device = true;
            continue;
        }
        if line.trim().is_empty() {
            flush(
                in_device,
                &mut current_size,
                &mut current_serial,
                &mut dimm_count,
                &mut sizes,
                &mut serials,
            );
            in_device = false;
            continue;
        }
        if !in_device {
            continue;
        }
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Size:") {
            let val = rest.trim();
            if !val.is_empty()
                && !val.contains("No Module Installed")
                && !val.contains("Unknown")
                && !val.starts_with("0 ")
                && val != "0"
            {
                current_size = Some(val.to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("Serial Number:") {
            current_serial = rest.trim().to_string();
        }
    }

    flush(
        in_device,
        &mut current_size,
        &mut current_serial,
        &mut dimm_count,
        &mut sizes,
        &mut serials,
    );

    sizes.sort();
    serials.sort();
    (dimm_count, sizes, serials)
}

fn read_dmi_field(dmi_dir: &Path, field: &str) -> String {
    fs::read_to_string(dmi_dir.join(field))
        .unwrap_or_default()
        .replace('\0', "")
        .trim()
        .to_string()
}

pub fn collect_hardware_info(dmi_dir: &Path) -> HardwareInfo {
    let mut hw = HardwareInfo {
        product_uuid: read_dmi_field(dmi_dir, "product_uuid"),
        product_name: read_dmi_field(dmi_dir, "product_name"),
        board_vendor: read_dmi_field(dmi_dir, "board_vendor"),
        board_name: read_dmi_field(dmi_dir, "board_name"),
        board_serial: read_dmi_field(dmi_dir, "board_serial"),
        bios_version: read_dmi_field(dmi_dir, "bios_version"),
        ..HardwareInfo::default()
    };

    if let Ok(cpuinfo) = fs::read_to_string("/proc/cpuinfo") {
        for line in cpuinfo.lines() {
            if let Some(rest) = line.strip_prefix("model name") {
                if let Some((_, val)) = rest.split_once(':') {
                    hw.cpu_model = val.trim().to_string();
                    break;
                }
            }
        }
    }
    if hw.cpu_model.is_empty() {
        hw.cpu_model = std::env::consts::ARCH.to_string();
    }

    hw.cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1);

    if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                if let Some(kb_str) = rest.split_whitespace().next() {
                    if let Ok(kb) = kb_str.parse::<u64>() {
                        hw.ram_total_mb = kb / 1024;
                    }
                }
                break;
            }
        }
    }

    if let Ok(out) = Command::new("dmidecode").args(["-t", "memory"]).output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            let (count, sizes, serials) = parse_dmidecode_memory(&text);
            hw.dimm_count = count;
            hw.dimm_sizes = sizes;
            hw.dimm_serials = serials;
        }
    }

    if let Ok(out) = Command::new("lspci").arg("-nn").output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut gpus = Vec::new();
            for line in text.lines() {
                if line.contains("VGA compatible controller")
                    || line.contains("3D controller")
                    || line.contains("Display controller")
                {
                    if let Some((_, rest)) = line.split_once(' ') {
                        gpus.push(rest.trim().to_string());
                    }
                }
            }
            gpus.sort();
            hw.pci_gpus = gpus;
        }
    }

    let now = utc_iso8601_now();
    hw.first_seen = now.clone();
    hw.last_seen = now;
    hw.machine_hash = hw.compute_hash();
    hw
}

pub fn write_machine_json(burnlog_dir: &Path, hw: &mut HardwareInfo) -> std::io::Result<()> {
    let machine_dir = burnlog_dir.join("machines").join(&hw.machine_hash);
    fs::create_dir_all(&machine_dir)?;
    let path = machine_dir.join("machine.json");
    let now = utc_iso8601_now();

    if let Ok(existing_raw) = fs::read_to_string(&path) {
        if let Ok(existing) = serde_json::from_str::<HardwareInfo>(&existing_raw) {
            if !existing.first_seen.is_empty() {
                hw.first_seen = existing.first_seen;
            }
        }
    }
    if hw.first_seen.is_empty() {
        hw.first_seen = now.clone();
    }
    hw.last_seen = now;

    let json = serde_json::to_string_pretty(hw)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let mut file = fs::File::create(&path)?;
    file.write_all(json.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    Ok(())
}

pub fn capture_hardware_txt(run_dir: &Path, hw: &HardwareInfo) -> std::io::Result<()> {
    let mut out = String::new();
    out.push_str("=== MACHINE HASH ===\n");
    out.push_str(&hw.machine_hash);
    out.push_str("\n\n=== UNAME ===\n");
    out.push_str(&run_cmd_capture("uname", &["-a"]));
    out.push_str("\n=== CPU ===\n");
    out.push_str(&run_cmd_capture("lscpu", &[]));
    out.push_str("\n=== MEMORY (free -m) ===\n");
    out.push_str(&run_cmd_capture("free", &["-m"]));
    out.push_str("\n=== DMI: BASEBOARD / BIOS / PROCESSOR / MEMORY ===\n");
    out.push_str(&run_cmd_capture(
        "dmidecode",
        &["-t", "baseboard,bios,processor,memory"],
    ));
    out.push_str("\n=== PCI DEVICES ===\n");
    out.push_str(&run_cmd_capture("lspci", &[]));

    let mut file = fs::File::create(run_dir.join("hardware.txt"))?;
    file.write_all(out.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

fn run_cmd_capture(program: &str, args: &[&str]) -> String {
    match Command::new(program).args(args).output() {
        Ok(output) => {
            let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
            if !output.stderr.is_empty() {
                combined.push_str(&String::from_utf8_lossy(&output.stderr));
            }
            if !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined
        }
        Err(_) => format!("{program} not available\n"),
    }
}

/// Read highest CPU/system temperature in degrees Celsius from sysfs thermal/hwmon.
pub fn read_max_temp_c() -> Option<i32> {
    let mut max_c: Option<i32> = None;

    let mut check_file = |path: &Path| {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(milli) = raw.trim().parse::<i32>() {
                if milli > 1000 && milli < 150_000 {
                    let c = milli / 1000;
                    max_c = Some(max_c.map_or(c, |prev| prev.max(c)));
                }
            }
        }
    };

    if let Ok(entries) = fs::read_dir("/sys/class/thermal") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with("thermal_zone") {
                check_file(&entry.path().join("temp"));
            }
        }
    }

    if let Ok(entries) = fs::read_dir("/sys/class/hwmon") {
        for entry in entries.flatten() {
            if let Ok(files) = fs::read_dir(entry.path()) {
                for f in files.flatten() {
                    let fname = f.file_name().to_string_lossy().into_owned();
                    if fname.starts_with("temp") && fname.ends_with("_input") {
                        check_file(&f.path());
                    }
                }
            }
        }
    }

    max_c
}

/// Read total EDAC correctable (`ce_count`) and uncorrectable (`ue_count`) counters.
pub fn read_edac_counters() -> (u64, u64) {
    let mut ce = 0u64;
    let mut ue = 0u64;
    if let Ok(entries) = fs::read_dir("/sys/devices/system/edac/mc") {
        for entry in entries.flatten() {
            if !entry.file_name().to_string_lossy().starts_with("mc") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(entry.path().join("ce_count")) {
                ce += raw.trim().parse::<u64>().unwrap_or(0);
            }
            if let Ok(raw) = fs::read_to_string(entry.path().join("ue_count")) {
                ue += raw.trim().parse::<u64>().unwrap_or(0);
            }
        }
    }
    (ce, ue)
}

/// Compute target RAM in MiB for memory stress tools (~90% of available RAM, leaving >= 128 MiB).
pub fn compute_target_ram_mb() -> u64 {
    let mut avail_kb = 0u64;
    let mut free_kb = 0u64;
    if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("MemFree:") {
                free_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
            }
        }
    }
    let effective_kb = if avail_kb > 0 {
        avail_kb
    } else if free_kb > 0 {
        free_kb
    } else {
        262_144
    };
    let avail_mb = effective_kb / 1024;
    let mut target_mb = (avail_mb * 90) / 100;
    let max_safe = avail_mb.saturating_sub(128).max(64);
    if target_mb > max_safe {
        target_mb = max_safe;
    }
    target_mb.max(64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_DMIDECODE_A: &str = r#"
Handle 0x0010, DMI type 17, 92 bytes
Memory Device
	Total Width: 64 bits
	Size: 32 GB
	Locator: DIMM_A2
	Serial Number: 00001234

Handle 0x0011, DMI type 17, 92 bytes
Memory Device
	Size: No Module Installed
	Locator: DIMM_B1
	Serial Number: Not Specified

Handle 0x0012, DMI type 17, 92 bytes
Memory Device
	Total Width: 64 bits
	Size: 32 GB
	Locator: DIMM_B2
	Serial Number: 00005678
"#;

    const SAMPLE_DMIDECODE_SWAPPED_DIMM: &str = r#"
Handle 0x0010, DMI type 17, 92 bytes
Memory Device
	Total Width: 64 bits
	Size: 32 GB
	Locator: DIMM_A2
	Serial Number: 00001234

Handle 0x0012, DMI type 17, 92 bytes
Memory Device
	Total Width: 64 bits
	Size: 32 GB
	Locator: DIMM_B2
	Serial Number: 00009999
"#;

    #[test]
    fn dmidecode_parsing_and_dimm_swap_changes_machine_hash() {
        let (count_a, sizes_a, serials_a) = parse_dmidecode_memory(SAMPLE_DMIDECODE_A);
        assert_eq!(count_a, 2);
        assert_eq!(sizes_a, vec!["32 GB", "32 GB"]);
        assert_eq!(serials_a, vec!["00001234", "00005678"]);

        let (count_b, sizes_b, serials_b) = parse_dmidecode_memory(SAMPLE_DMIDECODE_SWAPPED_DIMM);
        assert_eq!(count_b, 2);
        assert_eq!(serials_b, vec!["00001234", "00009999"]);

        let base = HardwareInfo {
            product_uuid: "11111111-2222-3333-4444-555555555555".to_string(),
            board_serial: "MB-001".to_string(),
            board_name: "X670E-PRO".to_string(),
            cpu_model: "AMD Ryzen 9 9950X".to_string(),
            dimm_count: count_a,
            dimm_sizes: sizes_a,
            dimm_serials: serials_a,
            pci_gpus: vec!["VGA compatible controller: NVIDIA RTX".to_string()],
            ..HardwareInfo::default()
        };
        let hash_a = base.compute_hash();
        assert_eq!(hash_a.len(), 12);

        let mut swapped = base.clone();
        swapped.dimm_count = count_b;
        swapped.dimm_sizes = sizes_b;
        swapped.dimm_serials = serials_b;
        let hash_b = swapped.compute_hash();
        assert_ne!(
            hash_a, hash_b,
            "Swapping a single DIMM must change MACHINE_HASH"
        );

        // Changing DIMM size alone (even without serials) must also change MACHINE_HASH.
        let mut diff_size = base;
        diff_size.dimm_serials.clear();
        let hash_no_serial_64 = diff_size.compute_hash();
        diff_size.dimm_sizes = vec!["16 GB".to_string(), "32 GB".to_string()];
        let hash_no_serial_48 = diff_size.compute_hash();
        assert_ne!(hash_no_serial_64, hash_no_serial_48);
    }
}
