use crate::config::{ActiveRunPlan, TestTool, ToolConfig};
use crate::hardware::{
    capture_hardware_txt, compute_target_ram_mb, read_edac_counters, write_machine_json,
    ComponentInventory, HardwareInfo, SystemTelemetry, TelemetrySampler,
};
use crate::time_util::utc_iso8601_now;
use crate::uefi::{clear_bootnext, MemtestResult};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageResult {
    pub name: String,
    pub status: String,
    pub exit_code: i32,
    pub duration_secs: u64,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSummary {
    pub run_id: String,
    pub machine_hash: String,
    pub status: String,
    pub profile: String,
    pub after_memtest: bool,
    pub stages: Vec<StageResult>,
    pub failed_cores: Vec<u32>,
    pub edac_ce_count: u64,
    pub edac_ue_count: u64,
    pub mce_errors: u64,
    pub kernel_hw_errors: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memtest86plus: Option<MemtestResult>,
    #[serde(default)]
    pub components: ComponentInventory,
}

#[derive(Debug, Clone)]
pub enum RunnerEvent {
    StageStarted {
        tool: TestTool,
        target_secs: u64,
    },
    LogLine {
        tool: TestTool,
        line: String,
    },
    StageFinished {
        tool: TestTool,
        status: String,
        duration_secs: u64,
        detail: String,
    },
    Telemetry(Box<SystemTelemetry>),
    RunFinished {
        summary: Box<RunSummary>,
        fault_domain: String,
        run_dir_rel: String,
    },
}

pub struct RunRequest {
    pub burnlog_dir: PathBuf,
    pub efivars_dir: PathBuf,
    pub hw: HardwareInfo,
    pub run_id: String,
    pub profile: String,
    pub tools: Vec<ToolConfig>,
    pub memtest_result: Option<MemtestResult>,
    pub headless_log: bool,
}

pub fn classify_fault_domain(
    overall_status: &str,
    ram_failed: bool,
    yc_failed: bool,
    cpu_failed: bool,
    per_core_failed: bool,
    edac_ue: u64,
    mce_errors: u64,
) -> &'static str {
    if overall_status == "PASS" {
        return "NONE (Hardware Healthy)";
    }
    if (ram_failed || edac_ue > 0) && !cpu_failed && !per_core_failed && !yc_failed {
        "RAM DIMM / Memory Stick"
    } else if per_core_failed && !ram_failed && edac_ue == 0 {
        "Single CPU Core"
    } else if yc_failed
        || (ram_failed && (cpu_failed || mce_errors > 0))
        || (cpu_failed && mce_errors > 0)
    {
        "CPU IMC / Motherboard / Power"
    } else if cpu_failed {
        "Single CPU Core"
    } else {
        "Unclassified Hardware Failure"
    }
}

pub fn count_dmesg_patterns(dmesg_text: &str) -> (u64, u64) {
    let mut mce = 0u64;
    let mut hw = 0u64;
    for line in dmesg_text.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("machine check events logged") || lower.contains("mce: [hardware error]")
        {
            mce += 1;
        }
        if lower.contains("bad page state")
            || lower.contains("hardware error")
            || lower.contains("kernel panic")
            || (lower.contains("edac") && lower.contains(" ue"))
        {
            hw += 1;
        }
    }
    (mce, hw)
}

fn command_exists(bin: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {bin} >/dev/null 2>&1")])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn emit(tx: Option<&Sender<RunnerEvent>>, event: RunnerEvent) {
    if let Some(sender) = tx {
        let _ = sender.send(event);
    }
}

fn log_headless(enabled: bool, msg: &str) {
    if enabled {
        println!("[burnstick {}] {msg}", utc_iso8601_now());
    }
}

