use crate::config::{
    write_grub_override_cfg, write_grubenv_next_boot, ActiveRunPlan, BurnstickConfig, RunPhase,
    TestTool, ToolConfig,
};
use crate::hardware::{HardwareInfo, SystemTelemetry};
use crate::iso_boot::{
    ensure_ventoy_mounted, scan_boot_images, write_ventoy_default_image, BootImageEntry,
};
use crate::runner::{RunRequest, RunnerEvent};
use crate::time_util::utc_run_id_now;
use crate::uefi::{clear_memtest_nvram_var, parse_memtest_nvram_file, MemtestResult, PowerAction};
use crossterm::event::{KeyCode, KeyEvent};
use std::path::PathBuf;
use std::time::Instant;

const MAX_LOG_LINES: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppMode {
    Setup,
    EditingValue,
    BootIsos,
    PowerMenu,
    Running,
    FinalReport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    Pending,
    Running,
    Pass,
    Fail,
    Skipped,
}

impl ToolStatus {
    pub fn badge(self) -> &'static str {
        match self {
            ToolStatus::Pending => "PENDING",
            ToolStatus::Running => "RUNNING",
            ToolStatus::Pass => "PASS",
            ToolStatus::Fail => "FAIL",
            ToolStatus::Skipped => "SKIPPED",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolItemState {
    pub config: ToolConfig,
    pub status: ToolStatus,
    pub detail: String,
    pub duration_secs: u64,
    pub logs: Vec<String>,
    pub scroll_offset: u16,
}

impl ToolItemState {
    pub fn new(config: ToolConfig) -> Self {
        Self {
            config,
            status: ToolStatus::Pending,
            detail: String::new(),
            duration_secs: 0,
            logs: Vec::new(),
            scroll_offset: 0,
        }
    }

    pub fn push_log(&mut self, line: String) {
        self.logs.push(line);
        if self.logs.len() > MAX_LOG_LINES {
            let excess = self.logs.len() - MAX_LOG_LINES;
            self.logs.drain(0..excess);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppCommand {
    None,
    StartLinuxSuite,
    ExecutePower(PowerAction),
    ExitToShell,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppAction {
    MoveSelection(isize),
    SelectStage(usize),
    ToggleStage(usize),
    ToggleSelected,
    StepUpSelected,
    StepDownSelected,
    StartEditSelected,
    EditAppendDigit(char),
    EditBackspace,
    EditClear,
    EditConfirm,
    EditCancel,
    ApplyPreset(&'static str),
    StartRun,
    OpenPowerMenu,
    ClosePowerMenu,
    ExecutePower(PowerAction),
    ExitToShell,
    NewRun,
    ScrollLogs(i16),
    ScrollLogsX(i16),
    ToggleLogWrap,
    ToggleSensorsView,
    ScrollLogsToBottom,
    OpenBootIsos,
    CloseBootIsos,
    SelectIso(usize),
    RefreshIsos,
    BootSelectedIso,
}

pub struct App {
    pub mode: AppMode,
    pub hw: HardwareInfo,
    pub burnlog_dir: PathBuf,
    pub efivars_dir: PathBuf,
    pub ventoy_dir: PathBuf,
    pub iso_entries: Vec<BootImageEntry>,
    pub selected_iso: usize,
    pub profile_name: String,
    pub items: Vec<ToolItemState>,
    pub selected_index: usize,
    pub edit_buffer: String,
    pub memtest_result: Option<MemtestResult>,
    pub run_id: Option<String>,
    pub run_dir_rel: Option<String>,
    pub overall_status: Option<String>,
    pub fault_domain: Option<String>,
    pub max_temp_c: Option<i32>,
    pub telemetry: SystemTelemetry,
    pub show_sensors: bool,
    pub edac_ce: u64,
    pub edac_ue: u64,
    pub mce_errors: u64,
    pub kernel_hw_errors: u64,
    pub stage_started_at: Option<Instant>,
    pub stage_target_secs: u64,
    pub log_wrap: bool,
    pub log_scroll_x: usize,
    pub status_message: String,
}

impl App {
    pub fn new(
        hw: HardwareInfo,
        cfg: &BurnstickConfig,
        burnlog_dir: PathBuf,
        efivars_dir: PathBuf,
    ) -> Self {
        let items = cfg
            .to_tool_configs()
            .into_iter()
            .map(ToolItemState::new)
            .collect();
        Self {
            mode: AppMode::Setup,
            hw,
            burnlog_dir,
            efivars_dir,
            ventoy_dir: PathBuf::from("/mnt/ventoy"),
            iso_entries: Vec::new(),
            selected_iso: 0,
            profile_name: cfg.profile.clone(),
            items,
            selected_index: 0,
            edit_buffer: String::new(),
            memtest_result: None,
            run_id: None,
            run_dir_rel: None,
            overall_status: None,
            fault_domain: None,
            max_temp_c: None,
            telemetry: SystemTelemetry::default(),
            show_sensors: false,
            edac_ce: 0,
            edac_ue: 0,
            mce_errors: 0,
            kernel_hw_errors: 0,
            stage_started_at: None,
            stage_target_secs: 0,
            log_wrap: true,
            log_scroll_x: 0,
            status_message: "Tap stages to configure, or press Start Burn-In Run.".to_string(),
        }
    }

    /// Check `BURNLOG/machines/<live_hash>/active-run.json` ONLY for this machine's hardware hash.
    /// If `phase == AwaitingMemtest`, ingest UEFI NVRAM result, clear NVRAM, and prepare to run
    /// the remaining selected Linux tools.
    pub fn check_auto_resume(&mut self) -> bool {
        let Some(plan) = ActiveRunPlan::load_for_machine(&self.burnlog_dir, &self.hw.machine_hash)
        else {
            return false;
        };
        if plan.phase != RunPhase::AwaitingMemtest {
            return false;
        }

        // Reset next_boot=linux so subsequent boots open cleanly.
        let _ = write_grubenv_next_boot(&self.burnlog_dir, "linux");

        let mt = match parse_memtest_nvram_file(&self.efivars_dir) {
            Ok(res) => res,
            Err(_) => MemtestResult::missing_nvram(),
        };
        clear_memtest_nvram_var(&self.efivars_dir);

        self.profile_name = plan.profile;
        self.run_id = Some(plan.run_id);
        self.items = plan.tools.into_iter().map(ToolItemState::new).collect();

        if let Some(mt_item) = self
            .items
            .iter_mut()
            .find(|it| it.config.tool == TestTool::MemTest86Plus)
        {
            mt_item.status = if mt.passed() {
                ToolStatus::Pass
            } else {
                ToolStatus::Fail
            };
            mt_item.duration_secs = mt.elapsed_secs;
            mt_item.detail = format!(
                "{} pass(es), {} error(s), source={}",
                mt.passes_completed, mt.error_count, mt.source
            );
            mt_item.push_log(format!("MemTest86+ Status: {}", mt.status));
            mt_item.push_log(format!("Passes Completed:  {}", mt.passes_completed));
            mt_item.push_log(format!("Error Count:       {}", mt.error_count));
            mt_item.push_log(format!("Elapsed Seconds:   {}s", mt.elapsed_secs));
            mt_item.push_log(format!("First Error Addr:  {}", mt.first_err_addr));
            mt_item.push_log(format!("Last Error Addr:   {}", mt.last_err_addr));
            if !mt.detail.is_empty() {
                mt_item.push_log(format!("Detail:            {}", mt.detail));
            }
        }

        self.memtest_result = Some(mt);
        self.mode = AppMode::Running;
        self.status_message =
            "Resumed after MemTest86+. Running remaining Linux stress stages...".to_string();
        true
    }

    pub fn build_run_request(&self) -> RunRequest {
        let run_id = self.run_id.clone().unwrap_or_else(utc_run_id_now);
        RunRequest {
            burnlog_dir: self.burnlog_dir.clone(),
            efivars_dir: self.efivars_dir.clone(),
            hw: self.hw.clone(),
            run_id,
            profile: self.profile_name.clone(),
            tools: self.items.iter().map(|i| i.config.clone()).collect(),
            memtest_result: self.memtest_result.clone(),
            headless_log: false,
        }
    }

    pub fn set_ventoy_dir(&mut self, dir: PathBuf) {
        self.ventoy_dir = dir;
    }

    pub fn refresh_isos(&mut self) {
        let _ = ensure_ventoy_mounted(&self.ventoy_dir);
        self.iso_entries = scan_boot_images(&self.ventoy_dir);
        if self.selected_iso >= self.iso_entries.len() {
            self.selected_iso = 0;
        }
        if self.iso_entries.is_empty() {
            self.status_message = "No bootable ISO/IMG/EFI files found on Ventoy partition.".into();
        } else {
            self.status_message = format!(
                "Found {} bootable image(s). Tap an image and press Boot Selected ISO.",
                self.iso_entries.len()
            );
        }
    }

    pub fn boot_selected_iso(&mut self) -> AppCommand {
        let Some(entry) = self.iso_entries.get(self.selected_iso).cloned() else {
            self.status_message = "No ISO selected.".into();
            return AppCommand::None;
        };
        if let Err(e) = write_ventoy_default_image(&self.ventoy_dir, &entry.rel_path, 1) {
            self.status_message = format!("Failed to arm Ventoy for {}: {e}", entry.name);
            return AppCommand::None;
        }
        self.status_message = format!("Booting {} via Ventoy...", entry.name);
        AppCommand::ExecutePower(PowerAction::RebootToVentoy)
    }

    pub fn apply_preset(&mut self, name: &str) {
        let mut cfg = BurnstickConfig::default();
        cfg.apply_profile(name);
        self.profile_name = cfg.profile.clone();
        self.items = cfg
            .to_tool_configs()
            .into_iter()
            .map(ToolItemState::new)
            .collect();
        self.status_message = format!("Applied preset: {}", self.profile_name);
    }

    pub fn start_run(&mut self) -> AppCommand {
        let memtest_passes = self
            .items
            .iter()
            .find(|i| i.config.tool == TestTool::MemTest86Plus)
            .filter(|i| i.config.enabled)
            .map(|i| i.config.value as u32)
            .unwrap_or(0);

        let run_id = utc_run_id_now();
        self.run_id = Some(run_id.clone());

        if memtest_passes > 0 {
            let plan = ActiveRunPlan {
                machine_hash: self.hw.machine_hash.clone(),
                run_id,
                profile: self.profile_name.clone(),
                tools: self.items.iter().map(|i| i.config.clone()).collect(),
                memtest_passes,
                phase: RunPhase::AwaitingMemtest,
            };
            if let Err(e) = plan.save(&self.burnlog_dir) {
                self.status_message = format!("Failed to save active-run.json: {e}");
                return AppCommand::None;
            }
            if let Err(e) = write_grub_override_cfg(&self.burnlog_dir, memtest_passes) {
                self.status_message = format!("Failed to write grub-override.cfg: {e}");
                return AppCommand::None;
            }
            if let Err(e) = write_grubenv_next_boot(&self.burnlog_dir, "memtest") {
                self.status_message = format!("Failed to arm grubenv: {e}");
                return AppCommand::None;
            }
            self.status_message = format!(
                "Armed MemTest86+ ({memtest_passes} pass(es)). Rebooting into MemTest86+..."
            );
            AppCommand::ExecutePower(PowerAction::RebootToMemtest)
        } else {
            // Mark MemTest86+ as skipped and run Linux tools immediately.
            if let Some(mt) = self
                .items
                .iter_mut()
                .find(|i| i.config.tool == TestTool::MemTest86Plus)
            {
                mt.status = ToolStatus::Skipped;
                mt.detail = "skipped (0 passes)".to_string();
            }
            self.memtest_result = None;
            self.mode = AppMode::Running;
            self.status_message = "Running Linux burn-in suite...".to_string();
            AppCommand::StartLinuxSuite
        }
    }

    pub fn reset_for_new_run(&mut self) {
        self.mode = AppMode::Setup;
        self.memtest_result = None;
        self.run_id = None;
        self.run_dir_rel = None;
        self.overall_status = None;
        self.fault_domain = None;
        self.stage_started_at = None;
        self.stage_target_secs = 0;
        for item in &mut self.items {
            item.status = ToolStatus::Pending;
            item.detail.clear();
            item.duration_secs = 0;
            item.logs.clear();
            item.scroll_offset = 0;
        }
        self.status_message = "Ready for a new run.".to_string();
    }

    pub fn apply_runner_event(&mut self, event: RunnerEvent) {
        match event {
            RunnerEvent::StageStarted { tool, target_secs } => {
                self.stage_started_at = Some(Instant::now());
                self.stage_target_secs = target_secs;
                if let Some((idx, item)) = self
                    .items
                    .iter_mut()
                    .enumerate()
                    .find(|(_, i)| i.config.tool == tool)
                {
                    item.status = ToolStatus::Running;
                    self.selected_index = idx;
                }
                self.status_message = format!("Running {}...", tool.display_name());
            }
            RunnerEvent::LogLine { tool, line } => {
                if let Some(item) = self.items.iter_mut().find(|i| i.config.tool == tool) {
                    item.push_log(line);
                }
            }
            RunnerEvent::StageFinished {
                tool,
                status,
                duration_secs,
                detail,
            } => {
                if let Some(item) = self.items.iter_mut().find(|i| i.config.tool == tool) {
                    item.status = match status.as_str() {
                        "PASS" => ToolStatus::Pass,
                        "FAIL" => ToolStatus::Fail,
                        "SKIPPED" => ToolStatus::Skipped,
                        _ => ToolStatus::Pending,
                    };
                    item.duration_secs = duration_secs;
                    item.detail = detail;
                }
            }
            RunnerEvent::Telemetry(snap) => {
                self.max_temp_c = snap.cpu_temp_c;
                self.edac_ce = snap.edac_ce;
                self.edac_ue = snap.edac_ue;
                self.telemetry = *snap;
            }
            RunnerEvent::RunFinished {
                summary,
                fault_domain,
                run_dir_rel,
            } => {
                self.overall_status = Some(summary.status);
                self.fault_domain = Some(fault_domain);
                self.run_dir_rel = Some(run_dir_rel.clone());
                self.edac_ce = summary.edac_ce_count;
                self.edac_ue = summary.edac_ue_count;
                self.mce_errors = summary.mce_errors;
                self.kernel_hw_errors = summary.kernel_hw_errors;
                self.stage_started_at = None;
                self.stage_target_secs = 0;
                self.mode = AppMode::FinalReport;
                self.status_message = format!("Results saved to BURNLOG/{run_dir_rel}");
            }
        }
    }

    pub fn handle_action(&mut self, action: AppAction) -> AppCommand {
        match action {
            AppAction::MoveSelection(delta) => {
                self.move_selection(delta);
                AppCommand::None
            }
            AppAction::SelectStage(idx) => {
                if idx < self.items.len() {
                    self.selected_index = idx;
                }
                AppCommand::None
            }
            AppAction::ToggleStage(idx) => {
                if self.mode == AppMode::Setup && idx < self.items.len() {
                    self.selected_index = idx;
                    self.toggle_selected_stage();
                }
                AppCommand::None
            }
            AppAction::ToggleSelected => {
                if self.mode == AppMode::Setup {
                    self.toggle_selected_stage();
                }
                AppCommand::None
            }
            AppAction::StepUpSelected => {
                if self.mode == AppMode::Setup {
                    if let Some(item) = self.items.get_mut(self.selected_index) {
                        item.config.step_up();
                        self.profile_name = "custom".to_string();
                    }
                }
                AppCommand::None
            }
            AppAction::StepDownSelected => {
                if self.mode == AppMode::Setup {
                    if let Some(item) = self.items.get_mut(self.selected_index) {
                        item.config.step_down();
                        self.profile_name = "custom".to_string();
                    }
                }
                AppCommand::None
            }
            AppAction::StartEditSelected => {
                if self.mode == AppMode::Setup {
                    if let Some(item) = self.items.get(self.selected_index) {
                        self.edit_buffer = item.config.value.to_string();
                        self.mode = AppMode::EditingValue;
                    }
                }
                AppCommand::None
            }
            AppAction::EditAppendDigit(c) => {
                if self.mode == AppMode::EditingValue
                    && c.is_ascii_digit()
                    && self.edit_buffer.len() < 6
                {
                    self.edit_buffer.push(c);
                }
                AppCommand::None
            }
            AppAction::EditBackspace => {
                if self.mode == AppMode::EditingValue {
                    self.edit_buffer.pop();
                }
                AppCommand::None
            }
            AppAction::EditClear => {
                if self.mode == AppMode::EditingValue {
                    self.edit_buffer.clear();
                }
                AppCommand::None
            }
            AppAction::EditConfirm => {
                if self.mode == AppMode::EditingValue {
                    if let Ok(val) = self.edit_buffer.parse::<u64>() {
                        if let Some(item) = self.items.get_mut(self.selected_index) {
                            item.config.value = val;
                            item.config.enabled = val > 0;
                            self.profile_name = "custom".to_string();
                        }
                    }
                    self.edit_buffer.clear();
                    self.mode = AppMode::Setup;
                }
                AppCommand::None
            }
            AppAction::EditCancel => {
                if self.mode == AppMode::EditingValue {
                    self.edit_buffer.clear();
                    self.mode = AppMode::Setup;
                }
                AppCommand::None
            }
            AppAction::ApplyPreset(name) => {
                if self.mode == AppMode::Setup {
                    self.apply_preset(name);
                }
                AppCommand::None
            }
            AppAction::StartRun => {
                if self.mode == AppMode::Setup {
                    self.start_run()
                } else {
                    AppCommand::None
                }
            }
            AppAction::OpenPowerMenu => {
                if matches!(self.mode, AppMode::Setup | AppMode::BootIsos) {
                    self.mode = AppMode::PowerMenu;
                }
                AppCommand::None
            }
            AppAction::ClosePowerMenu => {
                if self.mode == AppMode::PowerMenu {
                    self.mode = AppMode::Setup;
                }
                AppCommand::None
            }
            AppAction::ExecutePower(action) => AppCommand::ExecutePower(action),
            AppAction::ExitToShell => AppCommand::ExitToShell,
            AppAction::NewRun => {
                if self.mode == AppMode::FinalReport {
                    self.reset_for_new_run();
                }
                AppCommand::None
            }
            AppAction::ScrollLogs(delta) => {
                if matches!(self.mode, AppMode::Running | AppMode::FinalReport) {
                    if let Some(item) = self.items.get_mut(self.selected_index) {
                        if delta >= 0 {
                            item.scroll_offset = item.scroll_offset.saturating_add(delta as u16);
                        } else {
                            item.scroll_offset =
                                item.scroll_offset.saturating_sub(delta.unsigned_abs());
                        }
                    }
                }
                AppCommand::None
            }
            AppAction::ScrollLogsX(delta) => {
                if matches!(self.mode, AppMode::Running | AppMode::FinalReport) && !self.log_wrap {
                    if delta >= 0 {
                        self.log_scroll_x = self.log_scroll_x.saturating_add(delta as usize);
                    } else {
                        self.log_scroll_x = self
                            .log_scroll_x
                            .saturating_sub(delta.unsigned_abs() as usize);
                    }
                }
                AppCommand::None
            }
            AppAction::ToggleLogWrap => {
                self.log_wrap = !self.log_wrap;
                if self.log_wrap {
                    self.log_scroll_x = 0;
                }
                AppCommand::None
            }
            AppAction::ToggleSensorsView => {
                self.show_sensors = !self.show_sensors;
                AppCommand::None
            }
            AppAction::ScrollLogsToBottom => {
                if matches!(self.mode, AppMode::Running | AppMode::FinalReport) {
                    if let Some(item) = self.items.get_mut(self.selected_index) {
                        item.scroll_offset = 0;
                    }
                    self.log_scroll_x = 0;
                }
                AppCommand::None
            }
            AppAction::OpenBootIsos => {
                if matches!(self.mode, AppMode::Setup | AppMode::BootIsos) {
                    self.mode = AppMode::BootIsos;
                    self.refresh_isos();
                }
                AppCommand::None
            }
            AppAction::CloseBootIsos => {
                if self.mode == AppMode::BootIsos {
                    self.mode = AppMode::Setup;
                }
                AppCommand::None
            }
            AppAction::SelectIso(idx) => {
                if idx < self.iso_entries.len() {
                    self.selected_iso = idx;
                }
                AppCommand::None
            }
            AppAction::RefreshIsos => {
                if self.mode == AppMode::BootIsos {
                    self.refresh_isos();
                }
                AppCommand::None
            }
            AppAction::BootSelectedIso => {
                if self.mode == AppMode::BootIsos {
                    self.boot_selected_iso()
                } else {
                    AppCommand::None
                }
            }
        }
    }

    fn toggle_selected_stage(&mut self) {
        if let Some(item) = self.items.get_mut(self.selected_index) {
            item.config.enabled = !item.config.enabled;
            if item.config.enabled && item.config.value == 0 {
                item.config.value = match item.config.tool {
                    TestTool::MemTest86Plus => 1,
                    _ => 60,
                };
            }
            self.profile_name = "custom".to_string();
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> AppCommand {
        match self.mode {
            AppMode::Setup => self.handle_setup_key(key),
            AppMode::EditingValue => self.handle_edit_key(key),
            AppMode::BootIsos => self.handle_boot_isos_key(key),
            AppMode::PowerMenu => self.handle_power_menu_key(key),
            AppMode::Running => self.handle_running_key(key),
            AppMode::FinalReport => self.handle_report_key(key),
        }
    }

    fn handle_boot_isos_key(&mut self, key: KeyEvent) -> AppCommand {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                if self.selected_iso > 0 {
                    self.selected_iso -= 1;
                }
                AppCommand::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.selected_iso + 1 < self.iso_entries.len() {
                    self.selected_iso += 1;
                }
                AppCommand::None
            }
            KeyCode::Enter => self.handle_action(AppAction::BootSelectedIso),
            KeyCode::Char('r') | KeyCode::Char('R') => self.handle_action(AppAction::RefreshIsos),
            KeyCode::Esc | KeyCode::Char('i') | KeyCode::Char('I') => {
                self.handle_action(AppAction::CloseBootIsos)
            }
            KeyCode::Char('p') | KeyCode::Char('P') => self.handle_action(AppAction::OpenPowerMenu),
            _ => AppCommand::None,
        }
    }

    fn move_selection(&mut self, delta: isize) {
        if self.items.is_empty() {
            return;
        }
        let len = self.items.len() as isize;
        let next = (self.selected_index as isize + delta).clamp(0, len - 1);
        self.selected_index = next as usize;
    }

    fn handle_setup_key(&mut self, key: KeyEvent) -> AppCommand {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.handle_action(AppAction::MoveSelection(-1)),
            KeyCode::Down | KeyCode::Char('j') => self.handle_action(AppAction::MoveSelection(1)),
            KeyCode::Char(' ') => self.handle_action(AppAction::ToggleSelected),
            KeyCode::Char('+') | KeyCode::Char('=') => {
                self.handle_action(AppAction::StepUpSelected)
            }
            KeyCode::Char('-') | KeyCode::Char('_') => {
                self.handle_action(AppAction::StepDownSelected)
            }
            KeyCode::Char('e') | KeyCode::Char('E') => {
                self.handle_action(AppAction::StartEditSelected)
            }
            KeyCode::Char('1') => self.handle_action(AppAction::ApplyPreset("quick")),
            KeyCode::Char('2') => self.handle_action(AppAction::ApplyPreset("standard")),
            KeyCode::Char('3') => self.handle_action(AppAction::ApplyPreset("thorough")),
            KeyCode::Enter | KeyCode::Char('s') | KeyCode::Char('S') => {
                self.handle_action(AppAction::StartRun)
            }
            KeyCode::Char('p') | KeyCode::Char('P') => self.handle_action(AppAction::OpenPowerMenu),
            KeyCode::Char('i') | KeyCode::Char('I') => self.handle_action(AppAction::OpenBootIsos),
            KeyCode::Char('x') | KeyCode::Char('X') => self.handle_action(AppAction::ExitToShell),
            _ => AppCommand::None,
        }
    }

    fn handle_edit_key(&mut self, key: KeyEvent) -> AppCommand {
        match key.code {
            KeyCode::Char(c) if c.is_ascii_digit() => {
                self.handle_action(AppAction::EditAppendDigit(c))
            }
            KeyCode::Backspace => self.handle_action(AppAction::EditBackspace),
            KeyCode::Enter => self.handle_action(AppAction::EditConfirm),
            KeyCode::Esc => self.handle_action(AppAction::EditCancel),
            _ => AppCommand::None,
        }
    }

    fn handle_power_menu_key(&mut self, key: KeyEvent) -> AppCommand {
        match key.code {
            KeyCode::Esc | KeyCode::Char('p') | KeyCode::Char('P') => {
                self.handle_action(AppAction::ClosePowerMenu)
            }
            KeyCode::Char('s') | KeyCode::Char('S') => {
                self.handle_action(AppAction::ExecutePower(PowerAction::ShutDown))
            }
            KeyCode::Char('b') | KeyCode::Char('B') => {
                self.handle_action(AppAction::ExecutePower(PowerAction::RebootToBios))
            }
            KeyCode::Char('v') | KeyCode::Char('V') => {
                self.handle_action(AppAction::ExecutePower(PowerAction::RebootToVentoy))
            }
            KeyCode::Char('r') | KeyCode::Char('R') => {
                self.handle_action(AppAction::ExecutePower(PowerAction::RebootNormally))
            }
            KeyCode::Char('x') | KeyCode::Char('X') => self.handle_action(AppAction::ExitToShell),
            _ => AppCommand::None,
        }
    }

    fn handle_running_key(&mut self, key: KeyEvent) -> AppCommand {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.handle_action(AppAction::MoveSelection(-1)),
            KeyCode::Down | KeyCode::Char('j') => self.handle_action(AppAction::MoveSelection(1)),
            KeyCode::PageUp => self.handle_action(AppAction::ScrollLogs(10)),
            KeyCode::PageDown => self.handle_action(AppAction::ScrollLogs(-10)),
            _ => AppCommand::None,
        }
    }

    fn handle_report_key(&mut self, key: KeyEvent) -> AppCommand {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.handle_action(AppAction::MoveSelection(-1)),
            KeyCode::Down | KeyCode::Char('j') => self.handle_action(AppAction::MoveSelection(1)),
            KeyCode::PageUp => self.handle_action(AppAction::ScrollLogs(10)),
            KeyCode::PageDown => self.handle_action(AppAction::ScrollLogs(-10)),
            KeyCode::Char('s') | KeyCode::Char('S') => {
                self.handle_action(AppAction::ExecutePower(PowerAction::ShutDown))
            }
            KeyCode::Char('b') | KeyCode::Char('B') => {
                self.handle_action(AppAction::ExecutePower(PowerAction::RebootToBios))
            }
            KeyCode::Char('v') | KeyCode::Char('V') => {
                self.handle_action(AppAction::ExecutePower(PowerAction::RebootToVentoy))
            }
            KeyCode::Char('r') | KeyCode::Char('R') => {
                self.handle_action(AppAction::ExecutePower(PowerAction::RebootNormally))
            }
            KeyCode::Char('n') | KeyCode::Char('N') => self.handle_action(AppAction::NewRun),
            KeyCode::Char('x') | KeyCode::Char('X') => self.handle_action(AppAction::ExitToShell),
            _ => AppCommand::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::RunSummary;
    use crossterm::event::KeyModifiers;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn temp_dir(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("burnstick-app-{prefix}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_hw(hash: &str) -> HardwareInfo {
        HardwareInfo {
            machine_hash: hash.to_string(),
            cpu_model: "AMD Ryzen 9 9950X".to_string(),
            cpu_cores: 16,
            ram_total_mb: 65536,
            board_name: "X670E-TEST".to_string(),
            ..HardwareInfo::default()
        }
    }

    #[test]
    fn setup_presets_toggle_and_start_with_memtest_arms_reboot() {
        let dir = temp_dir("setup-mt");
        let efivars = dir.join("efivars");
        fs::create_dir_all(&efivars).unwrap();
        let cfg = BurnstickConfig::default();
        let mut app = App::new(sample_hw("112233445566"), &cfg, dir.clone(), efivars);

        // Press '1' for Quick preset
        app.handle_key(key(KeyCode::Char('1')));
        assert_eq!(app.profile_name, "quick");
        assert_eq!(app.items[0].config.value, 1);

        // Press '+' to bump MemTest86+ passes to 2
        app.handle_key(key(KeyCode::Char('+')));
        assert_eq!(app.items[0].config.value, 2);
        assert_eq!(app.profile_name, "custom");

        // Press 'S' to start -> arms MemTest86+ and requests RebootToMemtest
        let cmd = app.handle_key(key(KeyCode::Char('s')));
        assert_eq!(cmd, AppCommand::ExecutePower(PowerAction::RebootToMemtest));

        let plan = ActiveRunPlan::load_for_machine(&dir, "112233445566").unwrap();
        assert_eq!(plan.phase, RunPhase::AwaitingMemtest);
        assert_eq!(plan.memtest_passes, 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn auto_resume_only_matches_identical_hardware_hash() {
        let dir = temp_dir("resume");
        let efivars = dir.join("efivars");
        fs::create_dir_all(&efivars).unwrap();
        let cfg = BurnstickConfig::default();

        // Machine A arms MemTest86+
        let mut app_a = App::new(
            sample_hw("aaaa00001111"),
            &cfg,
            dir.clone(),
            efivars.clone(),
        );
        assert_eq!(
            app_a.start_run(),
            AppCommand::ExecutePower(PowerAction::RebootToMemtest)
        );

        // Machine B (different DIMM -> different hash) boots from the same USB: must NOT resume!
        let mut app_b = App::new(
            sample_hw("bbbb99998888"),
            &cfg,
            dir.clone(),
            efivars.clone(),
        );
        assert!(!app_b.check_auto_resume());
        assert_eq!(app_b.mode, AppMode::Setup);

        // Machine A boots back into Linux with a valid MemTest86+ NVRAM result: MUST resume!
        let mut nvram = Vec::with_capacity(52);
        nvram.extend_from_slice(&7u32.to_le_bytes());
        nvram.extend_from_slice(&0x4253_4D54u32.to_le_bytes());
        nvram.extend_from_slice(&1u32.to_le_bytes());
        nvram.extend_from_slice(&4u32.to_le_bytes());
        nvram.extend_from_slice(&0u32.to_le_bytes());
        nvram.extend_from_slice(&0u64.to_le_bytes());
        nvram.extend_from_slice(&120u64.to_le_bytes());
        nvram.extend_from_slice(&0u64.to_le_bytes());
        nvram.extend_from_slice(&0u64.to_le_bytes());
        fs::write(efivars.join(crate::uefi::MEMTEST_RESULT_VAR_NAME), nvram).unwrap();

        let mut app_a_resume = App::new(sample_hw("aaaa00001111"), &cfg, dir.clone(), efivars);
        assert!(app_a_resume.check_auto_resume());
        assert_eq!(app_a_resume.mode, AppMode::Running);
        assert_eq!(app_a_resume.items[0].status, ToolStatus::Pass);
        assert_eq!(
            app_a_resume
                .memtest_result
                .as_ref()
                .unwrap()
                .passes_completed,
            4
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn final_report_power_and_new_run_transitions() {
        let dir = temp_dir("report");
        let efivars = dir.join("efivars");
        let cfg = BurnstickConfig::default();
        let mut app = App::new(sample_hw("cccc11112222"), &cfg, dir.clone(), efivars);

        // Disable MemTest86+ and start directly into Running
        app.handle_key(key(KeyCode::Char(' ')));
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            AppCommand::StartLinuxSuite
        );
        assert_eq!(app.mode, AppMode::Running);

        // Finish run -> FinalReport
        app.apply_runner_event(RunnerEvent::RunFinished {
            summary: Box::new(RunSummary {
                run_id: "20261211T000000Z".to_string(),
                machine_hash: "cccc11112222".to_string(),
                status: "PASS".to_string(),
                profile: "custom".to_string(),
                after_memtest: false,
                stages: vec![],
                failed_cores: vec![],
                edac_ce_count: 0,
                edac_ue_count: 0,
                mce_errors: 0,
                kernel_hw_errors: 0,
                memtest86plus: None,
                components: crate::hardware::ComponentInventory::default(),
            }),
            fault_domain: "NONE (Hardware Healthy)".to_string(),
            run_dir_rel: "machines/cccc11112222/runs/20261211T000000Z".to_string(),
        });
        assert_eq!(app.mode, AppMode::FinalReport);

        assert_eq!(
            app.handle_key(key(KeyCode::Char('b'))),
            AppCommand::ExecutePower(PowerAction::RebootToBios)
        );
        assert_eq!(
            app.handle_key(key(KeyCode::Char('v'))),
            AppCommand::ExecutePower(PowerAction::RebootToVentoy)
        );
        assert_eq!(
            app.handle_key(key(KeyCode::Char('r'))),
            AppCommand::ExecutePower(PowerAction::RebootNormally)
        );
        assert_eq!(
            app.handle_key(key(KeyCode::Char('s'))),
            AppCommand::ExecutePower(PowerAction::ShutDown)
        );
        assert_eq!(
            app.handle_key(key(KeyCode::Char('x'))),
            AppCommand::ExitToShell
        );

        // [N] returns to Setup mode
        assert_eq!(app.handle_key(key(KeyCode::Char('n'))), AppCommand::None);
        assert_eq!(app.mode, AppMode::Setup);
        let _ = fs::remove_dir_all(dir);
    }
}
