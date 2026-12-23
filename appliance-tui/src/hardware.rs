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

/// Highest reading of the CPU thermal zones, plus every other valid zone as a labelled reading.
fn read_thermal_zones(root: &Path) -> (Option<i32>, Vec<TempSensorReading>) {
    let mut cpu_max: Option<i32> = None;
    let mut others = Vec::new();
    for zone in sorted_dirs(root, "thermal_zone") {
        let ztype = read_trimmed(&zone.join("type")).unwrap_or_default();
        let lower = ztype.to_ascii_lowercase();
        let is_cpu_zone =
            lower.contains("x86_pkg_temp") || lower.contains("cpu") || lower.contains("coretemp");
        let Some(c) = read_temp_c(&zone.join("temp"), is_cpu_zone) else {
            continue;
        };
        if is_cpu_zone {
            cpu_max = cpu_max.max(Some(c));
        } else {
            others.push(TempSensorReading {
                device: "thermal".to_string(),
                label: if ztype.is_empty() {
                    "zone".to_string()
                } else {
                    ztype
                },
                temp_c: c,
            });
        }
    }
    (cpu_max, others)
}

fn read_trimmed(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let text = raw.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Read a millidegree file. Unconnected Super I/O pins report 1 C or less, or 115 C and more
/// (e.g. `nct6775` AUXTIN at 121-127 C), so those values are valid only for CPU sensors.
fn read_temp_c(path: &Path, is_cpu: bool) -> Option<i32> {
    let c = read_trimmed(path)?.parse::<i32>().ok()? / 1000;
    let limit = if is_cpu { 125 } else { 115 };
    (c > 1 && c < limit).then_some(c)
}

fn sorted_dirs(root: &Path, prefix: &str) -> Vec<std::path::PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs: Vec<std::path::PathBuf> = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
        .map(|e| e.path())
        .collect();
    dirs.sort();
    dirs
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
    /// Highest reading of a real CPU sensor. Never a fallback from another device.
    pub cpu_temp_c: Option<i32>,
    /// Hottest other sensor, set only when the machine has no CPU sensor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_temp: Option<TempSensorReading>,
    pub ram_used_mb: u64,
    pub ram_total_mb: u64,
    pub ram_usage_pct: u8,
    pub edac_ce: u64,
    pub edac_ue: u64,
    pub temps: Vec<TempSensorReading>,
    pub fans: Vec<FanReading>,
    pub disks: Vec<DiskIoReading>,
}

impl TempSensorReading {
    /// Short name of the measured part, for labels that must not suggest a CPU reading.
    pub fn part_name(&self) -> &str {
        match self.device.as_str() {
            "nvme" => "NVMe",
            "drivetemp" => "Disk",
            "jc42" | "spd5118" => "RAM",
            "amdgpu" | "nouveau" | "radeon" | "i915" | "xe" => "GPU",
            "thermal" => &self.label,
            other => other,
        }
    }
}

/// Energy counter of one CPU package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RaplCounter {
    energy_uj: u64,
    /// The counter returns to 0 after this value.
    max_uj: Option<u64>,
}

type RaplCounters = std::collections::BTreeMap<String, RaplCounter>;

/// A fan input: hwmon directory name and `fanN` stem.
type FanKey = (String, String);

/// Fans that turned at least once since boot. Every run starts a new sampler, so this set is
/// shared: a fan that stalls between two runs must stay visible.
static SEEN_FANS: std::sync::Mutex<std::collections::BTreeSet<FanKey>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Stateful sampler that computes CPU%, RAPL power (W), and disk throughput (KB/s) deltas.
pub struct TelemetrySampler {
    prev_cpu: Option<(u64, u64)>,
    prev_rapl: (RaplCounters, std::time::Instant),
    prev_disks: std::collections::HashMap<String, (u64, u64)>,
    prev_disk_time: Option<std::time::Instant>,
}