fn run_shell_streaming(
    tool: TestTool,
    cmd_str: &str,
    log_path: &Path,
    append: bool,
    tx: Option<&Sender<RunnerEvent>>,
    headless_log: bool,
) -> (i32, u64) {
    let start = Instant::now();
    let mut log_file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append)
        .open(log_path)
        .ok();

    let child_res = Command::new("sh")
        .args(["-c", cmd_str])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();

    let mut child = match child_res {
        Ok(c) => c,
        Err(e) => {
            let line = format!("Failed to launch command: {e}");
            if let Some(ref mut f) = log_file {
                let _ = writeln!(f, "{line}");
            }
            emit(tx, RunnerEvent::LogLine { tool, line });
            return (127, start.elapsed().as_secs());
        }
    };

    // Merge stdout and stderr by reading both pipes concurrently if needed,
    // or spawn a reader thread for stderr.
    let stderr_handle = child.stderr.take().map(|stderr| {
        let tx_clone = tx.cloned();
        let log_path_clone = log_path.to_path_buf();
        thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                if let Ok(mut f) = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log_path_clone)
                {
                    let _ = writeln!(f, "{line}");
                }
                if let Some(ref sender) = tx_clone {
                    let _ = sender.send(RunnerEvent::LogLine { tool, line });
                }
            }
        })
    });

    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if let Some(ref mut f) = log_file {
                let _ = writeln!(f, "{line}");
            }
            emit(
                tx,
                RunnerEvent::LogLine {
                    tool,
                    line: line.clone(),
                },
            );
            if headless_log && line.contains("FAIL") {
                log_headless(true, &line);
            }
        }
    }

    if let Some(h) = stderr_handle {
        let _ = h.join();
    }

    let exit_code = child.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1);
    if let Some(ref mut f) = log_file {
        let _ = f.sync_all();
    }
    (exit_code, start.elapsed().as_secs())
}

