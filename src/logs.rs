use crate::gpt_fat::{GptTable, SliceIo};
use anyhow::{anyhow, Context, Result};
use fatfs::{FileSystem, FsOptions};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaultAnalysis {
    pub passed: bool,
    pub domain: FaultDomain,
    pub reasons: Vec<String>,
}

/// Analyse a run summary and classify the most likely faulty hardware domain.
pub fn analyse_run(summary: &RunSummary) -> FaultAnalysis {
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

    let ram_stage_failed = failed_stages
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

#[derive(Debug, Clone)]
pub struct LoadedRun {
    pub run_id: String,
    pub summary: Option<RunSummary>,
    pub hardware: Option<String>,
    pub heartbeat_tail: Option<String>,
}

/// Load burn-in runs from either a mounted `BURNLOG` directory or a raw `.img` file.
pub fn load_runs(path: &Path) -> Result<Vec<LoadedRun>> {
    if path.is_dir() {
        load_runs_from_dir(path)
    } else if path.is_file() {
        load_runs_from_image(path)
    } else {
        Err(anyhow!("path does not exist: {}", path.display()))
    }
}

fn load_runs_from_dir(root: &Path) -> Result<Vec<LoadedRun>> {
    let runs_dir = if root.join("runs").is_dir() {
        root.join("runs")
    } else {
        root.to_path_buf()
    };
    let mut entries: Vec<_> = fs::read_dir(&runs_dir)
        .with_context(|| format!("read directory {}", runs_dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .collect();
    entries.sort_by_key(|e| e.file_name());

    let mut runs = Vec::new();
    for entry in entries {
        let dir = entry.path();
        let run_id = entry.file_name().to_string_lossy().to_string();
        let summary = fs::read_to_string(dir.join("summary.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<RunSummary>(&s).ok());
        let hardware = fs::read_to_string(dir.join("hardware.txt")).ok();
        let heartbeat_tail = fs::read_to_string(dir.join("heartbeat.log"))
            .ok()
            .and_then(|s| s.lines().last().map(|l| l.to_string()));
        runs.push(LoadedRun {
            run_id,
            summary,
            hardware,
            heartbeat_tail,
        });
    }
    Ok(runs)
}

fn load_runs_from_image(image_path: &Path) -> Result<Vec<LoadedRun>> {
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

    let Ok(runs_dir) = root.open_dir("runs") else {
        return Ok(Vec::new());
    };

    let mut run_names = Vec::new();
    for entry in runs_dir.iter() {
        let entry = entry?;
        let name = entry.file_name();
        if entry.is_dir() && name != "." && name != ".." {
            run_names.push(name);
        }
    }
    run_names.sort();

    let mut runs = Vec::new();
    for run_id in run_names {
        let dir = runs_dir.open_dir(&run_id)?;
        let summary = read_fat_file(&dir, "summary.json")
            .and_then(|s| serde_json::from_str::<RunSummary>(&s).ok());
        let hardware = read_fat_file(&dir, "hardware.txt");
        let heartbeat_tail = read_fat_file(&dir, "heartbeat.log")
            .and_then(|s| s.lines().last().map(|l| l.to_string()));
        runs.push(LoadedRun {
            run_id,
            summary,
            hardware,
            heartbeat_tail,
        });
    }
    Ok(runs)
}

fn read_fat_file<T: fatfs::ReadWriteSeek>(dir: &fatfs::Dir<'_, T>, name: &str) -> Option<String> {
    let mut f = dir.open_file(name).ok()?;
    let mut s = String::new();
    f.read_to_string(&mut s).ok()?;
    Some(s)
}

/// Print a human-readable PASS/FAIL and fault-isolation report. Returns true if the latest run passed.
pub fn run_logs_command(path: &Path) -> Result<bool> {
    let runs = load_runs(path)?;
    if runs.is_empty() {
        println!("No burn-in runs found in {}.", path.display());
        return Ok(false);
    }

    let mut latest_passed = false;
    for run in &runs {
        println!("=== Run: {} ===", run.run_id);
        if let Some(hw) = &run.hardware {
            for line in hw.lines().take(6) {
                println!("  HW: {line}");
            }
        }
        match &run.summary {
            Some(summary) => {
                let analysis = analyse_run(summary);
                latest_passed = analysis.passed;
                println!(
                    "  Verdict: {} (profile: {}, after_memtest: {})",
                    if analysis.passed { "PASS" } else { "FAIL" },
                    summary.profile,
                    summary.after_memtest
                );
                for stage in &summary.stages {
                    println!(
                        "    - {:<16} {:<8} ({}s) {}",
                        stage.name, stage.status, stage.duration_secs, stage.detail
                    );
                }
                println!("  Fault Isolation: {}", analysis.domain.label());
                println!("  Guidance: {}", analysis.domain.guidance());
                for reason in &analysis.reasons {
                    println!("  Finding: {reason}");
                }
            }
            None => {
                latest_passed = false;
                println!("  Verdict: FAIL (incomplete run: summary.json missing)");
                println!("  Fault Isolation: {}", FaultDomain::AbruptCrash.label());
                println!("  Guidance: {}", FaultDomain::AbruptCrash.guidance());
                if let Some(hb) = &run.heartbeat_tail {
                    println!("  Last Heartbeat: {hb}");
                }
            }
        }
        println!();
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
    fn reads_runs_directly_from_synthetic_image() {
        let dir = tempdir().unwrap();
        let img = dir.path().join("burnstick.img");
        create_synthetic_image(&img).unwrap();

        // Populate runs/20261210T030000Z inside BURNLOG FAT32 partition.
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
                let runs = fs.root_dir().create_dir("runs").unwrap();
                let run = runs.create_dir("20261210T030000Z").unwrap();
                let mut sf = run.create_file("summary.json").unwrap();
                sf.write_all(
                    serde_json::to_string_pretty(&sample_pass_summary())
                        .unwrap()
                        .as_bytes(),
                )
                .unwrap();
                let mut hf = run.create_file("hardware.txt").unwrap();
                hf.write_all(b"CPU: Test x86_64\nDIMM A2: 16 GB DDR5\n")
                    .unwrap();
            }
            fs.unmount().unwrap();
        }

        let runs = load_runs(&img).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].run_id, "20261210T030000Z");
        let summary = runs[0].summary.as_ref().unwrap();
        assert_eq!(summary.status, "PASS");
        assert!(runs[0].hardware.as_ref().unwrap().contains("DIMM A2"));
    }
}