impl TelemetrySampler {
    pub fn new() -> Self {
        Self {
            prev_cpu: read_cpu_stat_totals(),
            prev_rapl: (
                read_rapl_counters(Path::new(POWERCAP_ROOT)),
                std::time::Instant::now(),
            ),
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

        let rapl = read_rapl_counters(Path::new(POWERCAP_ROOT));
        let (prev_rapl, prev_t) = std::mem::replace(&mut self.prev_rapl, (rapl, now));
        let cpu_power_w = rapl_power_w(
            &prev_rapl,
            &self.prev_rapl.0,
            now.duration_since(prev_t).as_secs_f64(),
        );

        let cpu_freq_mhz = read_cpu_avg_freq_mhz();
        let (ram_used_mb, ram_total_mb, ram_usage_pct) = read_mem_usage_mb();
        let (edac_ce, edac_ue) = read_edac_counters();
        let sensors = read_sensors(
            Path::new("/sys/class/hwmon"),
            Path::new("/sys/class/thermal"),
            &mut SEEN_FANS.lock().unwrap_or_else(|e| e.into_inner()),
        );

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
            cpu_temp_c: sensors.cpu_temp_c,
            fallback_temp: sensors.fallback_temp,
            ram_used_mb,
            ram_total_mb,
            ram_usage_pct,
            edac_ce,
            edac_ue,
            temps: sensors.temps,
            fans: sensors.fans,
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

const POWERCAP_ROOT: &str = "/sys/class/powercap";

/// Read the energy counter of every CPU package.
///
/// Only top-level `intel-rapl:N` zones named `package-*` count. Subzones (`intel-rapl:N:M`) and
/// the platform-wide `psys` zone overlap the packages, and `intel-rapl-mmio` repeats them.
fn read_rapl_counters(root: &Path) -> RaplCounters {
    let mut counters = RaplCounters::new();
    for zone in sorted_dirs(root, "intel-rapl:") {
        let id = zone
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let is_package = id.matches(':').count() == 1
            && read_trimmed(&zone.join("name")).is_some_and(|name| name.starts_with("package"));
        if !is_package {
            continue;
        }
        let read_uj = |file: &str| read_trimmed(&zone.join(file))?.parse::<u64>().ok();
        if let Some(energy_uj) = read_uj("energy_uj") {
            let max_uj = read_uj("max_energy_range_uj");
            counters.insert(id, RaplCounter { energy_uj, max_uj });
        }
    }
    counters
}

/// Total power of all packages. A package without a usable delta gives no total, because a
/// partial sum would look like a real, lower reading.
fn rapl_power_w(prev: &RaplCounters, cur: &RaplCounters, dt_secs: f64) -> Option<u32> {
    if cur.is_empty() || dt_secs <= 0.05 {
        return None;
    }
    let mut total_uj = 0u64;
    for (id, now) in cur {
        let before = prev.get(id)?;
        let delta = match now.energy_uj.checked_sub(before.energy_uj) {
            Some(delta) => delta,
            None => now.max_uj?.checked_sub(before.energy_uj)? + now.energy_uj,
        };
        if delta as f64 / 1_000_000.0 / dt_secs >= 2000.0 {
            return None;
        }
        total_uj += delta;
    }
    let watts = total_uj as f64 / 1_000_000.0 / dt_secs;
    (watts > 0.0).then(|| watts.round() as u32)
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

#[derive(Debug, Default)]
struct SensorReadings {
    cpu_temp_c: Option<i32>,
    fallback_temp: Option<TempSensorReading>,
    temps: Vec<TempSensorReading>,
    fans: Vec<FanReading>,
}

/// Read all temperature and fan sensors. `seen_fans` holds the fans that turned before: a fan in
/// this set stays in the result at 0 RPM. Other 0 RPM inputs are headers with no fan.
fn read_sensors(
    hwmon_root: &Path,
    thermal_root: &Path,
    seen_fans: &mut std::collections::BTreeSet<FanKey>,
) -> SensorReadings {
    let mut out = SensorReadings::default();
    let mut other_temps = Vec::new();

    for hwmon_dir in sorted_dirs(hwmon_root, "hwmon") {
        let dir_name = hwmon_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let chip = read_trimmed(&hwmon_dir.join("name")).unwrap_or_else(|| "hwmon".to_string());
        let is_cpu_chip = matches!(
            chip.to_ascii_lowercase().as_str(),
            "coretemp" | "k10temp" | "zenpower" | "cpu_thermal" | "soc_thermal"
        );

        let Ok(files) = fs::read_dir(&hwmon_dir) else {
            continue;
        };
        let mut stems: Vec<String> = files
            .flatten()
            .filter_map(|f| {
                let name = f.file_name().to_string_lossy().into_owned();
                name.strip_suffix("_input").map(str::to_string)
            })
            .collect();
        stems.sort();

        for stem in stems {
            let input = hwmon_dir.join(format!("{stem}_input"));
            let label = || {
                read_trimmed(&hwmon_dir.join(format!("{stem}_label")))
                    .unwrap_or_else(|| stem.clone())
            };
            if stem.starts_with("temp") {
                let Some(temp_c) = read_temp_c(&input, is_cpu_chip) else {
                    continue;
                };
                let reading = TempSensorReading {
                    device: chip.clone(),
                    label: label(),
                    temp_c,
                };
                if is_cpu_chip {
                    out.cpu_temp_c = out.cpu_temp_c.max(Some(temp_c));
                } else {
                    other_temps.push(reading.clone());
                }
                out.temps.push(reading);
            } else if stem.starts_with("fan") {
                let Some(rpm) = read_trimmed(&input).and_then(|raw| raw.parse::<u32>().ok()) else {
                    continue;
                };
                let key = (dir_name.clone(), stem.clone());
                if rpm >= 25_000 || (rpm == 0 && !seen_fans.contains(&key)) {
                    continue;
                }
                seen_fans.insert(key);
                out.fans.push(FanReading {
                    device: chip.clone(),
                    label: label(),
                    rpm,
                });
            }
        }
    }

    if out.cpu_temp_c.is_none() {
        let (cpu_zone, zones) = read_thermal_zones(thermal_root);
        out.cpu_temp_c = cpu_zone;
        other_temps.extend(zones);
    }
    if out.cpu_temp_c.is_none() {
        out.fallback_temp = other_temps.into_iter().max_by_key(|t| t.temp_c);
    }
    out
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

    /// Fake sysfs tree. Each entry is a relative file path and its content.
    fn fake_sysfs(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("burnstick-hw-{name}-{nanos}"));
        for (path, content) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        root
    }

    #[test]
    fn stalled_fan_stays_visible_and_ssd_is_not_reported_as_cpu() {
        let root = fake_sysfs(
            "sensors",
            &[
                ("hwmon/hwmon0/name", "nvme\n"),
                ("hwmon/hwmon0/temp1_input", "48850\n"),
                ("hwmon/hwmon0/temp1_label", "Composite\n"),
                ("hwmon/hwmon1/name", "nct6775\n"),
                ("hwmon/hwmon1/fan1_input", "1200\n"),
                ("hwmon/hwmon1/fan2_input", "0\n"),
                // Unconnected thermistor pin.
                ("hwmon/hwmon1/temp1_input", "127000\n"),
            ],
        );
        let mut seen = std::collections::BTreeSet::new();
        let mut read = || read_sensors(&root.join("hwmon"), &root.join("thermal"), &mut seen);

        let first = read();
        assert_eq!(first.cpu_temp_c, None);
        let fallback = first
            .fallback_temp
            .as_ref()
            .expect("the NVMe sensor is the fallback");
        assert_eq!((fallback.part_name(), fallback.temp_c), ("NVMe", 48));
        assert_eq!(first.temps.len(), 1);
        // fan2 never turned, so it is an empty header.
        let fans = |r: &SensorReadings| -> Vec<(String, u32)> {
            r.fans.iter().map(|f| (f.label.clone(), f.rpm)).collect()
        };
        assert_eq!(fans(&first), [("fan1".to_string(), 1200)]);

        fs::write(root.join("hwmon/hwmon1/fan1_input"), "0\n").unwrap();
        assert_eq!(fans(&read()), [("fan1".to_string(), 0)]);

        // A real CPU sensor replaces the fallback.
        fs::create_dir_all(root.join("thermal/thermal_zone0")).unwrap();
        fs::write(root.join("thermal/thermal_zone0/type"), "x86_pkg_temp\n").unwrap();
        fs::write(root.join("thermal/thermal_zone0/temp"), "61000\n").unwrap();
        let with_cpu = read();
        assert_eq!(with_cpu.cpu_temp_c, Some(61));
        assert_eq!(with_cpu.fallback_temp, None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rapl_power_sums_every_cpu_package_once() {
        let root = fake_sysfs(
            "rapl",
            &[
                ("intel-rapl:0/name", "package-0\n"),
                ("intel-rapl:0/energy_uj", "1000000\n"),
                ("intel-rapl:0/max_energy_range_uj", "500000000\n"),
                ("intel-rapl:0:0/name", "core\n"),
                ("intel-rapl:0:0/energy_uj", "7\n"),
                ("intel-rapl:1/name", "package-1\n"),
                ("intel-rapl:1/energy_uj", "499000000\n"),
                ("intel-rapl:1/max_energy_range_uj", "500000000\n"),
                ("intel-rapl:2/name", "psys\n"),
                ("intel-rapl:2/energy_uj", "7\n"),
                ("intel-rapl-mmio:0/name", "package-0\n"),
                ("intel-rapl-mmio:0/energy_uj", "7\n"),
            ],
        );
        let before = read_rapl_counters(&root);
        assert_eq!(
            before.keys().collect::<Vec<_>>(),
            ["intel-rapl:0", "intel-rapl:1"]
        );

        // Package 0 uses 200 J. Package 1 uses 100 J and its counter wraps.
        fs::write(root.join("intel-rapl:0/energy_uj"), "201000000\n").unwrap();
        fs::write(root.join("intel-rapl:1/energy_uj"), "99000000\n").unwrap();
        let after = read_rapl_counters(&root);
        assert_eq!(rapl_power_w(&before, &after, 2.0), Some(150));

        // A package with no earlier sample gives no total instead of a low one.
        let mut partial = before;
        partial.remove("intel-rapl:1");
        assert_eq!(rapl_power_w(&partial, &after, 2.0), None);
        fs::remove_dir_all(root).unwrap();
    }
}