pub fn run_linux_suite(mut req: RunRequest, tx: Option<Sender<RunnerEvent>>) -> RunSummary {
    let machine_dir = req.burnlog_dir.join("machines").join(&req.hw.machine_hash);
    let run_dir = machine_dir.join("runs").join(&req.run_id);
    let run_dir_rel = format!("machines/{}/runs/{}", req.hw.machine_hash, req.run_id);

    let _ = fs::create_dir_all(&run_dir);
    let _ = write_machine_json(&req.burnlog_dir, &mut req.hw);
    let _ = capture_hardware_txt(&run_dir, &req.hw);

    log_headless(
        req.headless_log,
        &format!(
            "Burnstick run {} started for machine {} (profile={})",
            req.run_id, req.hw.machine_hash, req.profile
        ),
    );

    // If MemTest86+ already ran before this Linux phase, write memtest86plus.json now.
    if let Some(ref mt) = req.memtest_result {
        if let Ok(json) = serde_json::to_string_pretty(mt) {
            let _ = fs::write(run_dir.join("memtest86plus.json"), format!("{json}\n"));
        }
    }

    // Start dmesg watcher
    let mut dmesg_child: Option<Child> = Command::new("sh")
        .args([
            "-c",
            &format!(
                "(dmesg -wT 2>/dev/null || dmesg -w 2>/dev/null) >> '{}'",
                run_dir.join("kernel-mce-edac.log").display()
            ),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok();

    // Start 2-second live telemetry + 10-second heartbeat & telemetry.jsonl thread
    let stop_flag = Arc::new(AtomicBool::new(false));
    let current_stage = Arc::new(Mutex::new("init".to_string()));
    let hb_stop = Arc::clone(&stop_flag);
    let hb_stage = Arc::clone(&current_stage);
    let hb_log_path = run_dir.join("heartbeat.log");
    let telem_jsonl_path = run_dir.join("telemetry.jsonl");
    let hb_tx = tx.clone();
    let hb_thread = thread::spawn(move || {
        let mut sampler = TelemetrySampler::new();
        let mut ticks = 0u32;
        loop {
            let snap = sampler.sample();
            emit(
                hb_tx.as_ref(),
                RunnerEvent::Telemetry(Box::new(snap.clone())),
            );
            // Write heartbeat + full telemetry snapshot immediately on tick 0, then every 10 seconds.
            if ticks.is_multiple_of(5) {
                let st = hb_stage
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_else(|_| "unknown".to_string());
                let ts = utc_iso8601_now();
                let temp_str = snap
                    .cpu_temp_c
                    .map_or_else(|| "N/A".to_string(), |c| format!("{c}C"));
                let cpu_str = snap
                    .cpu_usage_pct
                    .map_or_else(|| "N/A".to_string(), |p| format!("{p}%"));
                let line = format!(
                    "{ts} stage={st} cpu={cpu_str} ram={}% max_temp={temp_str} edac_ce={} edac_ue={}\n",
                    snap.ram_usage_pct, snap.edac_ce, snap.edac_ue
                );
                if let Ok(mut f) = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&hb_log_path)
                {
                    let _ = f.write_all(line.as_bytes());
                    let _ = f.sync_all();
                }
                if let Ok(json_line) = serde_json::to_string(&serde_json::json!({
                    "timestamp": ts,
                    "stage": st,
                    "telemetry": snap,
                })) {
                    if let Ok(mut f) = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&telem_jsonl_path)
                    {
                        let _ = writeln!(f, "{json_line}");
                        let _ = f.sync_all();
                    }
                }
            }
            if hb_stop.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(Duration::from_secs(2));
            ticks = ticks.wrapping_add(1);
        }
    });

    let mut stages = Vec::new();
    let mut failed_cores = Vec::new();
    let mut any_stage_failed = false;
    let mut ram_failed = false;
    let mut yc_failed = false;
    let mut cpu_failed = false;
    let mut per_core_failed = false;

    if let Some(ref mt) = req.memtest_result {
        if !mt.passed() {
            ram_failed = true;
            any_stage_failed = true;
        }
    }

    let ncpus = req.hw.cpu_cores.max(1);

    for tool_cfg in &req.tools {
        if tool_cfg.tool == TestTool::MemTest86Plus {
            continue;
        }
        let tool = tool_cfg.tool;
        if let Ok(mut g) = current_stage.lock() {
            *g = tool.stage_id().to_string();
        }

        if !tool_cfg.enabled || tool_cfg.value == 0 {
            let detail = "disabled or duration set to 0s".to_string();
            stages.push(StageResult {
                name: tool.stage_id().to_string(),
                status: "SKIPPED".to_string(),
                exit_code: 0,
                duration_secs: 0,
                detail: detail.clone(),
            });
            emit(
                tx.as_ref(),
                RunnerEvent::StageFinished {
                    tool,
                    status: "SKIPPED".to_string(),
                    duration_secs: 0,
                    detail,
                },
            );
            continue;
        }

        emit(
            tx.as_ref(),
            RunnerEvent::StageStarted {
                tool,
                target_secs: tool_cfg.value,
            },
        );
        log_headless(
            req.headless_log,
            &format!("Starting stage: {} ({}s)", tool.stage_id(), tool_cfg.value),
        );

        match tool {
            TestTool::StressAppTest => {
                if command_exists("stressapptest") {
                    let target_mb = compute_target_ram_mb();
                    let cmd = format!(
                        "ulimit -l unlimited 2>/dev/null || true; exec stressapptest -W -s {} -M {}",
                        tool_cfg.value, target_mb
                    );
                    let log_path = run_dir.join("stage1-stressapptest.log");
                    let (rc, dur) = run_shell_streaming(
                        tool,
                        &cmd,
                        &log_path,
                        false,
                        tx.as_ref(),
                        req.headless_log,
                    );
                    let (status, detail) = if rc == 0 {
                        ("PASS", format!("{target_mb} MiB tested"))
                    } else {
                        ram_failed = true;
                        any_stage_failed = true;
                        ("FAIL", "see stage1-stressapptest.log".to_string())
                    };
                    stages.push(StageResult {
                        name: tool.stage_id().to_string(),
                        status: status.to_string(),
                        exit_code: rc,
                        duration_secs: dur,
                        detail: detail.clone(),
                    });
                    emit(
                        tx.as_ref(),
                        RunnerEvent::StageFinished {
                            tool,
                            status: status.to_string(),
                            duration_secs: dur,
                            detail,
                        },
                    );
                } else {
                    let detail = "stressapptest binary absent".to_string();
                    stages.push(StageResult {
                        name: tool.stage_id().to_string(),
                        status: "SKIPPED".to_string(),
                        exit_code: 0,
                        duration_secs: 0,
                        detail: detail.clone(),
                    });
                    emit(
                        tx.as_ref(),
                        RunnerEvent::StageFinished {
                            tool,
                            status: "SKIPPED".to_string(),
                            duration_secs: 0,
                            detail,
                        },
                    );
                }
            }
            TestTool::YCruncherVt3 => {
                let yc_src = req.burnlog_dir.join("extras").join("y-cruncher");
                if yc_src.is_file() {
                    let yc_run = PathBuf::from("/run/y-cruncher");
                    let _ = fs::copy(&yc_src, &yc_run);
                    let _ = Command::new("chmod")
                        .args(["+x", "/run/y-cruncher"])
                        .status();
                    let timeout_secs = tool_cfg.value + 60;
                    let cmd = format!(
                        "timeout {timeout_secs} /run/y-cruncher skip-warnings stress -TL:{} VT3",
                        tool_cfg.value
                    );
                    let log_path = run_dir.join("stage2-ycruncher.log");
                    let (rc, dur) = run_shell_streaming(
                        tool,
                        &cmd,
                        &log_path,
                        false,
                        tx.as_ref(),
                        req.headless_log,
                    );
                    let _ = fs::remove_file(&yc_run);
                    let (status, detail) = if rc == 0 {
                        ("PASS", "VT3 completed".to_string())
                    } else {
                        yc_failed = true;
                        any_stage_failed = true;
                        ("FAIL", "see stage2-ycruncher.log".to_string())
                    };
                    stages.push(StageResult {
                        name: tool.stage_id().to_string(),
                        status: status.to_string(),
                        exit_code: rc,
                        duration_secs: dur,
                        detail: detail.clone(),
                    });
                    emit(
                        tx.as_ref(),
                        RunnerEvent::StageFinished {
                            tool,
                            status: status.to_string(),
                            duration_secs: dur,
                            detail,
                        },
                    );
                } else {
                    let detail = "optional binary absent".to_string();
                    stages.push(StageResult {
                        name: tool.stage_id().to_string(),
                        status: "SKIPPED".to_string(),
                        exit_code: 0,
                        duration_secs: 0,
                        detail: detail.clone(),
                    });
                    emit(
                        tx.as_ref(),
                        RunnerEvent::StageFinished {
                            tool,
                            status: "SKIPPED".to_string(),
                            duration_secs: 0,
                            detail,
                        },
                    );
                }
            }
            TestTool::StressNgRam => {
                if command_exists("stress-ng") {
                    let vm_mb = compute_target_ram_mb();
                    let cmd = format!(
                        "stress-ng --vm {ncpus} --vm-bytes {vm_mb}M --vm-method all --verify --timeout {}s",
                        tool_cfg.value
                    );
                    let log_path = run_dir.join("stage3-stress-ng-mem.log");
                    let (rc, dur) = run_shell_streaming(
                        tool,
                        &cmd,
                        &log_path,
                        false,
                        tx.as_ref(),
                        req.headless_log,
                    );
                    let (status, detail) = if rc == 0 {
                        ("PASS", format!("{vm_mb} MiB verified"))
                    } else {
                        ram_failed = true;
                        any_stage_failed = true;
                        ("FAIL", "see stage3-stress-ng-mem.log".to_string())
                    };
                    stages.push(StageResult {
                        name: tool.stage_id().to_string(),
                        status: status.to_string(),
                        exit_code: rc,
                        duration_secs: dur,
                        detail: detail.clone(),
                    });
                    emit(
                        tx.as_ref(),
                        RunnerEvent::StageFinished {
                            tool,
                            status: status.to_string(),
                            duration_secs: dur,
                            detail,
                        },
                    );
                } else {
                    ram_failed = true;
                    any_stage_failed = true;
                    let detail = "stress-ng binary missing".to_string();
                    stages.push(StageResult {
                        name: tool.stage_id().to_string(),
                        status: "FAIL".to_string(),
                        exit_code: 127,
                        duration_secs: 0,
                        detail: detail.clone(),
                    });
                    emit(
                        tx.as_ref(),
                        RunnerEvent::StageFinished {
                            tool,
                            status: "FAIL".to_string(),
                            duration_secs: 0,
                            detail,
                        },
                    );
                }
            }
            TestTool::CpuAllCore => {
                if command_exists("stress-ng") {
                    let cmd = format!(
                        "stress-ng --cpu 0 --cpu-method all --verify --timeout {}s",
                        tool_cfg.value
                    );
                    let log_path = run_dir.join("stage4-cpu-stress.log");
                    let (rc, dur) = run_shell_streaming(
                        tool,
                        &cmd,
                        &log_path,
                        false,
                        tx.as_ref(),
                        req.headless_log,
                    );
                    let (status, detail) = if rc == 0 {
                        ("PASS", format!("all {ncpus} logical cores verified"))
                    } else {
                        cpu_failed = true;
                        any_stage_failed = true;
                        ("FAIL", "see stage4-cpu-stress.log".to_string())
                    };
                    stages.push(StageResult {
                        name: tool.stage_id().to_string(),
                        status: status.to_string(),
                        exit_code: rc,
                        duration_secs: dur,
                        detail: detail.clone(),
                    });
                    emit(
                        tx.as_ref(),
                        RunnerEvent::StageFinished {
                            tool,
                            status: status.to_string(),
                            duration_secs: dur,
                            detail,
                        },
                    );
                } else {
                    cpu_failed = true;
                    any_stage_failed = true;
                    let detail = "stress-ng binary missing".to_string();
                    stages.push(StageResult {
                        name: tool.stage_id().to_string(),
                        status: "FAIL".to_string(),
                        exit_code: 127,
                        duration_secs: 0,
                        detail: detail.clone(),
                    });
                    emit(
                        tx.as_ref(),
                        RunnerEvent::StageFinished {
                            tool,
                            status: "FAIL".to_string(),
                            duration_secs: 0,
                            detail,
                        },
                    );
                }
            }
            TestTool::PerCoreSweep => {
                let start_all = Instant::now();
                let log_path = run_dir.join("stage5-per-core.log");
                let _ = File::create(&log_path);
                for core in 0..ncpus {
                    let msg = format!(
                        "Testing logical CPU core {core}/{ncpus} for {}s",
                        tool_cfg.value
                    );
                    emit(
                        tx.as_ref(),
                        RunnerEvent::LogLine {
                            tool,
                            line: msg.clone(),
                        },
                    );
                    let cmd = format!(
                        "taskset -c {core} stress-ng --cpu 1 --cpu-method matrixprod --verify --timeout {}s",
                        tool_cfg.value
                    );
                    let (rc, _) = run_shell_streaming(
                        tool,
                        &cmd,
                        &log_path,
                        true,
                        tx.as_ref(),
                        req.headless_log,
                    );
                    if rc != 0 {
                        failed_cores.push(core);
                        per_core_failed = true;
                        any_stage_failed = true;
                    }
                }
                let dur = start_all.elapsed().as_secs();
                let (status, exit_code, detail) = if !per_core_failed {
                    ("PASS", 0, format!("{ncpus} cores tested individually"))
                } else {
                    let list = failed_cores
                        .iter()
                        .map(|c| c.to_string())
                        .collect::<Vec<_>>()
                        .join(" ");
                    ("FAIL", 1, format!("failed cores: {list}"))
                };
                stages.push(StageResult {
                    name: tool.stage_id().to_string(),
                    status: status.to_string(),
                    exit_code,
                    duration_secs: dur,
                    detail: detail.clone(),
                });
                emit(
                    tx.as_ref(),
                    RunnerEvent::StageFinished {
                        tool,
                        status: status.to_string(),
                        duration_secs: dur,
                        detail,
                    },
                );
            }
            TestTool::MemTest86Plus => {}
        }

        let _ = Command::new("sync").status();
    }

    // Stop watchers
    stop_flag.store(true, Ordering::Relaxed);
    if let Some(ref mut child) = dmesg_child {
        let _ = child.kill();
        let _ = child.wait();
    }
    let _ = hb_thread.join();

    // Kernel audit
    let dmesg_all = Command::new("dmesg")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let _ = fs::write(run_dir.join("dmesg-final.log"), &dmesg_all);

    let (edac_ce, edac_ue) = read_edac_counters();
    let (mce_errors, kernel_hw_errors) = count_dmesg_patterns(&dmesg_all);

    let overall_status =
        if any_stage_failed || edac_ue > 0 || mce_errors > 0 || kernel_hw_errors > 0 {
            "FAIL".to_string()
        } else {
            "PASS".to_string()
        };

    let fault_domain = classify_fault_domain(
        &overall_status,
        ram_failed,
        yc_failed,
        cpu_failed,
        per_core_failed,
        edac_ue,
        mce_errors,
    )
    .to_string();

    let summary = RunSummary {
        run_id: req.run_id.clone(),
        machine_hash: req.hw.machine_hash.clone(),
        status: overall_status,
        profile: req.profile.clone(),
        after_memtest: req.memtest_result.is_some(),
        stages,
        failed_cores,
        edac_ce_count: edac_ce,
        edac_ue_count: edac_ue,
        mce_errors,
        kernel_hw_errors,
        memtest86plus: req.memtest_result.clone(),
        components: req.hw.components.clone(),
    };

    let _ = write_summary_files(&run_dir, &summary, &fault_domain);

    // Clear active-run.json and BootNext on completion
    ActiveRunPlan::delete_for_machine(&req.burnlog_dir, &req.hw.machine_hash);
    clear_bootnext(&req.efivars_dir);
    let _ = Command::new("sync").status();

    log_headless(
        req.headless_log,
        &format!(
            "Burnstick run {} finished: {} (fault: {})",
            summary.run_id, summary.status, fault_domain
        ),
    );

    emit(
        tx.as_ref(),
        RunnerEvent::RunFinished {
            summary: Box::new(summary.clone()),
            fault_domain,
            run_dir_rel,
        },
    );

    summary
}

