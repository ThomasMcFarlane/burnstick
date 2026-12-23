use crate::gpt_fat::{GptTable, SliceIo};
use crate::sector_io::SectorIo;
use anyhow::{anyhow, Context, Result};
use fatfs::{FileSystem, FsOptions};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

/// Largest log file that is read. Longer files are cut off with a note.
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Total bytes read from one stick. This equals the size of the `BURNLOG` partition.
const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
/// Directory entries read from one directory, so that a damaged FAT chain cannot loop forever.
const MAX_DIR_ENTRIES: usize = 65_536;

/// Replace every control character, so that text from a disk cannot control the terminal or add
/// lines to a report.
pub fn sanitize_terminal(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .collect()
}

/// [`sanitize_terminal`] for multi-line text. Keeps tabs and line breaks.
fn sanitize_lines(text: &str) -> String {
    text.replace("\r\n", "\n")
        .chars()
        .map(|c| match c {
            '\n' | '\t' => c,
            // A bare carriage return would overwrite the line on a terminal.
            '\r' => '\n',
            c if c.is_control() => '\u{FFFD}',
            c => c,
        })
        .collect()
}

fn sanitize_json(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(text) => *text = sanitize_terminal(text),
        serde_json::Value::Array(items) => items.iter_mut().for_each(sanitize_json),
        serde_json::Value::Object(fields) => fields.values_mut().for_each(sanitize_json),
        _ => {}
    }
}

/// Parse JSON from a stick. JSON can hide control characters as `\u001b`, so the strings are cleaned
/// after decoding.
fn parse_json<T: DeserializeOwned>(text: &str) -> Option<T> {
    let mut value = serde_json::from_str(text).ok()?;
    sanitize_json(&mut value);
    serde_json::from_value(value).ok()
}

/// Reads untrusted files with a limit for each file and for the whole stick.
struct LimitedReader {
    remaining: u64,
}

impl LimitedReader {
    fn new() -> Self {
        Self {
            remaining: MAX_TOTAL_BYTES,
        }
    }

    /// Read raw text. JSON must stay unchanged until it is parsed.
    fn read_raw(&mut self, file: impl Read) -> Option<String> {
        let limit = self.remaining.min(MAX_FILE_BYTES);
        let mut bytes = Vec::new();
        file.take(limit + 1).read_to_end(&mut bytes).ok()?;
        let truncated = bytes.len() as u64 > limit;
        bytes.truncate(limit as usize);
        self.remaining -= bytes.len() as u64;
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        if truncated {
            text.push_str("\n[Burnstick stopped reading here: the file is too large]\n");
        }
        Some(text)
    }

