use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestTool {
    MemTest86Plus,
    StressAppTest,
    YCruncherVt3,
    StressNgRam,
    CpuAllCore,
    PerCoreSweep,
}

impl TestTool {
    pub fn display_name(self) -> &'static str {
        match self {
            TestTool::MemTest86Plus => "MemTest86+",
            TestTool::StressAppTest => "stressapptest",
            TestTool::YCruncherVt3 => "y-cruncher VT3",
            TestTool::StressNgRam => "stress-ng RAM",
            TestTool::CpuAllCore => "CPU All-Core",
            TestTool::PerCoreSweep => "Per-Core Sweep",
        }
    }

    pub fn stage_id(self) -> &'static str {
        match self {
            TestTool::MemTest86Plus => "memtest86plus",
            TestTool::StressAppTest => "stressapptest",
            TestTool::YCruncherVt3 => "y-cruncher-vt3",
            TestTool::StressNgRam => "stress-ng-mem",
            TestTool::CpuAllCore => "cpu-stress",
            TestTool::PerCoreSweep => "per-core-sweep",
        }
    }

    pub fn unit_label(self) -> &'static str {
        match self {
            TestTool::MemTest86Plus => "passes",
            _ => "seconds",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            TestTool::MemTest86Plus => {
                "Bare-metal UEFI memory test. Reboots into MemTest86+ first, records the result in UEFI NVRAM, and auto-resumes into Linux for the remaining stages."
            }
            TestTool::StressAppTest => {
                "Google stressapptest (-W). Sustains high memory bandwidth and bus contention across ~90% of available RAM to catch unstable DIMMs and XMP/EXPO profiles."
            }
            TestTool::YCruncherVt3 => {
                "Optional y-cruncher VT3 stress test (loaded from BURNLOG/extras/y-cruncher). Heavily stresses CPU memory controller (IMC), Infinity Fabric, and RAM timing margins."
            }
            TestTool::StressNgRam => {
                "stress-ng verified memory pattern sweep (--vm-method all --verify). Exercises walking bit patterns across ~90% of available RAM."
            }
            TestTool::CpuAllCore => {
                "stress-ng all-core CPU verification (--cpu 0 --cpu-method all --verify). Validates multi-core thermal, VRM, and arithmetic stability."
            }
            TestTool::PerCoreSweep => {
                "Sequential single-core stress-ng matrixprod sweep pinned via taskset. Isolates individual weak or unstable CPU cores."
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolConfig {
    pub tool: TestTool,
    pub enabled: bool,
    /// Number of passes for MemTest86+, or duration in seconds for Linux stages.
    pub value: u64,
}

impl ToolConfig {
    pub fn step_up(&mut self) {
        let delta = match self.tool {
            TestTool::MemTest86Plus => 1,
            _ => {
                if self.value < 60 {
                    15
                } else if self.value < 600 {
                    60
                } else {
                    300
                }
            }
        };
        self.value = self.value.saturating_add(delta);
        if self.value > 0 {
            self.enabled = true;
        }
    }

    pub fn step_down(&mut self) {
        let delta = match self.tool {
            TestTool::MemTest86Plus => 1,
            _ => {
                if self.value <= 60 {
                    15
                } else if self.value <= 600 {
                    60
                } else {
                    300
                }
            }
        };
        self.value = self.value.saturating_sub(delta);
        if self.value == 0 {
            self.enabled = false;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayRotation {
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl DisplayRotation {
    pub fn from_degrees(val: &str) -> Option<Self> {
        match val.trim() {
            "0" => Some(Self::Deg0),
            "90" => Some(Self::Deg90),
            "180" => Some(Self::Deg180),
            "270" => Some(Self::Deg270),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiMode {
    Auto,
    Gui,
    Tui,
}

impl UiMode {
    pub fn parse(val: &str) -> Option<Self> {
        match val.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "gui" => Some(Self::Gui),
            "tui" => Some(Self::Tui),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BurnstickConfig {
    pub profile: String,
    pub memtest_passes: u32,
    pub stressapptest_secs: u64,
    pub ycruncher_secs: u64,
    pub stress_ng_mem_secs: u64,
    pub cpu_stress_secs: u64,
    pub per_core_secs: u64,
    pub auto_reboot_after_memtest: bool,
    pub poweroff_on_complete: bool,
    pub ui_mode: UiMode,
    pub display_rotation: DisplayRotation,
}

impl Default for BurnstickConfig {
    fn default() -> Self {
        Self {
            profile: "standard".to_string(),
            memtest_passes: 4,
            stressapptest_secs: 1800,
            ycruncher_secs: 1800,
            stress_ng_mem_secs: 1800,
            cpu_stress_secs: 1200,
            per_core_secs: 60,
            auto_reboot_after_memtest: true,
            poweroff_on_complete: false,
            ui_mode: UiMode::Auto,
            display_rotation: DisplayRotation::Deg0,
        }
    }
}

impl BurnstickConfig {
    pub fn load_from_file(path: &Path) -> Self {
        let mut cfg = Self::default();
        let Ok(content) = fs::read_to_string(path) else {
            return cfg;
        };
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((raw_key, raw_val)) = line.split_once('=') else {
                continue;
            };
            let key = raw_key.trim();
            let val = raw_val.trim().trim_matches('"');
            match key {
                "PROFILE" => cfg.profile = val.to_string(),
                "MEMTEST_PASSES" => {
                    if let Ok(v) = val.parse::<u32>() {
                        cfg.memtest_passes = v;
                    }
                }
                "STRESSAPPTEST_SECS" => {
                    if let Ok(v) = val.parse::<u64>() {
                        cfg.stressapptest_secs = v;
                    }
                }
                "YCRUNCHER_SECS" => {
                    if let Ok(v) = val.parse::<u64>() {
                        cfg.ycruncher_secs = v;
                    }
                }
                "STRESS_NG_MEM_SECS" => {
                    if let Ok(v) = val.parse::<u64>() {
                        cfg.stress_ng_mem_secs = v;
                    }
                }
                "CPU_STRESS_SECS" => {
                    if let Ok(v) = val.parse::<u64>() {
                        cfg.cpu_stress_secs = v;
                    }
                }
                "PER_CORE_SECS" => {
                    if let Ok(v) = val.parse::<u64>() {
                        cfg.per_core_secs = v;
                    }
                }
                "AUTO_REBOOT_AFTER_MEMTEST" => {
                    cfg.auto_reboot_after_memtest = val == "1" || val.eq_ignore_ascii_case("true");
                }
                "POWEROFF_ON_COMPLETE" => {
                    cfg.poweroff_on_complete = val == "1" || val.eq_ignore_ascii_case("true");
                }
                "UI_MODE" => {
                    if let Some(m) = UiMode::parse(val) {
                        cfg.ui_mode = m;
                    }
                }
                "DISPLAY_ROTATION" => {
                    if let Some(r) = DisplayRotation::from_degrees(val) {
                        cfg.display_rotation = r;
                    }
                }
                _ => {}
            }
        }
        cfg
    }

    pub fn apply_profile(&mut self, name: &str) {
        match name {
            "quick" => {
                self.profile = "quick".to_string();
                self.memtest_passes = 1;
                self.stressapptest_secs = 60;
                self.ycruncher_secs = 60;
                self.stress_ng_mem_secs = 60;
                self.cpu_stress_secs = 60;
                self.per_core_secs = 15;
                self.auto_reboot_after_memtest = true;
            }
            "standard" => {
                self.profile = "standard".to_string();
                self.memtest_passes = 4;
                self.stressapptest_secs = 1800;
                self.ycruncher_secs = 1800;
                self.stress_ng_mem_secs = 1800;
                self.cpu_stress_secs = 1200;
                self.per_core_secs = 60;
                self.auto_reboot_after_memtest = true;
            }
            "thorough" => {
                self.profile = "thorough".to_string();
                self.memtest_passes = 8;
                self.stressapptest_secs = 7200;
                self.ycruncher_secs = 7200;
                self.stress_ng_mem_secs = 7200;
                self.cpu_stress_secs = 3600;
                self.per_core_secs = 180;
                self.auto_reboot_after_memtest = true;
            }
            "smoke" => {
                self.profile = "smoke".to_string();
                self.memtest_passes = 0;
                self.stressapptest_secs = 5;
                self.ycruncher_secs = 5;
                self.stress_ng_mem_secs = 5;
                self.cpu_stress_secs = 5;
                self.per_core_secs = 2;
                self.poweroff_on_complete = true;
            }
            _ => {}
        }
    }

    pub fn to_tool_configs(&self) -> Vec<ToolConfig> {
        vec![
            ToolConfig {
                tool: TestTool::MemTest86Plus,
                enabled: self.memtest_passes > 0,
                value: u64::from(self.memtest_passes),
            },
            ToolConfig {
                tool: TestTool::StressAppTest,
                enabled: self.stressapptest_secs > 0,
                value: self.stressapptest_secs,
            },
            ToolConfig {
                tool: TestTool::YCruncherVt3,
                enabled: self.ycruncher_secs > 0,
                value: self.ycruncher_secs,
            },
            ToolConfig {
                tool: TestTool::StressNgRam,
                enabled: self.stress_ng_mem_secs > 0,
                value: self.stress_ng_mem_secs,
            },
            ToolConfig {
                tool: TestTool::CpuAllCore,
                enabled: self.cpu_stress_secs > 0,
                value: self.cpu_stress_secs,
            },
            ToolConfig {
                tool: TestTool::PerCoreSweep,
                enabled: self.per_core_secs > 0,
                value: self.per_core_secs,
            },
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunPhase {
    AwaitingMemtest,
    RunningLinux,
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveRunPlan {
    pub machine_hash: String,
    pub run_id: String,
    pub profile: String,
    pub tools: Vec<ToolConfig>,
    pub memtest_passes: u32,
    pub phase: RunPhase,
}

impl ActiveRunPlan {
    pub fn file_path(burnlog_dir: &Path, machine_hash: &str) -> PathBuf {
        burnlog_dir
            .join("machines")
            .join(machine_hash)
            .join("active-run.json")
    }

    pub fn load_for_machine(burnlog_dir: &Path, live_hash: &str) -> Option<Self> {
        let path = Self::file_path(burnlog_dir, live_hash);
        let raw = fs::read_to_string(path).ok()?;
        let plan: Self = serde_json::from_str(&raw).ok()?;
        if plan.machine_hash == live_hash {
            Some(plan)
        } else {
            None
        }
    }

    pub fn save(&self, burnlog_dir: &Path) -> std::io::Result<PathBuf> {
        let path = Self::file_path(burnlog_dir, &self.machine_hash);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let mut file = fs::File::create(&path)?;
        file.write_all(json.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        Ok(path)
    }

    pub fn delete_for_machine(burnlog_dir: &Path, machine_hash: &str) {
        let path = Self::file_path(burnlog_dir, machine_hash);
        let _ = fs::remove_file(path);
    }
}

/// Write `BURNLOG/grub-override.cfg` with the configured MemTest86+ pass count.
pub fn write_grub_override_cfg(burnlog_dir: &Path, memtest_passes: u32) -> std::io::Result<()> {
    let path = burnlog_dir.join("grub-override.cfg");
    let content = format!("set MEMTEST_PASSES={memtest_passes}\nset AUTO_REBOOT_AFTER_MEMTEST=1\n");
    let mut file = fs::File::create(path)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

/// Write a standard 1024-byte GRUB environment block (`BURNLOG/grubenv`) setting `next_boot`.
pub fn write_grubenv_next_boot(burnlog_dir: &Path, target: &str) -> std::io::Result<()> {
    let path = burnlog_dir.join("grubenv");
    let header = format!("# GRUB Environment Block\nnext_boot={target}\n");
    let mut buf = header.into_bytes();
    if buf.len() < 1024 {
        buf.resize(1024, b'#');
    } else {
        buf.truncate(1024);
    }
    let mut file = fs::File::create(path)?;
    file.write_all(&buf)?;
    file.sync_all()?;
    Ok(())
}

/// Read `burnstick.profile=<name>` from `/proc/cmdline` if present.
pub fn read_cmdline_profile(cmdline: &str) -> Option<String> {
    read_cmdline_param(cmdline, "burnstick.profile=")
}

/// Read `burnstick.ui=<auto|gui|tui>` from `/proc/cmdline` if present.
pub fn read_cmdline_ui_mode(cmdline: &str) -> Option<UiMode> {
    read_cmdline_param(cmdline, "burnstick.ui=").and_then(|v| UiMode::parse(&v))
}

/// Read `burnstick.rotate=<0|90|180|270>` from `/proc/cmdline` if present.
pub fn read_cmdline_rotation(cmdline: &str) -> Option<DisplayRotation> {
    read_cmdline_param(cmdline, "burnstick.rotate=").and_then(|v| DisplayRotation::from_degrees(&v))
}

fn read_cmdline_param(cmdline: &str, prefix: &str) -> Option<String> {
    for token in cmdline.split_whitespace() {
        if let Some(val) = token.strip_prefix(prefix) {
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("burnstick-tui-{prefix}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn active_run_plan_roundtrip_and_hash_isolation() {
        let dir = temp_dir("active-run");
        let cfg = BurnstickConfig::default();
        let plan = ActiveRunPlan {
            machine_hash: "aaaa11112222".to_string(),
            run_id: "20261211T010203Z".to_string(),
            profile: "standard".to_string(),
            tools: cfg.to_tool_configs(),
            memtest_passes: 4,
            phase: RunPhase::AwaitingMemtest,
        };
        plan.save(&dir).unwrap();

        // Matching live hash loads the plan.
        let loaded = ActiveRunPlan::load_for_machine(&dir, "aaaa11112222").unwrap();
        assert_eq!(loaded, plan);

        // Different hardware hash does NOT match the old machine's plan.
        assert!(ActiveRunPlan::load_for_machine(&dir, "bbbb33334444").is_none());

        ActiveRunPlan::delete_for_machine(&dir, "aaaa11112222");
        assert!(ActiveRunPlan::load_for_machine(&dir, "aaaa11112222").is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn grubenv_is_exact_1024_bytes_and_override_written() {
        let dir = temp_dir("grub");
        write_grubenv_next_boot(&dir, "memtest").unwrap();
        let bytes = fs::read(dir.join("grubenv")).unwrap();
        assert_eq!(bytes.len(), 1024);
        assert!(String::from_utf8_lossy(&bytes).contains("next_boot=memtest\n"));

        write_grub_override_cfg(&dir, 6).unwrap();
        let ov = fs::read_to_string(dir.join("grub-override.cfg")).unwrap();
        assert!(ov.contains("set MEMTEST_PASSES=6\n"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parses_burnstick_conf_and_cmdline() {
        let dir = temp_dir("conf");
        let conf_path = dir.join("burnstick.conf");
        fs::write(
            &conf_path,
            "# comment\nPROFILE=quick\nMEMTEST_PASSES=2\nSTRESSAPPTEST_SECS=45\nPOWEROFF_ON_COMPLETE=1\n",
        )
        .unwrap();
        let cfg = BurnstickConfig::load_from_file(&conf_path);
        assert_eq!(cfg.profile, "quick");
        assert_eq!(cfg.memtest_passes, 2);
        assert_eq!(cfg.stressapptest_secs, 45);
        assert!(cfg.poweroff_on_complete);
        assert_eq!(
            read_cmdline_profile("quiet burnstick.profile=smoke console=tty0"),
            Some("smoke".to_string())
        );
        let _ = fs::remove_dir_all(dir);
    }
}