pub fn write_summary_files(
    run_dir: &Path,
    summary: &RunSummary,
    fault_domain: &str,
) -> std::io::Result<()> {
    let summary_json = serde_json::to_string_pretty(summary)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let mut sf = File::create(run_dir.join("summary.json"))?;
    sf.write_all(summary_json.as_bytes())?;
    sf.write_all(b"\n")?;
    sf.sync_all()?;

    let failed_cores_str = if summary.failed_cores.is_empty() {
        "none".to_string()
    } else {
        summary
            .failed_cores
            .iter()
            .map(|c| c.to_string())
            .collect::<Vec<_>>()
            .join(",")
    };

    let mut report = format!(
        "============================================================\n\
         BURNSTICK HARDWARE BURN-IN REPORT\n\
         ============================================================\n\
         Machine Hash:     {}\n\
         Run ID:           {}\n\
         Profile:          {}\n\
         After MemTest86+: {}\n\
         Overall Status:   {}\n\
         Fault Isolation:  {}\n\
         EDAC CE / UE:     {} / {}\n\
         Kernel MCE:       {}\n\
         Kernel HW Errs:   {}\n\
         Failed Cores:     {}\n\
         ============================================================\n",
        summary.machine_hash,
        summary.run_id,
        summary.profile,
        summary.after_memtest,
        summary.status,
        fault_domain,
        summary.edac_ce_count,
        summary.edac_ue_count,
        summary.mce_errors,
        summary.kernel_hw_errors,
        failed_cores_str,
    );

    report.push_str(&format_component_serials_section(&summary.components));

    if let Some(ref mt) = summary.memtest86plus {
        report.push_str(&format!(
            "\n=== MEMTEST86+ RESULT ===\n\
             MemTest86+ Status: {}\n\
             Passes Completed:  {}\n\
             Errors:            {}\n\
             Elapsed:           {}s\n\
             Source:            {}\n",
            mt.status, mt.passes_completed, mt.error_count, mt.elapsed_secs, mt.source
        ));
    }

    let mut rf = File::create(run_dir.join("REPORT.txt"))?;
    rf.write_all(report.as_bytes())?;
    rf.sync_all()?;
    Ok(())
}