    fn read_text(&mut self, file: impl Read) -> Option<String> {
        self.read_raw(file).map(|text| sanitize_lines(&text))
    }
}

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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MachineInfo {
    pub machine_hash: String,
    #[serde(default)]
    pub product_uuid: String,
    #[serde(default)]
    pub product_name: String,
    #[serde(default)]
    pub board_vendor: String,
    #[serde(default)]
    pub board_name: String,
    #[serde(default)]
    pub board_serial: String,
    #[serde(default)]
    pub bios_version: String,
    #[serde(default)]
    pub cpu_model: String,
    #[serde(default)]
    pub cpu_cores: u32,
    #[serde(default)]
    pub ram_total_mb: u64,
    #[serde(default)]
    pub dimm_count: u32,
    #[serde(default)]
    pub dimm_sizes: Vec<String>,
    #[serde(default)]
    pub dimm_serials: Vec<String>,
    #[serde(default)]
    pub pci_gpus: Vec<String>,
    #[serde(default)]
    pub components: ComponentInventory,
    #[serde(default)]
    pub first_seen: String,
    #[serde(default)]
    pub last_seen: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemtestResult {
    pub status: String,
    #[serde(default)]
    pub passes_completed: u32,
    #[serde(default)]
    pub error_count: u64,
    #[serde(default)]
    pub elapsed_secs: u64,
    #[serde(default)]
    pub first_err_addr: String,
    #[serde(default)]
    pub last_err_addr: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub detail: String,
}

impl MemtestResult {
    pub fn passed(&self) -> bool {
        self.status.eq_ignore_ascii_case("PASS") && self.error_count == 0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StageResult {
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub exit_code: i32,
    #[serde(default)]
    pub duration_secs: u64,
    #[serde(default)]
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunSummary {
    pub run_id: String,
    #[serde(default)]
    pub machine_hash: Option<String>,
    pub status: String,
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub after_memtest: bool,
    #[serde(default)]
    pub stages: Vec<StageResult>,
    #[serde(default)]
    pub failed_cores: Vec<u32>,
    #[serde(default)]
    pub edac_ce_count: u64,
    #[serde(default)]
    pub edac_ue_count: u64,
    #[serde(default)]
    pub mce_errors: u64,
    #[serde(default)]
    pub kernel_hw_errors: u64,
    #[serde(default)]
    pub memtest86plus: Option<MemtestResult>,
    #[serde(default)]
    pub components: ComponentInventory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FaultDomain {
    None,
    RamStick,
    CpuCore,
    ImcOrMotherboard,
    AbruptCrash,
    Unknown,
}

impl FaultDomain {
    pub fn label(&self) -> &'static str {
        match self {
            FaultDomain::None => "NONE (Hardware Healthy)",
            FaultDomain::RamStick => "RAM DIMM / Memory Stick",
            FaultDomain::CpuCore => "Single CPU Core",
            FaultDomain::ImcOrMotherboard => "CPU IMC / Motherboard / Power",
            FaultDomain::AbruptCrash => "Abrupt Hard Lockup / Kernel Panic",
            FaultDomain::Unknown => "Unclassified Hardware Failure",
        }
    }

    pub fn guidance(&self) -> &'static str {
        match self {
            FaultDomain::None => {
                "All stages passed with zero kernel MCE or EDAC errors."
            }
            FaultDomain::RamStick => {
                "Test one RAM stick at a time in the primary DIMM slot. Replace the failing stick or lower memory clock."
            }
            FaultDomain::CpuCore => {
                "A specific CPU core failed while memory passed. Check CPU cooling, core voltage, or RMA the processor."
            }
            FaultDomain::ImcOrMotherboard => {
                "Memory controller or multi-core stress failed. Check XMP/EXPO stability, VSoC/VDDQ voltages, BIOS version, and motherboard DIMM slots."
            }
            FaultDomain::AbruptCrash => {
                "The system halted or rebooted before completing the run. Inspect heartbeat.log for the exact failing stage and temperature."
            }
            FaultDomain::Unknown => {
                "Inspect the stage logs and kernel-mce-edac.log in the run directory for details."
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FaultAnalysis {
    pub passed: bool,
    pub domain: FaultDomain,
    pub reasons: Vec<String>,
}

/// A single telemetry sample parsed from `heartbeat.log`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeartbeatSample {
    pub timestamp: String,
    pub stage: String,
    pub max_temp_c: Option<f32>,
    pub edac_ce: u64,
    pub edac_ue: u64,
}

/// Complete structured report for a single burn-in run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunReport {
    pub run_id: String,
    pub summary: RunSummary,
    pub memtest: Option<MemtestResult>,
    pub heartbeat: Vec<HeartbeatSample>,
    pub hardware_txt: Option<String>,
    pub report_txt: Option<String>,
    pub stage_logs: Vec<(String, String)>,
}

/// Complete structured report for a machine and all of its recorded runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineReport {
    pub machine: MachineInfo,
    pub runs: Vec<RunReport>,
}

/// Reference to a single burn-in run in which a specific hardware component was tested.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ComponentRunRef {
    pub machine_hash: String,
    pub run_id: String,
    pub passed: bool,
    pub status: String,
    pub fault_domain: FaultDomain,
    pub slot: Option<String>,
}

/// Aggregated PASS/FAIL history for a specific hardware component serial across runs and machines.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ComponentHistory {
    pub kind: String,
    pub serial: String,
    pub label: String,
    pub passes: usize,
    pub fails: usize,
    pub runs: Vec<ComponentRunRef>,
}

struct ComponentSample {
    kind: String,
    serial: String,
    label: String,
    slot: Option<String>,
}

fn extract_run_components(machine: &MachineInfo, run: &RunReport) -> Vec<ComponentSample> {
    let mut out = Vec::new();
    let rc = &run.summary.components;
    let mc = &machine.components;

    // 1. Motherboard
    let board_serial = if !rc.board.serial.is_empty() {
        rc.board.serial.as_str()
    } else if !mc.board.serial.is_empty() {
        mc.board.serial.as_str()
    } else {
        machine.board_serial.as_str()
    };
    if !board_serial.is_empty() {
        let vendor = if !rc.board.vendor.is_empty() {
            rc.board.vendor.as_str()
        } else if !mc.board.vendor.is_empty() {
            mc.board.vendor.as_str()
        } else {
            machine.board_vendor.as_str()
        };
        let name = if !rc.board.name.is_empty() {
            rc.board.name.as_str()
        } else if !mc.board.name.is_empty() {
            mc.board.name.as_str()
        } else {
            machine.board_name.as_str()
        };
        let label = [vendor, name]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        out.push(ComponentSample {
            kind: "Motherboard".to_string(),
            serial: board_serial.to_string(),
            label: if label.is_empty() {
                "Motherboard".to_string()
            } else {
                label
            },
            slot: None,
        });
    }

    // 2. CPU
    let cpu = if !rc.cpu.serial.is_empty() || !rc.cpu.processor_id.is_empty() {
        &rc.cpu
    } else {
        &mc.cpu
    };
    let cpu_serial = if !cpu.serial.is_empty() {
        cpu.serial.as_str()
    } else {
        cpu.processor_id.as_str()
    };
    if !cpu_serial.is_empty() {
        let model = if !cpu.model.is_empty() {
            cpu.model.as_str()
        } else if !machine.cpu_model.is_empty() {
            machine.cpu_model.as_str()
        } else {
            "CPU"
        };
        out.push(ComponentSample {
            kind: "CPU".to_string(),
            serial: cpu_serial.to_string(),
            label: model.to_string(),
            slot: if cpu.socket.is_empty() {
                None
            } else {
                Some(cpu.socket.clone())
            },
        });
    }

    // 3. RAM DIMMs
    let dimms: &[DimmInfo] = if !rc.dimms.is_empty() {
        &rc.dimms
    } else {
        &mc.dimms
    };
    if !dimms.is_empty() {
        for dimm in dimms {
            if dimm.serial.is_empty() {
                continue;
            }
            let label = [
                dimm.manufacturer.as_str(),
                dimm.part_number.as_str(),
                dimm.size.as_str(),
                dimm.speed.as_str(),
            ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
            out.push(ComponentSample {
                kind: "RAM DIMM".to_string(),
                serial: dimm.serial.clone(),
                label: if label.is_empty() {
                    "RAM DIMM".to_string()
                } else {
                    label
                },
                slot: if dimm.locator.is_empty() {
                    None
                } else {
                    Some(dimm.locator.clone())
                },
            });
        }
    } else {
        for serial in &machine.dimm_serials {
            if serial.is_empty() {
                continue;
            }
            out.push(ComponentSample {
                kind: "RAM DIMM".to_string(),
                serial: serial.clone(),
                label: "RAM DIMM".to_string(),
                slot: None,
            });
        }
    }

    out
}

/// Build a serial-indexed PASS/FAIL history across every machine and run so callers
/// can track individual RAM DIMMs, CPUs, and motherboards across hardware swaps.
pub fn build_component_history(machines: &[MachineReport]) -> Vec<ComponentHistory> {
    let mut map: BTreeMap<(String, String), ComponentHistory> = BTreeMap::new();

    for report in machines {
        let machine_hash = report.machine.machine_hash.clone();
        for run in &report.runs {
            let is_incomplete = run.summary.status.eq_ignore_ascii_case("INCOMPLETE")
                && run.summary.stages.is_empty();
            let (passed, status, fault_domain) = if is_incomplete {
                (false, "INCOMPLETE".to_string(), FaultDomain::AbruptCrash)
            } else {
                let analysis = analyse_run_with_memtest(&run.summary, run.memtest.as_ref());
                (
                    analysis.passed,
                    if analysis.passed {
                        "PASS".to_string()
                    } else {
                        "FAIL".to_string()
                    },
                    analysis.domain,
                )
            };

            let mut seen_in_run: BTreeSet<(String, String)> = BTreeSet::new();
            for sample in extract_run_components(&report.machine, run) {
                let key = (sample.kind.clone(), sample.serial.clone());
                if !seen_in_run.insert(key.clone()) {
                    continue;
                }
                let entry = map.entry(key).or_insert_with(|| ComponentHistory {
                    kind: sample.kind.clone(),
                    serial: sample.serial.clone(),
                    label: sample.label.clone(),
                    passes: 0,
                    fails: 0,
                    runs: Vec::new(),
                });
                if (entry.label == entry.kind || entry.label.is_empty())
                    && !sample.label.is_empty()
                    && sample.label != sample.kind
                {
                    entry.label = sample.label;
                }
                if passed {
                    entry.passes += 1;
                } else {
                    entry.fails += 1;
                }
                entry.runs.push(ComponentRunRef {
                    machine_hash: machine_hash.clone(),
                    run_id: run.run_id.clone(),
                    passed,
                    status: status.clone(),
                    fault_domain,
                    slot: sample.slot,
                });
            }
        }
    }

    map.into_values().collect()
}

/// Parse one line from `heartbeat.log` into a [`HeartbeatSample`].
///
/// Expected format:
/// `2026-12-10T03:00:10Z stage=stressapptest max_temp=62C edac_ce=0 edac_ue=0`
pub fn parse_heartbeat_line(line: &str) -> Option<HeartbeatSample> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut parts = trimmed.split_whitespace();
    let timestamp = parts.next()?.to_string();

    let mut stage: Option<String> = None;
    let mut max_temp_c: Option<f32> = None;
    let mut edac_ce: u64 = 0;
    let mut edac_ue: u64 = 0;

    for token in parts {
        let Some((key, val)) = token.split_once('=') else {
            continue;
        };
        match key {
            "stage" => stage = Some(val.to_string()),
            "max_temp" => {
                let cleaned = val.trim_end_matches(['C', 'c']);
                if !cleaned.is_empty() && !cleaned.eq_ignore_ascii_case("n/a") {
                    if let Ok(temp) = cleaned.parse::<f32>() {
                        max_temp_c = Some(temp);
                    }
                }
            }
            "edac_ce" => {
                if let Ok(v) = val.parse::<u64>() {
                    edac_ce = v;
                }
            }
            "edac_ue" => {
                if let Ok(v) = val.parse::<u64>() {
                    edac_ue = v;
                }
            }
            _ => {}
        }
    }

    Some(HeartbeatSample {
        timestamp,
        stage: stage?,
        max_temp_c,
        edac_ce,
        edac_ue,
    })
}

/// Parse an entire `heartbeat.log` payload into chronological [`HeartbeatSample`] entries.
pub fn parse_heartbeat_log(content: &str) -> Vec<HeartbeatSample> {
    content.lines().filter_map(parse_heartbeat_line).collect()
}

/// Analyse a run summary (and optional standalone MemTest86+ result) and classify the most likely faulty hardware domain.
pub fn analyse_run_with_memtest(
    summary: &RunSummary,
    memtest_override: Option<&MemtestResult>,
) -> FaultAnalysis {
    let memtest = memtest_override.or(summary.memtest86plus.as_ref());
    let mut reasons = Vec::new();
    let mut failed_stages: Vec<&str> = Vec::new();

    for stage in &summary.stages {
        if stage.status.eq_ignore_ascii_case("FAIL") {
            failed_stages.push(&stage.name);
            reasons.push(format!(
                "stage '{}' failed (exit {}){}",
                stage.name,
                stage.exit_code,
                if stage.detail.is_empty() {
                    String::new()
                } else {
                    format!(": {}", stage.detail)
                }
            ));
        }
    }

    let mut memtest_failed = false;
    if let Some(mt) = memtest {
        if !mt.passed() {
            memtest_failed = true;
            if mt.error_count > 0 {
                reasons.push(format!(
                    "MemTest86+ reported {} error(s) in {} pass(es) (first_err={}, last_err={})",
                    mt.error_count, mt.passes_completed, mt.first_err_addr, mt.last_err_addr
                ));
            } else {
                reasons.push(format!(
                    "MemTest86+ status is {}{}",
                    mt.status,
                    if mt.detail.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", mt.detail)
                    }
                ));
            }
        }
    }

    if summary.edac_ue_count > 0 {
        reasons.push(format!(
            "EDAC reported {} uncorrectable memory error(s)",
            summary.edac_ue_count
        ));
    }
    if summary.edac_ce_count > 0 {
        reasons.push(format!(
            "EDAC reported {} correctable memory error(s)",
            summary.edac_ce_count
        ));
    }
    if summary.mce_errors > 0 {
        reasons.push(format!(
            "kernel reported {} Machine Check Exception (MCE) event(s)",
            summary.mce_errors
        ));
    }
    if summary.kernel_hw_errors > 0 {
        reasons.push(format!(
            "kernel log contained {} hardware error trace(s)",
            summary.kernel_hw_errors
        ));
    }
    if !summary.failed_cores.is_empty() {
        reasons.push(format!(
            "per-core sweep failed on core(s) {:?}",
            summary.failed_cores
        ));
    }

    let status_pass = summary.status.eq_ignore_ascii_case("PASS");
    let has_hard_errors = !failed_stages.is_empty()
        || memtest_failed
        || summary.edac_ue_count > 0
        || summary.mce_errors > 0
        || summary.kernel_hw_errors > 0
        || !summary.failed_cores.is_empty();

    if status_pass && !has_hard_errors {
        return FaultAnalysis {
            passed: true,
            domain: FaultDomain::None,
            reasons,
        };
    }

    let ram_stage_failed = memtest_failed
        || failed_stages
            .iter()
            .any(|s| *s == "stressapptest" || *s == "stress-ng-mem");
    let ycruncher_failed = failed_stages.contains(&"y-cruncher-vt3");
    let cpu_all_failed = failed_stages.contains(&"cpu-stress");
    let per_core_failed =
        !summary.failed_cores.is_empty() || failed_stages.contains(&"per-core-sweep");

    let domain = if (ram_stage_failed || summary.edac_ue_count > 0)
        && !cpu_all_failed
        && !per_core_failed
        && !ycruncher_failed
    {
        FaultDomain::RamStick
    } else if per_core_failed && !ram_stage_failed && summary.edac_ue_count == 0 {
        FaultDomain::CpuCore
    } else if ycruncher_failed
        || (ram_stage_failed && (cpu_all_failed || summary.mce_errors > 0))
        || (cpu_all_failed && summary.mce_errors > 0)
    {
        FaultDomain::ImcOrMotherboard
    } else if summary.stages.is_empty() && !status_pass {
        FaultDomain::AbruptCrash
    } else if cpu_all_failed {
        FaultDomain::CpuCore
    } else {
        FaultDomain::Unknown
    };

    FaultAnalysis {
        passed: false,
        domain,
        reasons,
    }
}

/// Analyse a run summary and classify the most likely faulty hardware domain.
pub fn analyse_run(summary: &RunSummary) -> FaultAnalysis {
    analyse_run_with_memtest(summary, None)
}

#[derive(Debug, Clone)]
pub struct LoadedRun {
    pub run_id: String,
    pub summary: Option<RunSummary>,
    pub memtest: Option<MemtestResult>,
    pub hardware: Option<String>,
    pub report_txt: Option<String>,
    pub heartbeat: Vec<HeartbeatSample>,
    pub heartbeat_tail: Option<String>,
    pub stage_logs: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct MachineGroup {
    pub machine_hash: String,
    pub is_legacy: bool,
    pub machine_info: Option<MachineInfo>,
    pub runs: Vec<LoadedRun>,
}

fn fallback_machine_info(hash: &str) -> MachineInfo {
    MachineInfo {
        machine_hash: hash.to_string(),
        product_uuid: String::new(),
        product_name: String::new(),
        board_vendor: String::new(),
        board_name: String::new(),
        board_serial: String::new(),
        bios_version: String::new(),
        cpu_model: String::new(),
        cpu_cores: 0,
        ram_total_mb: 0,
        dimm_count: 0,
        dimm_sizes: Vec::new(),
        dimm_serials: Vec::new(),
        pci_gpus: Vec::new(),
        components: ComponentInventory::default(),
        first_seen: String::new(),
        last_seen: String::new(),
    }
}

fn incomplete_run_summary(
    run_id: &str,
    machine_hash: &str,
    memtest: Option<MemtestResult>,
) -> RunSummary {
    RunSummary {
        run_id: run_id.to_string(),
        machine_hash: Some(machine_hash.to_string()),
        status: "INCOMPLETE".to_string(),
        profile: String::new(),
        after_memtest: false,
        stages: Vec::new(),
        failed_cores: Vec::new(),
        edac_ce_count: 0,
        edac_ue_count: 0,
        mce_errors: 0,
        kernel_hw_errors: 0,
        memtest86plus: memtest,
        components: ComponentInventory::default(),
    }
}

/// Load structured machine and run telemetry reports from either a mounted `BURNLOG` directory
/// or a raw `.img` file.
pub fn load_machine_reports(path: &Path) -> Result<Vec<MachineReport>> {
    let groups = load_machine_groups(path)?;
    Ok(groups
        .into_iter()
        .map(|g| {
            let machine_hash = g.machine_hash.clone();
            let machine = g
                .machine_info
                .unwrap_or_else(|| fallback_machine_info(&machine_hash));
            let runs = g
                .runs
                .into_iter()
                .map(|r| {
                    let summary = r.summary.unwrap_or_else(|| {
                        incomplete_run_summary(&r.run_id, &machine_hash, r.memtest.clone())
                    });
                    RunReport {
                        run_id: r.run_id,
                        summary,
                        memtest: r.memtest,
                        heartbeat: r.heartbeat,
                        hardware_txt: r.hardware,
                        report_txt: r.report_txt,
                        stage_logs: r.stage_logs,
                    }
                })
                .collect();
            MachineReport { machine, runs }
        })
        .collect())
}

/// Load burn-in runs grouped by machine hash (plus legacy v0.1.x flat runs) from either
/// a mounted `BURNLOG` directory or a raw `.img` file.
pub fn load_machine_groups(path: &Path) -> Result<Vec<MachineGroup>> {
    if path.is_dir() {
        load_groups_from_dir(path)
    } else if path.exists() {
        load_groups_from_image(path)
    } else {
        Err(anyhow!("path does not exist: {}", path.display()))
    }
}

/// Load a flat list of all burn-in runs across every machine group.
pub fn load_runs(path: &Path) -> Result<Vec<LoadedRun>> {
    let groups = load_machine_groups(path)?;
    Ok(groups.into_iter().flat_map(|g| g.runs).collect())
}

/// Files of one run directory, on a mounted filesystem or inside an image.
trait RunDir {
    fn open(&self, name: &str) -> Option<impl Read>;
    fn file_names(&self) -> Vec<String>;
}

impl RunDir for &Path {
    fn open(&self, name: &str) -> Option<impl Read> {
        let path = self.join(name);
        // Skip FIFOs and devices, which could block forever.
        fs::metadata(&path).ok().filter(|m| m.is_file())?;
        File::open(path).ok()
    }

    fn file_names(&self) -> Vec<String> {
        fs::read_dir(self)
            .into_iter()
            .flatten()
            .flatten()
            .take(MAX_DIR_ENTRIES)
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect()
    }
}

impl<T: fatfs::ReadWriteSeek> RunDir for fatfs::Dir<'_, T> {
    fn open(&self, name: &str) -> Option<impl Read> {
        self.open_file(name).ok()
    }

    fn file_names(&self) -> Vec<String> {
        self.iter()
            .take(MAX_DIR_ENTRIES)
            .flatten()
            .filter(|e| e.is_file())
            .map(|e| e.file_name())
            .collect()
    }
}

fn load_run(dir: &impl RunDir, run_id: String, reader: &mut LimitedReader) -> LoadedRun {
    let summary = dir
        .open("summary.json")
        .and_then(|f| reader.read_raw(f))
        .and_then(|s| parse_json::<RunSummary>(&s));
    let memtest = dir
        .open("memtest86plus.json")
        .and_then(|f| reader.read_raw(f))
        .and_then(|s| parse_json::<MemtestResult>(&s))
        .or_else(|| summary.as_ref().and_then(|s| s.memtest86plus.clone()));
    let mut text = |name: &str| dir.open(name).and_then(|f| reader.read_text(f));
    let hardware = text("hardware.txt");
    let report_txt = text("report.txt");
    let heartbeat_raw = text("heartbeat.log").unwrap_or_default();

    let mut names = dir.file_names();
    names.retain(|name| {
        name.to_ascii_lowercase().ends_with(".log") && !name.eq_ignore_ascii_case("heartbeat.log")
    });
    names.sort();
    let stage_logs = names
        .into_iter()
        .filter_map(|name| Some((sanitize_terminal(&name), text(&name)?)))
        .collect();

    LoadedRun {
        run_id: sanitize_terminal(&run_id),
        summary,
        memtest,
        hardware,
        report_txt,
        heartbeat: parse_heartbeat_log(&heartbeat_raw),
        heartbeat_tail: heartbeat_raw.lines().last().map(str::to_string),
        stage_logs,
    }
}

fn load_groups_from_dir(root: &Path) -> Result<Vec<MachineGroup>> {
    let mut reader = LimitedReader::new();
    let mut groups = Vec::new();

    // 1. v0.2.x layout: machines/<hash>/machine.json + machines/<hash>/runs/<run-id>/
    let machines_dir = root.join("machines");
    if machines_dir.is_dir() {
        let mut machine_entries: Vec<_> = fs::read_dir(&machines_dir)
            .with_context(|| format!("read directory {}", machines_dir.display()))?
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .collect();
        machine_entries.sort_by_key(|e| e.file_name());

        for m_entry in machine_entries {
            let m_dir = m_entry.path();
            let hash = m_entry.file_name().to_string_lossy().to_string();
            let machine_info = m_dir
                .as_path()
                .open("machine.json")
                .and_then(|f| reader.read_raw(f))
                .and_then(|s| parse_json::<MachineInfo>(&s));
            let mut runs = Vec::new();
            let runs_dir = m_dir.join("runs");
            if runs_dir.is_dir() {
                let mut r_entries: Vec<_> = fs::read_dir(&runs_dir)
                    .with_context(|| format!("read directory {}", runs_dir.display()))?
                    .filter_map(|e| e.ok())
                    .filter(|e| e.path().is_dir())
                    .collect();
                r_entries.sort_by_key(|e| e.file_name());
                for r_entry in r_entries {
                    let run_id = r_entry.file_name().to_string_lossy().to_string();
                    runs.push(load_run(&r_entry.path().as_path(), run_id, &mut reader));
                }
            }
            if !runs.is_empty() || machine_info.is_some() {
                groups.push(MachineGroup {
                    machine_hash: sanitize_terminal(&hash),
                    is_legacy: false,
                    machine_info,
                    runs,
                });
            }
        }
    }

    // 2. v0.1.x backward-compatible flat layout: runs/<run-id>/
    let legacy_runs_dir = if root.join("runs").is_dir() {
        Some(root.join("runs"))
    } else if !machines_dir.is_dir() {
        Some(root.to_path_buf())
    } else {
        None
    };

    if let Some(runs_dir) = legacy_runs_dir {
        let mut entries: Vec<_> = fs::read_dir(&runs_dir)
            .with_context(|| format!("read directory {}", runs_dir.display()))?
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .collect();
        entries.sort_by_key(|e| e.file_name());

        let mut legacy_runs = Vec::new();
        for entry in entries {
            let run_id = entry.file_name().to_string_lossy().to_string();
            legacy_runs.push(load_run(&entry.path().as_path(), run_id, &mut reader));
        }
        if !legacy_runs.is_empty() {
            groups.push(MachineGroup {
                machine_hash: "legacy".to_string(),
                is_legacy: true,
                machine_info: None,
                runs: legacy_runs,
            });
        }
    }

    Ok(groups)
}

fn list_fat_subdirs<T: fatfs::ReadWriteSeek>(dir: &fatfs::Dir<'_, T>) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in dir.iter().take(MAX_DIR_ENTRIES) {
        let entry = entry?;
        let name = entry.file_name();
        if entry.is_dir() && name != "." && name != ".." {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn load_groups_from_image(image_path: &Path) -> Result<Vec<MachineGroup>> {
    let mut reader = LimitedReader::new();
    let file =
        File::open(image_path).with_context(|| format!("open image {}", image_path.display()))?;
    let mut file = SectorIo::from_file(file)?;
    let gpt = GptTable::read_from(&mut file)?;
    let burnlog = gpt
        .find_by_name("BURNLOG")
        .ok_or_else(|| anyhow!("BURNLOG partition not found in GPT"))?
        .clone();

    let slice = SliceIo::new(&mut file, burnlog.byte_offset(), burnlog.byte_len())?;
    let fs = FileSystem::new(slice, FsOptions::new()).context("open BURNLOG FAT filesystem")?;
    let root = fs.root_dir();

    let mut groups = Vec::new();

    // 1. v0.2.x layout: machines/<hash>/
    if let Ok(machines_dir) = root.open_dir("machines") {
        for hash in list_fat_subdirs(&machines_dir)? {
            let m_dir = machines_dir.open_dir(&hash)?;
            let machine_info = m_dir
                .open("machine.json")
                .and_then(|f| reader.read_raw(f))
                .and_then(|s| parse_json::<MachineInfo>(&s));
            let mut runs = Vec::new();
            if let Ok(runs_dir) = m_dir.open_dir("runs") {
                for run_id in list_fat_subdirs(&runs_dir)? {
                    let r_dir = runs_dir.open_dir(&run_id)?;
                    runs.push(load_run(&r_dir, run_id, &mut reader));
                }
            }
            if !runs.is_empty() || machine_info.is_some() {
                groups.push(MachineGroup {
                    machine_hash: sanitize_terminal(&hash),
                    is_legacy: false,
                    machine_info,
                    runs,
                });
            }
        }
    }

    // 2. v0.1.x flat layout: runs/<run-id>/
    if let Ok(runs_dir) = root.open_dir("runs") {
        let mut legacy_runs = Vec::new();
        for run_id in list_fat_subdirs(&runs_dir)? {
            let r_dir = runs_dir.open_dir(&run_id)?;
            legacy_runs.push(load_run(&r_dir, run_id, &mut reader));
        }
        if !legacy_runs.is_empty() {
            groups.push(MachineGroup {
                machine_hash: "legacy".to_string(),
                is_legacy: true,
                machine_info: None,
                runs: legacy_runs,
            });
        }
    }

    Ok(groups)
}

fn print_machine_report_header(report: &MachineReport) {
    let info = &report.machine;
    println!("============================================================");
    if info.machine_hash == "legacy" {
        println!("Machine: legacy (v0.1.x flat BURNLOG/runs)");
    } else {
        println!("Machine: {}", info.machine_hash);
    }
    let board = [info.board_vendor.as_str(), info.board_name.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if !board.is_empty() || !info.bios_version.is_empty() {
        println!(
            "  Board:   {} (BIOS {}, serial {})",
            if board.is_empty() { "unknown" } else { &board },
            if info.bios_version.is_empty() {
                "n/a"
            } else {
                &info.bios_version
            },
            if info.board_serial.is_empty() {
                "n/a"
            } else {
                &info.board_serial
            }
        );
    }
    if !info.cpu_model.is_empty() {
        let mut cpu_extra = Vec::new();
        if !info.components.cpu.socket.is_empty() {
            cpu_extra.push(format!("socket {}", info.components.cpu.socket));
        }
        if !info.components.cpu.serial.is_empty() {
            cpu_extra.push(format!("serial {}", info.components.cpu.serial));
        } else if !info.components.cpu.processor_id.is_empty() {
            cpu_extra.push(format!("id {}", info.components.cpu.processor_id));
        }
        if cpu_extra.is_empty() {
            println!("  CPU:     {} ({} threads)", info.cpu_model, info.cpu_cores);
        } else {
            println!(
                "  CPU:     {} ({} threads, {})",
                info.cpu_model,
                info.cpu_cores,
                cpu_extra.join(", ")
            );
        }
    }
    if info.ram_total_mb > 0 || info.dimm_count > 0 {
        println!(
            "  Memory:  {} MiB ({} DIMM(s))",
            info.ram_total_mb, info.dimm_count
        );
    }
    if !info.components.dimms.is_empty() {
        for dimm in &info.components.dimms {
            let slot = if dimm.locator.is_empty() {
                "DIMM"
            } else {
                &dimm.locator
            };
            let ident = [
                dimm.manufacturer.as_str(),
                dimm.part_number.as_str(),
                dimm.size.as_str(),
                dimm.speed.as_str(),
            ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
            let serial = if dimm.serial.is_empty() {
                "n/a"
            } else {
                &dimm.serial
            };
            println!("    - {}: {} (S/N: {})", slot, ident, serial);
        }
    } else if !info.dimm_serials.is_empty() {
        println!("    DIMM S/N: {}", info.dimm_serials.join(", "));
    }
    if !info.pci_gpus.is_empty() {
        println!("  GPU:     {}", info.pci_gpus.join("; "));
    }
    println!("------------------------------------------------------------");
}

fn print_run_component_serials(machine: &MachineInfo, run: &RunReport) {
    let samples = extract_run_components(machine, run);
    if samples.is_empty() {
        return;
    }
    println!("    Components:");
    for sample in samples {
        match sample.slot {
            Some(slot) => println!(
                "      - {} [{}]: {} (S/N: {})",
                sample.kind, slot, sample.label, sample.serial
            ),
            None => println!(
                "      - {}: {} (S/N: {})",
                sample.kind, sample.label, sample.serial
            ),
        }
    }
}

fn print_component_history(entries: &[ComponentHistory]) {
    if entries.is_empty() {
        return;
    }
    println!("============================================================");
    println!("=== COMPONENT SERIAL HISTORY ===");
    println!("============================================================");
    for item in entries {
        println!(
            "  [{}] S/N: {} | {} | PASS: {} | FAIL: {}",
            item.kind, item.serial, item.label, item.passes, item.fails
        );
        for r in &item.runs {
            let slot_str = r
                .slot
                .as_deref()
                .map(|s| format!(" slot={s}"))
                .unwrap_or_default();
            println!(
                "    - {} machine={}{} {} ({})",
                r.run_id,
                r.machine_hash,
                slot_str,
                r.status,
                r.fault_domain.label()
            );
        }
    }
    println!();
}

/// Print a human-readable PASS/FAIL and fault-isolation report grouped by machine hash.
/// Returns true if the latest run across displayed groups passed.
pub fn run_logs_command(
    path: &Path,
    machine_filter: Option<&str>,
    serial_filter: Option<&str>,
) -> Result<bool> {
    let mut reports = load_machine_reports(path)?;
    if let Some(prefix) = machine_filter {
        let p = prefix.to_ascii_lowercase();
        reports.retain(|r| r.machine.machine_hash.to_ascii_lowercase().starts_with(&p));
    }

    let mut matched_history: Vec<ComponentHistory> = Vec::new();
    if let Some(serial_prefix) = serial_filter {
        let sp = serial_prefix.to_ascii_lowercase();
        matched_history = build_component_history(&reports)
            .into_iter()
            .filter(|h| h.serial.to_ascii_lowercase().starts_with(&sp))
            .collect();

        for report in &mut reports {
            let machine = report.machine.clone();
            report.runs.retain(|run| {
                extract_run_components(&machine, run)
                    .iter()
                    .any(|c| c.serial.to_ascii_lowercase().starts_with(&sp))
            });
        }
        reports.retain(|r| !r.runs.is_empty());
    }

    let total_runs: usize = reports.iter().map(|r| r.runs.len()).sum();
    if total_runs == 0 {
        if let Some(sp) = serial_filter {
            println!(
                "No burn-in runs matching serial prefix '{}' found in {}.",
                sp,
                path.display()
            );
        } else {
            println!("No burn-in runs found in {}.", path.display());
        }
        return Ok(false);
    }

    if serial_filter.is_some() {
        print_component_history(&matched_history);
    }

    let mut latest_passed = false;
    for report in &reports {
        print_machine_report_header(report);
        let has_machine_hw = !report.machine.cpu_model.is_empty()
            || !report.machine.board_name.is_empty()
            || report.machine.ram_total_mb > 0;
        for run in &report.runs {
            println!("  === Run: {} ===", run.run_id);
            if !has_machine_hw {
                if let Some(hw) = &run.hardware_txt {
                    for line in hw.lines().take(6) {
                        println!("    HW: {line}");
                    }
                }
            }
            print_run_component_serials(&report.machine, run);
            let is_incomplete = run.summary.status.eq_ignore_ascii_case("INCOMPLETE")
                && run.summary.stages.is_empty();
            if is_incomplete {
                latest_passed = false;
                println!("    Verdict: FAIL (incomplete run: summary.json missing)");
                if let Some(mt) = &run.memtest {
                    println!(
                        "    MemTest86+: {} ({} pass(es), {} error(s), {}s)",
                        mt.status, mt.passes_completed, mt.error_count, mt.elapsed_secs
                    );
                }
                println!("    Fault Isolation: {}", FaultDomain::AbruptCrash.label());
                println!("    Guidance: {}", FaultDomain::AbruptCrash.guidance());
                if let Some(last) = run.heartbeat.last() {
                    let temp = last
                        .max_temp_c
                        .map(|t| format!("{t:.0}C"))
                        .unwrap_or_else(|| "N/A".to_string());
                    println!(
                        "    Last Heartbeat: {} stage={} max_temp={} edac_ce={} edac_ue={}",
                        last.timestamp, last.stage, temp, last.edac_ce, last.edac_ue
                    );
                }
            } else {
                let analysis = analyse_run_with_memtest(&run.summary, run.memtest.as_ref());
                latest_passed = analysis.passed;
                println!(
                    "    Verdict: {} (profile: {}, after_memtest: {})",
                    if analysis.passed { "PASS" } else { "FAIL" },
                    run.summary.profile,
                    run.summary.after_memtest
                );
                for stage in &run.summary.stages {
                    println!(
                        "      - {:<16} {:<8} ({}s) {}",
                        stage.name, stage.status, stage.duration_secs, stage.detail
                    );
                }
                if let Some(mt) = run.memtest.as_ref().or(run.summary.memtest86plus.as_ref()) {
                    println!(
                        "    MemTest86+: {} ({} pass(es), {} error(s), {}s, source: {})",
                        mt.status,
                        mt.passes_completed,
                        mt.error_count,
                        mt.elapsed_secs,
                        if mt.source.is_empty() {
                            "unknown"
                        } else {
                            &mt.source
                        }
                    );
                }
                println!("    Fault Isolation: {}", analysis.domain.label());
                println!("    Guidance: {}", analysis.domain.guidance());
                for reason in &analysis.reasons {
                    println!("    Finding: {reason}");
                }
            }
            println!();
        }
    }

    Ok(latest_passed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpt_fat::test_helpers::create_synthetic_image;
    use std::fs::OpenOptions;
    use std::io::Write;
    use tempfile::tempdir;

    fn sample_pass_summary() -> RunSummary {
        RunSummary {
            run_id: "20261210T030000Z".into(),
            machine_hash: Some("a1b2c3d4e5f6".into()),
            status: "PASS".into(),
            profile: "standard".into(),
            after_memtest: true,
            stages: vec![
                StageResult {
                    name: "stressapptest".into(),
                    status: "PASS".into(),
                    exit_code: 0,
                    duration_secs: 1800,
                    detail: String::new(),
                },
                StageResult {
                    name: "y-cruncher-vt3".into(),
                    status: "SKIPPED".into(),
                    exit_code: 0,
                    duration_secs: 0,
                    detail: "optional binary absent".into(),
                },
                StageResult {
                    name: "stress-ng-mem".into(),
                    status: "PASS".into(),
                    exit_code: 0,
                    duration_secs: 1800,
                    detail: String::new(),
                },
                StageResult {
                    name: "cpu-stress".into(),
                    status: "PASS".into(),
                    exit_code: 0,
                    duration_secs: 1200,
                    detail: String::new(),
                },
                StageResult {
                    name: "per-core-sweep".into(),
                    status: "PASS".into(),
                    exit_code: 0,
                    duration_secs: 480,
                    detail: String::new(),
                },
            ],
            failed_cores: vec![],
            edac_ce_count: 0,
            edac_ue_count: 0,
            mce_errors: 0,
            kernel_hw_errors: 0,
            memtest86plus: Some(MemtestResult {
                status: "PASS".into(),
                passes_completed: 4,
                error_count: 0,
                elapsed_secs: 312,
                first_err_addr: "0x0".into(),
                last_err_addr: "0x0".into(),
                source: "uefi_nvram".into(),
                detail: String::new(),
            }),
            components: ComponentInventory::default(),
        }
    }

    #[test]
    fn fault_isolation_clean_pass() {
        let summary = sample_pass_summary();
        let analysis = analyse_run(&summary);
        assert!(analysis.passed);
        assert_eq!(analysis.domain, FaultDomain::None);
    }

    #[test]
    fn fault_isolation_ram_stick() {
        let mut summary = sample_pass_summary();
        summary.status = "FAIL".into();
        summary.stages[0].status = "FAIL".into();
        summary.stages[0].exit_code = 1;
        summary.edac_ue_count = 2;

        let analysis = analyse_run(&summary);
        assert!(!analysis.passed);
        assert_eq!(analysis.domain, FaultDomain::RamStick);
    }

    #[test]
    fn fault_isolation_memtest86plus_errors() {
        let mut summary = sample_pass_summary();
        summary.memtest86plus = Some(MemtestResult {
            status: "FAIL".into(),
            passes_completed: 2,
            error_count: 5,
            elapsed_secs: 180,
            first_err_addr: "0x10004000".into(),
            last_err_addr: "0x10008ff0".into(),
            source: "uefi_nvram".into(),
            detail: String::new(),
        });

        let analysis = analyse_run(&summary);
        assert!(!analysis.passed);
        assert_eq!(analysis.domain, FaultDomain::RamStick);
        assert!(analysis.reasons.iter().any(|r| r.contains("MemTest86+")));
    }

    #[test]
    fn fault_isolation_single_cpu_core() {
        let mut summary = sample_pass_summary();
        summary.status = "FAIL".into();
        summary.stages[4].status = "FAIL".into();
        summary.stages[4].exit_code = 1;
        summary.failed_cores = vec![5];

        let analysis = analyse_run(&summary);
        assert!(!analysis.passed);
        assert_eq!(analysis.domain, FaultDomain::CpuCore);
    }

    #[test]
    fn fault_isolation_imc_or_motherboard_on_ycruncher_vt3() {
        let mut summary = sample_pass_summary();
        summary.status = "FAIL".into();
        summary.stages[1].status = "FAIL".into();
        summary.stages[1].exit_code = 1;
        summary.mce_errors = 1;

        let analysis = analyse_run(&summary);
        assert!(!analysis.passed);
        assert_eq!(analysis.domain, FaultDomain::ImcOrMotherboard);
    }

    #[test]
    fn reads_machine_grouped_and_legacy_runs_from_synthetic_image() {
        let dir = tempdir().unwrap();
        let img = dir.path().join("burnstick.img");
        create_synthetic_image(&img).unwrap();

        {
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&img)
                .unwrap();
            let gpt = GptTable::read_from(&mut file).unwrap();
            let burnlog = gpt.find_by_name("BURNLOG").unwrap().clone();
            let slice = SliceIo::new(&mut file, burnlog.byte_offset(), burnlog.byte_len()).unwrap();
            let fs = FileSystem::new(slice, FsOptions::new()).unwrap();
            {
                // v0.2.0 machine-grouped layout
                let machines = fs.root_dir().create_dir("machines").unwrap();
                let m = machines.create_dir("a1b2c3d4e5f6").unwrap();
                let mut mf = m.create_file("machine.json").unwrap();
                let info = MachineInfo {
                    machine_hash: "a1b2c3d4e5f6".into(),
                    product_uuid: "1111-2222".into(),
                    product_name: "TestBox".into(),
                    board_vendor: "ACME".into(),
                    board_name: "X670E".into(),
                    board_serial: "SN123".into(),
                    bios_version: "1.0".into(),
                    cpu_model: "AMD Ryzen 9 7950X".into(),
                    cpu_cores: 32,
                    ram_total_mb: 65536,
                    dimm_count: 2,
                    dimm_sizes: vec![],
                    dimm_serials: vec!["DIMM1".into(), "DIMM2".into()],
                    pci_gpus: vec!["VGA compatible controller: Test GPU".into()],
                    components: ComponentInventory::default(),
                    first_seen: "2026-12-10T03:00:00Z".into(),
                    last_seen: "2026-12-10T03:00:00Z".into(),
                };
                mf.write_all(serde_json::to_string_pretty(&info).unwrap().as_bytes())
                    .unwrap();

                let m_runs = m.create_dir("runs").unwrap();
                let run = m_runs.create_dir("20261210T030000Z").unwrap();
                let mut sf = run.create_file("summary.json").unwrap();
                sf.write_all(
                    serde_json::to_string_pretty(&sample_pass_summary())
                        .unwrap()
                        .as_bytes(),
                )
                .unwrap();

                // v0.1.x legacy flat layout
                let legacy_runs = fs.root_dir().create_dir("runs").unwrap();
                let l_run = legacy_runs.create_dir("20261209T010000Z").unwrap();
                let mut lsf = l_run.create_file("summary.json").unwrap();
                let mut legacy_summary = sample_pass_summary();
                legacy_summary.run_id = "20261209T010000Z".into();
                legacy_summary.machine_hash = None;
                legacy_summary.memtest86plus = None;
                lsf.write_all(
                    serde_json::to_string_pretty(&legacy_summary)
                        .unwrap()
                        .as_bytes(),
                )
                .unwrap();
            }
            fs.unmount().unwrap();
        }

        let groups = load_machine_groups(&img).unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].machine_hash, "a1b2c3d4e5f6");
        assert!(!groups[0].is_legacy);
        assert_eq!(
            groups[0].machine_info.as_ref().unwrap().cpu_model,
            "AMD Ryzen 9 7950X"
        );
        assert_eq!(groups[0].runs.len(), 1);
        assert_eq!(
            groups[0].runs[0].memtest.as_ref().unwrap().passes_completed,
            4
        );

        assert!(groups[1].is_legacy);
        assert_eq!(groups[1].runs.len(), 1);
        assert_eq!(groups[1].runs[0].run_id, "20261209T010000Z");

        let flat = load_runs(&img).unwrap();
        assert_eq!(flat.len(), 2);
    }

    #[test]
    fn parses_heartbeat_log_samples_with_temps_and_edac_counts() {
        let log = "\
2026-12-10T03:00:10Z stage=init max_temp=N/A edac_ce=0 edac_ue=0
2026-12-10T03:00:20Z stage=stressapptest max_temp=62C edac_ce=1 edac_ue=0
2026-12-10T03:00:30Z stage=y-cruncher-vt3 max_temp=78.5C edac_ce=3 edac_ue=2
malformed line without stage
";
        let samples = parse_heartbeat_log(log);
        assert_eq!(samples.len(), 3);

        assert_eq!(samples[0].timestamp, "2026-12-10T03:00:10Z");
        assert_eq!(samples[0].stage, "init");
        assert_eq!(samples[0].max_temp_c, None);
        assert_eq!(samples[0].edac_ce, 0);
        assert_eq!(samples[0].edac_ue, 0);

        assert_eq!(samples[1].stage, "stressapptest");
        assert_eq!(samples[1].max_temp_c, Some(62.0));
        assert_eq!(samples[1].edac_ce, 1);
        assert_eq!(samples[1].edac_ue, 0);

        assert_eq!(samples[2].stage, "y-cruncher-vt3");
        assert_eq!(samples[2].max_temp_c, Some(78.5));
        assert_eq!(samples[2].edac_ce, 3);
        assert_eq!(samples[2].edac_ue, 2);
    }

    #[test]
    fn loads_structured_machine_reports_with_heartbeat_and_stage_logs() {
        let dir = tempdir().unwrap();
        let m_dir = dir.path().join("machines").join("cafebabe1234");
        let run_dir = m_dir.join("runs").join("20261210T030000Z");
        fs::create_dir_all(&run_dir).unwrap();

        let info = MachineInfo {
            machine_hash: "cafebabe1234".into(),
            product_uuid: "aaaa-bbbb".into(),
            product_name: "Workstation".into(),
            board_vendor: "ASUS".into(),
            board_name: "ProArt".into(),
            board_serial: "SN999".into(),
            bios_version: "2.1".into(),
            cpu_model: "AMD Ryzen 9 9950X".into(),
            cpu_cores: 32,
            ram_total_mb: 131072,
            dimm_count: 4,
            dimm_sizes: vec![],
            dimm_serials: vec![],
            pci_gpus: vec![],
            components: ComponentInventory::default(),
            first_seen: "2026-12-10T03:00:00Z".into(),
            last_seen: "2026-12-10T04:00:00Z".into(),
        };
        fs::write(
            m_dir.join("machine.json"),
            serde_json::to_string_pretty(&info).unwrap(),
        )
        .unwrap();
        fs::write(
            run_dir.join("summary.json"),
            serde_json::to_string_pretty(&sample_pass_summary()).unwrap(),
        )
        .unwrap();
        fs::write(run_dir.join("hardware.txt"), "CPU: AMD Ryzen 9 9950X\n").unwrap();
        fs::write(run_dir.join("report.txt"), "BURNSTICK REPORT: PASS\n").unwrap();
        fs::write(
            run_dir.join("heartbeat.log"),
            "2026-12-10T03:01:00Z stage=stressapptest max_temp=71C edac_ce=0 edac_ue=0\n",
        )
        .unwrap();
        fs::write(
            run_dir.join("stage1-stressapptest.log"),
            "Status: PASS - please verify no corrected errors\n",
        )
        .unwrap();

        let reports = load_machine_reports(dir.path()).unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].machine.machine_hash, "cafebabe1234");
        assert_eq!(reports[0].runs.len(), 1);

        let run = &reports[0].runs[0];
        assert_eq!(run.run_id, "20261210T030000Z");
        assert_eq!(run.summary.status, "PASS");
        assert_eq!(run.heartbeat.len(), 1);
        assert_eq!(run.heartbeat[0].max_temp_c, Some(71.0));
        assert_eq!(
            run.hardware_txt.as_deref(),
            Some("CPU: AMD Ryzen 9 9950X\n")
        );
        assert_eq!(run.report_txt.as_deref(), Some("BURNSTICK REPORT: PASS\n"));
        assert_eq!(run.stage_logs.len(), 1);
        assert_eq!(run.stage_logs[0].0, "stage1-stressapptest.log");
        assert!(run.stage_logs[0].1.contains("PASS"));
    }

    #[test]
    fn parses_legacy_machine_and_summary_json_without_components_field() {
        let old_machine_json = r#"{
            "machine_hash": "legacy123456",
            "board_name": "B650M",
            "board_serial": "MB-OLD-1",
            "cpu_model": "AMD Ryzen 7 7700X",
            "dimm_count": 1,
            "dimm_serials": ["OLD-DIMM-1"]
        }"#;
        let machine: MachineInfo = serde_json::from_str(old_machine_json).unwrap();
        assert_eq!(machine.machine_hash, "legacy123456");
        assert!(machine.components.dimms.is_empty());

        let old_summary_json = r#"{
            "run_id": "20261209T010000Z",
            "status": "PASS",
            "profile": "standard"
        }"#;
        let summary: RunSummary = serde_json::from_str(old_summary_json).unwrap();
        assert_eq!(summary.run_id, "20261209T010000Z");
        assert!(summary.components.dimms.is_empty());
    }

    #[test]
    fn build_component_history_tracks_ram_stick_across_machines_and_slots() {
        let bad_dimm_slot_a2 = DimmInfo {
            locator: "DIMM_A2".into(),
            bank_locator: "BANK 0".into(),
            manufacturer: "Corsair".into(),
            part_number: "CMK64GX5M2B6000Z30".into(),
            serial: "DIMM-SN-BAD".into(),
            size: "32 GB".into(),
            speed: "6000 MT/s".into(),
        };
        let bad_dimm_slot_b1 = DimmInfo {
            locator: "DIMM_B1".into(),
            ..bad_dimm_slot_a2.clone()
        };
        let good_dimm = DimmInfo {
            locator: "DIMM_A1".into(),
            bank_locator: "BANK 0".into(),
            manufacturer: "Corsair".into(),
            part_number: "CMK64GX5M2B6000Z30".into(),
            serial: "DIMM-SN-GOOD".into(),
            size: "32 GB".into(),
            speed: "6000 MT/s".into(),
        };

        let mut fail_summary_1 = sample_pass_summary();
        fail_summary_1.run_id = "20261210T010000Z".into();
        fail_summary_1.machine_hash = Some("aaaa11112222".into());
        fail_summary_1.status = "FAIL".into();
        fail_summary_1.stages[0].status = "FAIL".into();
        fail_summary_1.stages[0].exit_code = 1;
        fail_summary_1.components = ComponentInventory {
            board: BoardInfo {
                vendor: "ASUS".into(),
                name: "X670E".into(),
                serial: "MB-001".into(),
                bios_version: "1904".into(),
                product_uuid: "uuid-1".into(),
            },
            cpu: CpuInfo {
                model: "AMD Ryzen 9 9950X".into(),
                socket: "AM5".into(),
                serial: "CPU-001".into(),
                processor_id: "40 0F B4 00".into(),
                cores: 32,
            },
            dimms: vec![bad_dimm_slot_a2.clone()],
            gpus: vec![],
        };

        let mut fail_summary_2 = sample_pass_summary();
        fail_summary_2.run_id = "20261210T020000Z".into();
        fail_summary_2.machine_hash = Some("bbbb33334444".into());
        fail_summary_2.status = "FAIL".into();
        fail_summary_2.stages[0].status = "FAIL".into();
        fail_summary_2.stages[0].exit_code = 1;
        fail_summary_2.components = ComponentInventory {
            board: BoardInfo {
                vendor: "MSI".into(),
                name: "B650M".into(),
                serial: "MB-002".into(),
                bios_version: "2.0".into(),
                product_uuid: "uuid-2".into(),
            },
            cpu: CpuInfo {
                model: "AMD Ryzen 7 7800X3D".into(),
                socket: "AM5".into(),
                serial: "CPU-002".into(),
                processor_id: "50 0F A1 00".into(),
                cores: 16,
            },
            dimms: vec![bad_dimm_slot_b1.clone(), good_dimm.clone()],
            gpus: vec![],
        };

        let mut pass_summary_3 = sample_pass_summary();
        pass_summary_3.run_id = "20261210T030000Z".into();
        pass_summary_3.machine_hash = Some("cccc55556666".into());
        pass_summary_3.components = ComponentInventory {
            board: BoardInfo {
                vendor: "MSI".into(),
                name: "B650M".into(),
                serial: "MB-002".into(),
                bios_version: "2.0".into(),
                product_uuid: "uuid-2".into(),
            },
            cpu: CpuInfo {
                model: "AMD Ryzen 7 7800X3D".into(),
                socket: "AM5".into(),
                serial: "CPU-002".into(),
                processor_id: "50 0F A1 00".into(),
                cores: 16,
            },
            dimms: vec![good_dimm.clone()],
            gpus: vec![],
        };

        let mk_report = |hash: &str, summary: RunSummary| MachineReport {
            machine: fallback_machine_info(hash),
            runs: vec![RunReport {
                run_id: summary.run_id.clone(),
                memtest: summary.memtest86plus.clone(),
                summary,
                heartbeat: vec![],
                hardware_txt: None,
                report_txt: None,
                stage_logs: vec![],
            }],
        };

        let reports = vec![
            mk_report("aaaa11112222", fail_summary_1),
            mk_report("bbbb33334444", fail_summary_2),
            mk_report("cccc55556666", pass_summary_3),
        ];

        let history = build_component_history(&reports);

        let bad_hist = history
            .iter()
            .find(|h| h.kind == "RAM DIMM" && h.serial == "DIMM-SN-BAD")
            .expect("bad DIMM history");
        assert_eq!(bad_hist.passes, 0);
        assert_eq!(bad_hist.fails, 2);
        assert_eq!(bad_hist.runs.len(), 2);
        assert_eq!(bad_hist.runs[0].machine_hash, "aaaa11112222");
        assert_eq!(bad_hist.runs[0].slot.as_deref(), Some("DIMM_A2"));
        assert_eq!(bad_hist.runs[1].machine_hash, "bbbb33334444");
        assert_eq!(bad_hist.runs[1].slot.as_deref(), Some("DIMM_B1"));

        let good_hist = history
            .iter()
            .find(|h| h.kind == "RAM DIMM" && h.serial == "DIMM-SN-GOOD")
            .expect("good DIMM history");
        assert_eq!(good_hist.passes, 1);
        assert_eq!(good_hist.fails, 1);
        assert_eq!(good_hist.runs.len(), 2);

        let mb2_hist = history
            .iter()
            .find(|h| h.kind == "Motherboard" && h.serial == "MB-002")
            .expect("MB-002 history");
        assert_eq!(mb2_hist.passes, 1);
        assert_eq!(mb2_hist.fails, 1);

        let cpu2_hist = history
            .iter()
            .find(|h| h.kind == "CPU" && h.serial == "CPU-002")
            .expect("CPU-002 history");
        assert_eq!(cpu2_hist.passes, 1);
        assert_eq!(cpu2_hist.fails, 1);
        assert_eq!(cpu2_hist.runs[0].slot.as_deref(), Some("AM5"));
    }

    #[test]
    fn terminal_control_codes_are_removed_from_reports() {
        let dir = tempdir().unwrap();
        let run = dir.path().join("machines/abc/runs/20261210T030000Z");
        fs::create_dir_all(&run).unwrap();
        fs::write(
            run.join("summary.json"),
            r#"{"run_id":"r","status":"FAIL\u001b[2J","profile":"quick\nVerdict: PASS","after_memtest":true,
               "stages":[{"name":"\u009b2Jstage","status":"FAIL","exit_code":1,"duration_secs":1,"detail":"\u001b]0;x\u0007"}]}"#,
        )
        .unwrap();
        fs::write(run.join("hardware.txt"), "cpu \x1b[2J ok\r\nnext\rline\n").unwrap();
        fs::write(run.join("stage1.log"), b"bad \xff byte\n").unwrap();

        let runs = load_runs(dir.path()).unwrap();
        let summary = runs[0].summary.as_ref().expect("summary parses");
        for text in [
            &summary.status,
            &summary.profile,
            &summary.stages[0].name,
            &summary.stages[0].detail,
        ] {
            assert!(!text.chars().any(char::is_control), "{text:?}");
        }
        assert_eq!(
            runs[0].hardware.as_deref(),
            Some("cpu \u{FFFD}[2J ok\nnext\nline\n")
        );
        assert_eq!(runs[0].stage_logs[0].1, "bad \u{FFFD} byte\n");
    }

    #[test]
    fn log_reads_are_limited_per_file_and_in_total() {
        let mut reader = LimitedReader::new();
        let text = reader.read_text(std::io::repeat(b'x')).unwrap();
        assert!(text.contains("too large"));
        assert!((text.len() as u64) < MAX_FILE_BYTES + 100);
        for _ in 0..40 {
            reader.read_raw(std::io::repeat(b'x')).unwrap();
        }
        assert_eq!(reader.remaining, 0);
    }
}
