use crate::time_util::utc_iso8601_now;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DimmInfo {
    #[serde(default)]
    pub locator: String,
    #[serde(default)]
    pub bank_locator: String,
    #[serde(default)]
    pub manufacturer: String,
    #[serde(default)]
    pub part_number: String,
    #[serde(default)]
    pub serial: String,
    #[serde(default)]
    pub size: String,
    #[serde(default)]
    pub speed: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CpuInfo {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub socket: String,
    #[serde(default)]
    pub serial: String,
    #[serde(default)]
    pub processor_id: String,
    #[serde(default)]
    pub cores: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BoardInfo {
    #[serde(default)]
    pub vendor: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub serial: String,
    #[serde(default)]
    pub bios_version: String,
    #[serde(default)]
    pub product_uuid: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ComponentInventory {
    #[serde(default)]
    pub board: BoardInfo,
    #[serde(default)]
    pub cpu: CpuInfo,
    #[serde(default)]
    pub dimms: Vec<DimmInfo>,
    #[serde(default)]
    pub gpus: Vec<String>,
}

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
    #[serde(default)]
    pub components: ComponentInventory,
    pub first_seen: String,
    pub last_seen: String,
}

impl HardwareInfo {
    /// Compute deterministic 12-character hex `MACHINE_HASH` from DMI, CPU, DIMMs, and GPUs.
    /// Swapping even a single DIMM (serial, part number, size, or slot) changes the hash.
    pub fn compute_hash(&self) -> String {
        let mut sizes = self.dimm_sizes.clone();
        sizes.sort();
        let mut serials = self.dimm_serials.clone();
        serials.sort();
        let mut dimm_details: Vec<String> = self
            .components
            .dimms
            .iter()
            .map(|d| format!("{}|{}|{}|{}", d.locator, d.part_number, d.serial, d.size))
            .collect();
        dimm_details.sort();
        let mut gpus = self.pci_gpus.clone();
        gpus.sort();

        let canonical = format!(
            "product_uuid={}\nboard_serial={}\nboard_name={}\ncpu_model={}\ndimm_count={}\ndimm_sizes={}\ndimm_serials={}\ndimm_details={}\npci_gpus={}\n",
            self.product_uuid,
            self.board_serial,
            self.board_name,
            self.cpu_model,
            self.dimm_count,
            sizes.join(","),
            serials.join(","),
            dimm_details.join(","),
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

fn clean_dmi_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    let ignored = matches!(
        lower.as_str(),
        "not specified"
            | "none"
            | "unknown"
            | "no dimm"
            | "00000000"
            | "to be filled by o.e.m."
            | "default string"
            | "n/a"
            | "not present"
            | "no module installed"
    );
    if ignored {
        String::new()
    } else {
        trimmed.to_string()
    }
}

/// Parse `dmidecode -t memory` output into detailed [`DimmInfo`] entries for every populated slot.
pub fn parse_dmidecode_dimms(output: &str) -> Vec<DimmInfo> {
    let mut dimms = Vec::new();
    let mut in_device = false;
    let mut current_size: Option<String> = None;
    let mut current = DimmInfo::default();
    let mut configured_speed = String::new();

    let flush = |in_dev: bool,
                 cur_size: &mut Option<String>,
                 cur: &mut DimmInfo,
                 cfg_speed: &mut String,
                 out: &mut Vec<DimmInfo>| {
        if in_dev {
            if let Some(sz) = cur_size.take() {
                cur.size = sz;
                if cur.speed.is_empty() && !cfg_speed.is_empty() {
                    cur.speed = std::mem::take(cfg_speed);
                }
                out.push(std::mem::take(cur));
            }
        }
        *cur = DimmInfo::default();
        cfg_speed.clear();
    };

    for line in output.lines() {
        if line.starts_with("Memory Device") {
            flush(
                in_device,
                &mut current_size,
                &mut current,
                &mut configured_speed,
                &mut dimms,
            );
            in_device = true;
            continue;
        }
        if line.trim().is_empty() {
            flush(
                in_device,
                &mut current_size,
                &mut current,
                &mut configured_speed,
                &mut dimms,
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
        } else if let Some(rest) = trimmed.strip_prefix("Locator:") {
            current.locator = clean_dmi_value(rest);
        } else if let Some(rest) = trimmed.strip_prefix("Bank Locator:") {
            current.bank_locator = clean_dmi_value(rest);
        } else if let Some(rest) = trimmed.strip_prefix("Manufacturer:") {
            current.manufacturer = clean_dmi_value(rest);
        } else if let Some(rest) = trimmed.strip_prefix("Part Number:") {
            current.part_number = clean_dmi_value(rest);
        } else if let Some(rest) = trimmed.strip_prefix("Serial Number:") {
            current.serial = clean_dmi_value(rest);
        } else if let Some(rest) = trimmed.strip_prefix("Speed:") {
            current.speed = clean_dmi_value(rest);
        } else if let Some(rest) = trimmed.strip_prefix("Configured Memory Speed:") {
            configured_speed = clean_dmi_value(rest);
        }
    }

    flush(
        in_device,
        &mut current_size,
        &mut current,
        &mut configured_speed,
        &mut dimms,
    );

    dimms
}

/// Parse `dmidecode -t memory` output into `(dimm_count, dimm_sizes, dimm_serials)`.
#[cfg(test)]
pub fn parse_dmidecode_memory(output: &str) -> (u32, Vec<String>, Vec<String>) {
    let dimms = parse_dmidecode_dimms(output);
    let dimm_count = dimms.len() as u32;
    let mut sizes: Vec<String> = dimms.iter().map(|d| d.size.clone()).collect();
    let mut serials: Vec<String> = dimms
        .iter()
        .filter(|d| !d.serial.is_empty())
        .map(|d| d.serial.clone())
        .collect();
    sizes.sort();
    serials.sort();
    (dimm_count, sizes, serials)
}

/// Parse `dmidecode -t processor` output into [`CpuInfo`] for the first populated processor.
pub fn parse_dmidecode_processor(output: &str) -> CpuInfo {
    let mut best: Option<CpuInfo> = None;
    let mut in_proc = false;
    let mut populated = true;
    let mut cur = CpuInfo::default();

    let flush = |in_p: bool, is_pop: bool, current: &mut CpuInfo, chosen: &mut Option<CpuInfo>| {
        if in_p && is_pop {
            let has_data = !current.model.is_empty()
                || !current.socket.is_empty()
                || !current.serial.is_empty()
                || !current.processor_id.is_empty();
            if has_data && chosen.is_none() {
                *chosen = Some(std::mem::take(current));
            }
        }
        *current = CpuInfo::default();
    };

    for line in output.lines() {
        if line.starts_with("Processor Information") {
            flush(in_proc, populated, &mut cur, &mut best);
            in_proc = true;
            populated = true;
            continue;
        }
        if line.trim().is_empty() {
            flush(in_proc, populated, &mut cur, &mut best);
            in_proc = false;
            populated = true;
            continue;
        }
        if !in_proc {
            continue;
        }
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Status:") {
            if rest.to_ascii_lowercase().contains("unpopulated") {
                populated = false;
            }
        } else if let Some(rest) = trimmed.strip_prefix("Socket Designation:") {
            cur.socket = clean_dmi_value(rest);
        } else if let Some(rest) = trimmed.strip_prefix("Version:") {
            cur.model = clean_dmi_value(rest);
        } else if let Some(rest) = trimmed.strip_prefix("Serial Number:") {
            cur.serial = clean_dmi_value(rest);
        } else if let Some(rest) = trimmed.strip_prefix("ID:") {
            cur.processor_id = clean_dmi_value(rest);
        }
    }

    flush(in_proc, populated, &mut cur, &mut best);
    best.unwrap_or_default()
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
    let mut dmi_cpu = CpuInfo::default();
    if let Ok(out) = Command::new("dmidecode").args(["-t", "processor"]).output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            dmi_cpu = parse_dmidecode_processor(&text);
        }
    }
    if hw.cpu_model.is_empty() && !dmi_cpu.model.is_empty() {
        hw.cpu_model = dmi_cpu.model.clone();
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

    let mut dimms = Vec::new();
    if let Ok(out) = Command::new("dmidecode").args(["-t", "memory"]).output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            dimms = parse_dmidecode_dimms(&text);
            hw.dimm_count = dimms.len() as u32;
            let mut sizes: Vec<String> = dimms.iter().map(|d| d.size.clone()).collect();
            let mut serials: Vec<String> = dimms
                .iter()
                .filter(|d| !d.serial.is_empty())
                .map(|d| d.serial.clone())
                .collect();
            sizes.sort();
            serials.sort();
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

    hw.components = ComponentInventory {
        board: BoardInfo {
            vendor: hw.board_vendor.clone(),
            name: hw.board_name.clone(),
            serial: clean_dmi_value(&hw.board_serial),
            bios_version: hw.bios_version.clone(),
            product_uuid: hw.product_uuid.clone(),
        },
        cpu: CpuInfo {
            model: hw.cpu_model.clone(),
            socket: dmi_cpu.socket,
            serial: dmi_cpu.serial,
            processor_id: dmi_cpu.processor_id,
            cores: hw.cpu_cores,
        },
        dimms,
        gpus: hw.pci_gpus.clone(),
    };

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
/// Read the highest valid CPU temperature in degrees Celsius.
///
/// Prefers real CPU thermal drivers (`coretemp`, `k10temp`, `zenpower`, `x86_pkg_temp`, etc.)
/// so floating/unconnected motherboard Super I/O thermistor pins (e.g. `nct6775` AUXTIN
/// reading 121-127 C) never pollute the display. Falls back to other sensors only when no
/// CPU sensor is present, filtering out disconnected/bogus readings (>= 115 C).
pub fn read_max_temp_c() -> Option<i32> {
    let mut cpu_max_c: Option<i32> = None;
    let mut fallback_max_c: Option<i32> = None;

    let read_millic = |path: &Path| -> Option<i32> {
        let raw = fs::read_to_string(path).ok()?;
        let milli = raw.trim().parse::<i32>().ok()?;
        if milli > 1_000 && milli < 125_000 {
            Some(milli / 1000)
        } else {
            None
        }
    };

    if let Ok(entries) = fs::read_dir("/sys/class/hwmon") {
        for entry in entries.flatten() {
            let hwmon_dir = entry.path();
            let chip_name = fs::read_to_string(hwmon_dir.join("name"))
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let is_cpu_chip = matches!(
                chip_name.as_str(),
                "coretemp" | "k10temp" | "zenpower" | "cpu_thermal" | "soc_thermal" | "acpitz"
            ) && chip_name != "acpitz";

            if let Ok(files) = fs::read_dir(&hwmon_dir) {
                for f in files.flatten() {
                    let fname = f.file_name().to_string_lossy().into_owned();
                    if fname.starts_with("temp") && fname.ends_with("_input") {
                        if let Some(c) = read_millic(&f.path()) {
                            if is_cpu_chip {
                                cpu_max_c = Some(cpu_max_c.map_or(c, |prev| prev.max(c)));
                            } else if c < 115 {
                                fallback_max_c = Some(fallback_max_c.map_or(c, |prev| prev.max(c)));
                            }
                        }
                    }
                }
            }
        }
    }

    if let Ok(entries) = fs::read_dir("/sys/class/thermal") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().starts_with("thermal_zone") {
                continue;
            }
            let zdir = entry.path();
            let ztype = fs::read_to_string(zdir.join("type"))
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let is_cpu_zone = ztype.contains("x86_pkg_temp")
                || ztype.contains("cpu")
                || ztype == "tcpu"
                || ztype.contains("coretemp");

            if let Some(c) = read_millic(&zdir.join("temp")) {
                if is_cpu_zone {
                    cpu_max_c = Some(cpu_max_c.map_or(c, |prev| prev.max(c)));
                } else if c < 115 {
                    fallback_max_c = Some(fallback_max_c.map_or(c, |prev| prev.max(c)));
                }
            }
        }
    }

    cpu_max_c.or(fallback_max_c)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TempSensorReading {
    pub device: String,
    pub label: String,
    pub temp_c: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanReading {
    pub device: String,
    pub label: String,
    pub rpm: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskIoReading {
    pub device: String,
    pub read_kbps: u64,
    pub write_kbps: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SystemTelemetry {
    pub cpu_usage_pct: Option<u8>,
    pub cpu_freq_mhz: Option<u32>,
    pub cpu_power_w: Option<u32>,
    pub cpu_temp_c: Option<i32>,
    pub ram_used_mb: u64,
    pub ram_total_mb: u64,
    pub ram_usage_pct: u8,
    pub edac_ce: u64,
    pub edac_ue: u64,
    pub temps: Vec<TempSensorReading>,
    pub fans: Vec<FanReading>,
    pub disks: Vec<DiskIoReading>,
}

/// Stateful sampler that computes CPU%, RAPL power (W), and disk throughput (KB/s) deltas.
pub struct TelemetrySampler {
    prev_cpu: Option<(u64, u64)>,
    prev_rapl: Option<(u64, std::time::Instant)>,
    prev_disks: std::collections::HashMap<String, (u64, u64)>,
    prev_disk_time: Option<std::time::Instant>,
}

impl TelemetrySampler {
    pub fn new() -> Self {
        Self {
            prev_cpu: read_cpu_stat_totals(),
            prev_rapl: read_rapl_energy_uj().map(|e| (e, std::time::Instant::now())),
            prev_disks: read_disk_sectors(),
            prev_disk_time: Some(std::time::Instant::now()),
        }
    }

    pub fn sample(&mut self) -> SystemTelemetry {
        let now = std::time::Instant::now();

        let cpu_usage_pct = read_cpu_stat_totals().and_then(|(idle, total)| {
            let prev = self.prev_cpu.replace((idle, total))?;
            let d_total = total.saturating_sub(prev.1);
            let d_idle = idle.saturating_sub(prev.0);
            if d_total == 0 {
                return None;
            }
            let busy = d_total.saturating_sub(d_idle);
            Some(((busy * 100) / d_total).min(100) as u8)
        });

        let cpu_power_w = read_rapl_energy_uj().and_then(|uj| {
            let (prev_uj, prev_t) = self.prev_rapl.replace((uj, now))?;
            let dt = now.duration_since(prev_t).as_secs_f64();
            if dt <= 0.05 || uj < prev_uj {
                return None;
            }
            let watts = ((uj - prev_uj) as f64 / 1_000_000.0) / dt;
            if watts > 0.0 && watts < 2000.0 {
                Some(watts.round() as u32)
            } else {
                None
            }
        });

        let cpu_freq_mhz = read_cpu_avg_freq_mhz();
        let (ram_used_mb, ram_total_mb, ram_usage_pct) = read_mem_usage_mb();
        let (edac_ce, edac_ue) = read_edac_counters();
        let (cpu_temp_c, temps, fans) = read_all_hwmon_sensors();

        let cur_disks = read_disk_sectors();
        let mut disks = Vec::new();
        if let Some(prev_t) = self.prev_disk_time.replace(now) {
            let dt = now.duration_since(prev_t).as_secs_f64();
            if dt > 0.05 {
                let mut names: Vec<String> = cur_disks.keys().cloned().collect();
                names.sort();
                for name in names {
                    if let (Some(&(r_now, w_now)), Some(&(r_prev, w_prev))) =
                        (cur_disks.get(&name), self.prev_disks.get(&name))
                    {
                        let r_bytes = r_now.saturating_sub(r_prev) * 512;
                        let w_bytes = w_now.saturating_sub(w_prev) * 512;
                        let read_kbps = ((r_bytes as f64 / 1024.0) / dt).round() as u64;
                        let write_kbps = ((w_bytes as f64 / 1024.0) / dt).round() as u64;
                        disks.push(DiskIoReading {
                            device: name,
                            read_kbps,
                            write_kbps,
                        });
                    }
                }
            }
        }
        self.prev_disks = cur_disks;

        SystemTelemetry {
            cpu_usage_pct,
            cpu_freq_mhz,
            cpu_power_w,
            cpu_temp_c,
            ram_used_mb,
            ram_total_mb,
            ram_usage_pct,
            edac_ce,
            edac_ue,
            temps,
            fans,
            disks,
        }
    }
}

fn read_cpu_stat_totals() -> Option<(u64, u64)> {
    let raw = fs::read_to_string("/proc/stat").ok()?;
    let line = raw.lines().next()?;
    let mut parts = line.split_whitespace();
    if parts.next()? != "cpu" {
        return None;
    }
    let vals: Vec<u64> = parts.filter_map(|p| p.parse::<u64>().ok()).collect();
    if vals.len() < 4 {
        return None;
    }
    let idle = vals[3] + vals.get(4).copied().unwrap_or(0);
    let total: u64 = vals.iter().sum();
    Some((idle, total))
}

fn read_cpu_avg_freq_mhz() -> Option<u32> {
    let mut sum_khz = 0u64;
    let mut count = 0u64;
    if let Ok(entries) = fs::read_dir("/sys/devices/system/cpu") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if !s.starts_with("cpu") || !s[3..].chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let path = entry.path().join("cpufreq/scaling_cur_freq");
            if let Ok(raw) = fs::read_to_string(path) {
                if let Ok(khz) = raw.trim().parse::<u64>() {
                    if khz > 0 {
                        sum_khz += khz;
                        count += 1;
                    }
                }
            }
        }
    }
    if let Some(avg_khz) = sum_khz.checked_div(count) {
        return Some((avg_khz / 1000) as u32);
    }
    if let Ok(cpuinfo) = fs::read_to_string("/proc/cpuinfo") {
        let mut sum_mhz = 0.0f64;
        let mut n = 0u64;
        for line in cpuinfo.lines() {
            if let Some(rest) = line.strip_prefix("cpu MHz") {
                if let Some((_, val)) = rest.split_once(':') {
                    if let Ok(mhz) = val.trim().parse::<f64>() {
                        sum_mhz += mhz;
                        n += 1;
                    }
                }
            }
        }
        if n > 0 {
            return Some((sum_mhz / n as f64).round() as u32);
        }
    }
    None
}

fn read_rapl_energy_uj() -> Option<u64> {
    let raw = fs::read_to_string("/sys/class/powercap/intel-rapl:0/energy_uj").ok()?;
    raw.trim().parse::<u64>().ok()
}

fn read_mem_usage_mb() -> (u64, u64, u8) {
    let Ok(raw) = fs::read_to_string("/proc/meminfo") else {
        return (0, 0, 0);
    };
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        }
    }
    let used_kb = total_kb.saturating_sub(avail_kb);
    let pct = (used_kb * 100)
        .checked_div(total_kb)
        .map_or(0, |p| p.min(100) as u8);
    (used_kb / 1024, total_kb / 1024, pct)
}

fn read_disk_sectors() -> std::collections::HashMap<String, (u64, u64)> {
    let mut map = std::collections::HashMap::new();
    let Ok(raw) = fs::read_to_string("/proc/diskstats") else {
        return map;
    };
    for line in raw.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 10 {
            continue;
        }
        let name = parts[2];
        // Include whole block devices (nvme0n1, sda, vda), skip partitions/loops/ram.
        let is_nvme_disk = name.starts_with("nvme") && !name.contains('p');
        let is_sd_or_vd = (name.starts_with("sd") || name.starts_with("vd"))
            && name.chars().last().is_some_and(|c| c.is_ascii_alphabetic());
        if !is_nvme_disk && !is_sd_or_vd {
            continue;
        }
        let read_sec = parts[5].parse::<u64>().unwrap_or(0);
        let write_sec = parts[9].parse::<u64>().unwrap_or(0);
        map.insert(name.to_string(), (read_sec, write_sec));
    }
    map
}

fn read_all_hwmon_sensors() -> (Option<i32>, Vec<TempSensorReading>, Vec<FanReading>) {
    let mut cpu_max: Option<i32> = None;
    let mut fallback_max: Option<i32> = None;
    let mut temps = Vec::new();
    let mut fans = Vec::new();

    if let Ok(entries) = fs::read_dir("/sys/class/hwmon") {
        let mut dirs: Vec<std::path::PathBuf> = entries.flatten().map(|e| e.path()).collect();
        dirs.sort();
        for hwmon_dir in dirs {
            let chip = fs::read_to_string(hwmon_dir.join("name"))
                .unwrap_or_else(|_| "hwmon".to_string())
                .trim()
                .to_string();
            let chip_lower = chip.to_ascii_lowercase();
            let is_cpu_chip = matches!(
                chip_lower.as_str(),
                "coretemp" | "k10temp" | "zenpower" | "cpu_thermal" | "soc_thermal"
            );

            let Ok(files) = fs::read_dir(&hwmon_dir) else {
                continue;
            };
            let mut fnames: Vec<String> = files
                .flatten()
                .map(|f| f.file_name().to_string_lossy().into_owned())
                .collect();
            fnames.sort();

            for fname in fnames {
                if let Some(stem) = fname.strip_suffix("_input") {
                    if stem.starts_with("temp") {
                        if let Ok(raw) = fs::read_to_string(hwmon_dir.join(&fname)) {
                            if let Ok(milli) = raw.trim().parse::<i32>() {
                                let c = milli / 1000;
                                // Skip invalid/unconnected sensors (<= 1 C or >= 115 C on non-CPU).
                                let valid = if is_cpu_chip {
                                    c > 1 && c < 125
                                } else {
                                    c > 1 && c < 115
                                };
                                if valid {
                                    if is_cpu_chip {
                                        cpu_max = Some(cpu_max.map_or(c, |p| p.max(c)));
                                    } else {
                                        fallback_max = Some(fallback_max.map_or(c, |p| p.max(c)));
                                    }
                                    let label =
                                        fs::read_to_string(hwmon_dir.join(format!("{stem}_label")))
                                            .ok()
                                            .map(|s| s.trim().to_string())
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or_else(|| stem.to_string());
                                    temps.push(TempSensorReading {
                                        device: chip.clone(),
                                        label,
                                        temp_c: c,
                                    });
                                }
                            }
                        }
                    } else if stem.starts_with("fan") {
                        if let Ok(raw) = fs::read_to_string(hwmon_dir.join(&fname)) {
                            if let Ok(rpm) = raw.trim().parse::<u32>() {
                                if rpm > 0 && rpm < 25_000 {
                                    let label =
                                        fs::read_to_string(hwmon_dir.join(format!("{stem}_label")))
                                            .ok()
                                            .map(|s| s.trim().to_string())
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or_else(|| stem.to_string());
                                    fans.push(FanReading {
                                        device: chip.clone(),
                                        label,
                                        rpm,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if cpu_max.is_none() {
        cpu_max = read_max_temp_c();
    }

    (cpu_max.or(fallback_max), temps, fans)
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

    const SAMPLE_DMIDECODE_DETAILED_MEM: &str = r#"
Handle 0x0010, DMI type 17, 92 bytes
Memory Device
	Total Width: 64 bits
	Size: 32 GB
	Locator: DIMM_A2
	Bank Locator: P0 CHANNEL A
	Speed: 6000 MT/s
	Manufacturer: Corsair
	Serial Number: 00001234
	Part Number: CMK64GX5M2B6000Z30  
	Configured Memory Speed: 6000 MT/s

Handle 0x0011, DMI type 17, 92 bytes
Memory Device
	Size: No Module Installed
	Locator: DIMM_B1
	Bank Locator: P0 CHANNEL B
	Manufacturer: Not Specified
	Serial Number: Not Specified
	Part Number: Not Specified

Handle 0x0012, DMI type 17, 92 bytes
Memory Device
	Total Width: 64 bits
	Size: 32 GB
	Locator: DIMM_B2
	Bank Locator: P0 CHANNEL B
	Speed: Unknown
	Manufacturer: Corsair
	Serial Number: 00005678
	Part Number: CMK64GX5M2B6000Z30
	Configured Memory Speed: 5600 MT/s
"#;

    const SAMPLE_DMIDECODE_PROCESSOR: &str = r#"
Handle 0x0003, DMI type 4, 48 bytes
Processor Information
	Socket Designation: CPU2
	Type: Central Processor
	Version: Not Specified
	Status: Unpopulated
	Serial Number: Not Specified

Handle 0x0004, DMI type 4, 48 bytes
Processor Information
	Socket Designation: AM5
	Type: Central Processor
	ID: 40 0F B4 00 FF FB 8B 17
	Version: AMD Ryzen 9 9950X 16-Core Processor
	Status: Populated, Enabled
	Serial Number: 9XY123456789
"#;

    #[test]
    fn dmidecode_detailed_dimms_and_processor_parsing() {
        let dimms = parse_dmidecode_dimms(SAMPLE_DMIDECODE_DETAILED_MEM);
        assert_eq!(dimms.len(), 2);
        assert_eq!(dimms[0].locator, "DIMM_A2");
        assert_eq!(dimms[0].bank_locator, "P0 CHANNEL A");
        assert_eq!(dimms[0].manufacturer, "Corsair");
        assert_eq!(dimms[0].part_number, "CMK64GX5M2B6000Z30");
        assert_eq!(dimms[0].serial, "00001234");
        assert_eq!(dimms[0].size, "32 GB");
        assert_eq!(dimms[0].speed, "6000 MT/s");

        assert_eq!(dimms[1].locator, "DIMM_B2");
        assert_eq!(dimms[1].serial, "00005678");
        assert_eq!(dimms[1].speed, "5600 MT/s");

        let cpu = parse_dmidecode_processor(SAMPLE_DMIDECODE_PROCESSOR);
        assert_eq!(cpu.socket, "AM5");
        assert_eq!(cpu.model, "AMD Ryzen 9 9950X 16-Core Processor");
        assert_eq!(cpu.serial, "9XY123456789");
        assert_eq!(cpu.processor_id, "40 0F B4 00 FF FB 8B 17");
    }

    #[test]
    fn moving_dimm_between_slots_or_changing_part_number_changes_hash() {
        let dimms = parse_dmidecode_dimms(SAMPLE_DMIDECODE_DETAILED_MEM);
        let base = HardwareInfo {
            product_uuid: "11111111-2222-3333-4444-555555555555".to_string(),
            board_serial: "MB-001".to_string(),
            board_name: "X670E-PRO".to_string(),
            cpu_model: "AMD Ryzen 9 9950X".to_string(),
            dimm_count: 2,
            dimm_sizes: vec!["32 GB".to_string(), "32 GB".to_string()],
            dimm_serials: vec!["00001234".to_string(), "00005678".to_string()],
            components: ComponentInventory {
                dimms,
                ..ComponentInventory::default()
            },
            ..HardwareInfo::default()
        };
        let hash_base = base.compute_hash();

        // Moving the same stick to a different DIMM slot must produce a distinct MACHINE_HASH.
        let mut moved = base.clone();
        moved.components.dimms[0].locator = "DIMM_A1".to_string();
        assert_ne!(hash_base, moved.compute_hash());

        // Changing part number alone must also produce a distinct MACHINE_HASH.
        let mut diff_part = base;
        diff_part.components.dimms[0].part_number = "F5-6000J3038F16G".to_string();
        assert_ne!(hash_base, diff_part.compute_hash());
    }
}