fn or_na(val: &str) -> &str {
    if val.is_empty() {
        "n/a"
    } else {
        val
    }
}

fn format_component_serials_section(components: &ComponentInventory) -> String {
    let mut out = String::from("\n=== COMPONENT SERIALS ===\n");
    let board_label = [
        components.board.vendor.as_str(),
        components.board.name.as_str(),
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join(" ");
    out.push_str(&format!(
        "Motherboard:      {} (BIOS {})\n\
         Board Serial:     {}\n\
         Product UUID:     {}\n\
         CPU:              {} ({} threads, socket {})\n\
         CPU Serial:       {}\n\
         CPU Processor ID: {}\n",
        if board_label.is_empty() {
            "unknown"
        } else {
            &board_label
        },
        or_na(&components.board.bios_version),
        or_na(&components.board.serial),
        or_na(&components.board.product_uuid),
        or_na(&components.cpu.model),
        components.cpu.cores,
        or_na(&components.cpu.socket),
        or_na(&components.cpu.serial),
        or_na(&components.cpu.processor_id),
    ));

    if components.dimms.is_empty() {
        out.push_str("Memory DIMMs:     none detected\n");
    } else {
        out.push_str(&format!("Memory DIMMs ({}):\n", components.dimms.len()));
        for dimm in &components.dimms {
            let slot = if dimm.bank_locator.is_empty() {
                or_na(&dimm.locator).to_string()
            } else {
                format!("{} ({})", or_na(&dimm.locator), dimm.bank_locator)
            };
            let ident = [dimm.manufacturer.as_str(), dimm.part_number.as_str()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            out.push_str(&format!(
                "  - {}: {} | {} | {} | S/N: {}\n",
                slot,
                if ident.is_empty() { "unknown" } else { &ident },
                or_na(&dimm.size),
                or_na(&dimm.speed),
                or_na(&dimm.serial),
            ));
        }
    }

    if !components.gpus.is_empty() {
        out.push_str(&format!(
            "GPUs:             {}\n",
            components.gpus.join("; ")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fault_domain_classification_matches_runner() {
        assert_eq!(
            classify_fault_domain("PASS", false, false, false, false, 0, 0),
            "NONE (Hardware Healthy)"
        );
        assert_eq!(
            classify_fault_domain("FAIL", true, false, false, false, 2, 0),
            "RAM DIMM / Memory Stick"
        );
        assert_eq!(
            classify_fault_domain("FAIL", false, false, false, true, 0, 0),
            "Single CPU Core"
        );
        assert_eq!(
            classify_fault_domain("FAIL", false, true, false, false, 0, 1),
            "CPU IMC / Motherboard / Power"
        );
    }

    #[test]
    fn dmesg_pattern_counter_detects_mce_and_hw_errors() {
        let sample = "kernel: mce: [Hardware Error]: CPU 0\nkernel: EDAC MC0: 1 UE memory read\n";
        let (mce, hw) = count_dmesg_patterns(sample);
        assert_eq!(mce, 1);
        assert_eq!(hw, 2);
    }

    #[test]
    fn write_summary_files_records_component_serials_in_json_and_report() {
        use crate::hardware::{BoardInfo, CpuInfo, DimmInfo};

        let dir =
            std::env::temp_dir().join(format!("burnstick-tui-summary-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let summary = RunSummary {
            run_id: "20261211T050000Z".to_string(),
            machine_hash: "deadbeef1234".to_string(),
            status: "PASS".to_string(),
            profile: "standard".to_string(),
            after_memtest: false,
            stages: vec![],
            failed_cores: vec![],
            edac_ce_count: 0,
            edac_ue_count: 0,
            mce_errors: 0,
            kernel_hw_errors: 0,
            memtest86plus: None,
            components: ComponentInventory {
                board: BoardInfo {
                    vendor: "ASUS".to_string(),
                    name: "ProArt X670E".to_string(),
                    serial: "MB-SN-777".to_string(),
                    bios_version: "1904".to_string(),
                    product_uuid: "1111-2222".to_string(),
                },
                cpu: CpuInfo {
                    model: "AMD Ryzen 9 9950X".to_string(),
                    socket: "AM5".to_string(),
                    serial: "CPU-SN-9950".to_string(),
                    processor_id: "40 0F B4 00".to_string(),
                    cores: 32,
                },
                dimms: vec![DimmInfo {
                    locator: "DIMM_A2".to_string(),
                    bank_locator: "P0 CHANNEL A".to_string(),
                    manufacturer: "Corsair".to_string(),
                    part_number: "CMK64GX5M2B6000Z30".to_string(),
                    serial: "DIMM-SN-001".to_string(),
                    size: "32 GB".to_string(),
                    speed: "6000 MT/s".to_string(),
                }],
                gpus: vec!["VGA compatible controller: NVIDIA RTX".to_string()],
            },
        };

        write_summary_files(&dir, &summary, "NONE (Hardware Healthy)").unwrap();

        let raw_json = fs::read_to_string(dir.join("summary.json")).unwrap();
        let parsed: RunSummary = serde_json::from_str(&raw_json).unwrap();
        assert_eq!(parsed.components.board.serial, "MB-SN-777");
        assert_eq!(parsed.components.cpu.serial, "CPU-SN-9950");
        assert_eq!(parsed.components.dimms.len(), 1);
        assert_eq!(parsed.components.dimms[0].serial, "DIMM-SN-001");
        assert_eq!(parsed.components.dimms[0].locator, "DIMM_A2");

        let report_txt = fs::read_to_string(dir.join("REPORT.txt")).unwrap();
        assert!(report_txt.contains("=== COMPONENT SERIALS ==="));
        assert!(report_txt.contains("MB-SN-777"));
        assert!(report_txt.contains("CPU-SN-9950"));
        assert!(report_txt.contains("40 0F B4 00"));
        assert!(report_txt.contains("DIMM_A2"));
        assert!(report_txt.contains("CMK64GX5M2B6000Z30"));
        assert!(report_txt.contains("DIMM-SN-001"));

        let _ = fs::remove_dir_all(&dir);
    }
}
