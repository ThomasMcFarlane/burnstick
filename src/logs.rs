use crate::gpt_fat::{GptTable, SliceIo};
use anyhow::{anyhow, Context, Result};
use fatfs::{FileSystem, FsOptions};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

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
    pub dimm_serials: Vec<String>,
    #[serde(default)]
    pub pci_gpus: Vec<String>,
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
        dimm_serials: Vec::new(),
        pci_gpus: Vec::new(),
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
    } else if path.is_file() {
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

fn load_run_from_fs_dir(dir: &Path, run_id: String) -> LoadedRun {
    let summary = fs::read_to_string(dir.join("summary.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<RunSummary>(&s).ok());
    let memtest = fs::read_to_string(dir.join("memtest86plus.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<MemtestResult>(&s).ok())
        .or_else(|| summary.as_ref().and_then(|s| s.memtest86plus.clone()));
    let hardware = fs::read_to_string(dir.join("hardware.txt")).ok();
    let report_txt = fs::read_to_string(dir.join("report.txt")).ok();
    let heartbeat_raw = fs::read_to_string(dir.join("heartbeat.log")).ok();
    let heartbeat = heartbeat_raw
        .as_deref()
        .map(parse_heartbeat_log)
        .unwrap_or_default();
    let heartbeat_tail = heartbeat_raw
        .as_deref()
        .and_then(|s| s.lines().last().map(|l| l.to_string()));

    let mut stage_logs = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        let mut log_files: Vec<_> = entries
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_file())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                if name.ends_with(".log") && !name.eq_ignore_ascii_case("heartbeat.log") {
                    Some((name, e.path()))
                } else {
                    None
                }
            })
            .collect();
        log_files.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, p) in log_files {
            if let Ok(content) = fs::read_to_string(p) {
                stage_logs.push((name, content));
            }
        }
    }

    LoadedRun {
        run_id,
        summary,
        memtest,
        hardware,
        report_txt,
        heartbeat,
        heartbeat_tail,
        stage_logs,
    }
}

fn load_groups_from_dir(root: &Path) -> Result<Vec<MachineGroup>> {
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
            let machine_info = fs::read_to_string(m_dir.join("machine.json"))
                .ok()
                .and_then(|s| serde_json::from_str::<MachineInfo>(&s).ok());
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
                    runs.push(load_run_from_fs_dir(&r_entry.path(), run_id));
                }
            }
            if !runs.is_empty() || machine_info.is_some() {
                groups.push(MachineGroup {
                    machine_hash: hash,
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
            legacy_runs.push(load_run_from_fs_dir(&entry.path(), run_id));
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

fn load_run_from_fat_dir<T: fatfs::ReadWriteSeek>(
    dir: &fatfs::Dir<'_, T>,
    run_id: String,
) -> LoadedRun {
    let summary = read_fat_file(dir, "summary.json")
        .and_then(|s| serde_json::from_str::<RunSummary>(&s).ok());
    let memtest = read_fat_file(dir, "memtest86plus.json")
        .and_then(|s| serde_json::from_str::<MemtestResult>(&s).ok())
        .or_else(|| summary.as_ref().and_then(|s| s.memtest86plus.clone()));
    let hardware = read_fat_file(dir, "hardware.txt");
    let report_txt = read_fat_file(dir, "report.txt");
    let heartbeat_raw = read_fat_file(dir, "heartbeat.log");
    let heartbeat = heartbeat_raw
        .as_deref()
        .map(parse_heartbeat_log)
        .unwrap_or_default();
    let heartbeat_tail = heartbeat_raw
        .as_deref()
        .and_then(|s| s.lines().last().map(|l| l.to_string()));

    let mut stage_log_names = Vec::new();
    for entry in dir.iter().flatten() {
        let name = entry.file_name();
        if entry.is_file()
            && name.to_ascii_lowercase().ends_with(".log")
            && !name.eq_ignore_ascii_case("heartbeat.log")
        {
            stage_log_names.push(name);
        }
    }
    stage_log_names.sort();
    let mut stage_logs = Vec::new();
    for name in stage_log_names {
        if let Some(content) = read_fat_file(dir, &name) {
            stage_logs.push((name, content));
        }
    }

    LoadedRun {
        run_id,
        summary,
        memtest,
        hardware,
        report_txt,
        heartbeat,
        heartbeat_tail,
        stage_logs,
    }
}

fn list_fat_subdirs<T: fatfs::ReadWriteSeek>(dir: &fatfs::Dir<'_, T>) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in dir.iter() {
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
    let mut file =
        File::open(image_path).with_context(|| format!("open image {}", image_path.display()))?;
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
            let machine_info = read_fat_file(&m_dir, "machine.json")
                .and_then(|s| serde_json::from_str::<MachineInfo>(&s).ok());
            let mut runs = Vec::new();
            if let Ok(runs_dir) = m_dir.open_dir("runs") {
                for run_id in list_fat_subdirs(&runs_dir)? {
                    let r_dir = runs_dir.open_dir(&run_id)?;
                    runs.push(load_run_from_fat_dir(&r_dir, run_id));
                }
            }
            if !runs.is_empty() || machine_info.is_some() {
                groups.push(MachineGroup {
                    machine_hash: hash,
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
            legacy_runs.push(load_run_from_fat_dir(&r_dir, run_id));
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

fn read_fat_file<T: fatfs::ReadWriteSeek>(dir: &fatfs::Dir<'_, T>, name: &str) -> Option<String> {
    let mut f = dir.open_file(name).ok()?;
    let mut s = String::new();
    f.read_to_string(&mut s).ok()?;
    Some(s)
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
        println!("  CPU:     {} ({} threads)", info.cpu_model, info.cpu_cores);
    }
    if info.ram_total_mb > 0 || info.dimm_count > 0 {
        println!(
            "  Memory:  {} MiB ({} DIMM(s))",
            info.ram_total_mb, info.dimm_count
        );
    }
    if !info.pci_gpus.is_empty() {
        println!("  GPU:     {}", info.pci_gpus.join("; "));
    }
    println!("------------------------------------------------------------");
}

/// Print a human-readable PASS/FAIL and fault-isolation report grouped by machine hash.
/// Returns true if the latest run across displayed groups passed.
pub fn run_logs_command(path: &Path, machine_filter: Option<&str>) -> Result<bool> {
    let mut reports = load_machine_reports(path)?;
    if let Some(prefix) = machine_filter {
        let p = prefix.to_ascii_lowercase();
        reports.retain(|r| r.machine.machine_hash.to_ascii_lowercase().starts_with(&p));
    }

    let total_runs: usize = reports.iter().map(|r| r.runs.len()).sum();
    if total_runs == 0 {
        println!("No burn-in runs found in {}.", path.display());
        return Ok(false);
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
                    dimm_serials: vec!["DIMM1".into(), "DIMM2".into()],
                    pci_gpus: vec!["VGA compatible controller: Test GPU".into()],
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
            dimm_serials: vec![],
            pci_gpus: vec![],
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
}
