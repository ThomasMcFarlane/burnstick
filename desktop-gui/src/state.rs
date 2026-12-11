use burnstick::config::{BurnstickConfig, Profile};
use burnstick::devices::{list_removable_devices, BlockDevice};
use burnstick::doctor::inspect_doctor_report;
use burnstick::flash::{reconfigure_stick, run_flash, FlashOptions, ReconfigureOptions};
use burnstick::logs::{
    load_machine_reports, BoardInfo, ComponentInventory, CpuInfo, DimmInfo, HeartbeatSample,
    MachineInfo, MachineReport, MemtestResult, RunReport, RunSummary, StageResult,
};
use rune::{TextEdit, Waker};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Flash,
    Reconfigure,
    Reports,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogSelection {
    ReportTxt,
    Stage(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YcruncherAction {
    Keep,
    Inject,
    Remove,
}

#[derive(Debug)]
pub enum WorkerEvent {
    DevicesLoaded(Result<Vec<BlockDevice>, String>),
    FlashFinished(Result<String, String>),
    ReconfigureFinished(Result<String, String>),
    DoctorFinished(Result<String, String>),
    ReportsLoaded(Result<Vec<MachineReport>, String>),
}

pub struct AppState {
    pub tab: Tab,
    pub waker: Option<Waker>,
    pub tx: Sender<WorkerEvent>,
    pub rx: Receiver<WorkerEvent>,

    // Shared device list
    pub devices: Vec<BlockDevice>,
    pub devices_loading: bool,
    pub devices_error: Option<String>,

    // Flash tab
    pub selected_device: Option<usize>,
    pub manual_device_path: TextEdit,
    pub install_ventoy: bool,
    pub ventoy_path: TextEdit,
    pub inject_ycruncher: bool,
    pub ycruncher_path: TextEdit,
    pub wipe_disk: bool,
    pub image_override: TextEdit,
    pub flash_busy: bool,
    pub flash_status: Option<String>,
    pub flash_error: Option<String>,

    // Reconfigure tab
    pub reconf_device_path: TextEdit,
    pub reconf_image_path: TextEdit,
    pub reconf_profile: Profile,
    pub reconf_ycruncher_action: YcruncherAction,
    pub reconf_ycruncher_path: TextEdit,
    pub reconf_busy: bool,
    pub reconf_status: Option<String>,
    pub reconf_error: Option<String>,
    pub doctor_busy: bool,
    pub doctor_report: Option<String>,
    pub doctor_error: Option<String>,

    // Reports tab
    pub burnlog_path: TextEdit,
    pub reports_loading: bool,
    pub reports_error: Option<String>,
    pub reports: Vec<MachineReport>,
    pub selected_machine: usize,
    pub selected_run: usize,
    pub log_expanded: bool,
    pub log_selection: LogSelection,
}

impl Default for AppState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        let devices = list_removable_devices().unwrap_or_default();
        let selected_device = if devices.is_empty() { None } else { Some(0) };
        let initial_reconf = devices
            .first()
            .map(|d| d.path.clone())
            .unwrap_or_else(|| "/dev/disk4".to_string());

        Self {
            tab: Tab::Flash,
            waker: None,
            tx,
            rx,
            devices,
            devices_loading: false,
            devices_error: None,
            selected_device,
            manual_device_path: TextEdit::new(""),
            install_ventoy: true,
            ventoy_path: TextEdit::new(""),
            inject_ycruncher: true,
            ycruncher_path: TextEdit::new(""),
            wipe_disk: false,
            image_override: TextEdit::new(""),
            flash_busy: false,
            flash_status: None,
            flash_error: None,
            reconf_device_path: TextEdit::new(&initial_reconf),
            reconf_image_path: TextEdit::new(""),
            reconf_profile: Profile::Standard,
            reconf_ycruncher_action: YcruncherAction::Keep,
            reconf_ycruncher_path: TextEdit::new(""),
            reconf_busy: false,
            reconf_status: None,
            reconf_error: None,
            doctor_busy: false,
            doctor_report: None,
            doctor_error: None,
            burnlog_path: TextEdit::new("/Volumes/BURNLOG"),
            reports_loading: false,
            reports_error: None,
            reports: Vec::new(),
            selected_machine: 0,
            selected_run: 0,
            log_expanded: true,
            log_selection: LogSelection::ReportTxt,
        }
    }
}

impl AppState {
    pub fn drain_worker_events(&mut self) -> bool {
        let mut changed = false;
        while let Ok(ev) = self.rx.try_recv() {
            changed = true;
            match ev {
                WorkerEvent::DevicesLoaded(res) => {
                    self.devices_loading = false;
                    match res {
                        Ok(devs) => {
                            self.devices_error = None;
                            self.devices = devs;
                            if self.devices.is_empty() {
                                self.selected_device = None;
                            } else if self
                                .selected_device
                                .is_none_or(|idx| idx >= self.devices.len())
                            {
                                self.selected_device = Some(0);
                            }
                            if self.reconf_device_path.text.trim().is_empty() {
                                if let Some(first) = self.devices.first() {
                                    self.reconf_device_path = TextEdit::new(&first.path);
                                }
                            }
                        }
                        Err(e) => {
                            self.devices_error = Some(e);
                        }
                    }
                }
                WorkerEvent::FlashFinished(res) => {
                    self.flash_busy = false;
                    match res {
                        Ok(msg) => {
                            self.flash_status = Some(msg);
                            self.flash_error = None;
                        }
                        Err(e) => {
                            self.flash_error = Some(e);
                        }
                    }
                }
                WorkerEvent::ReconfigureFinished(res) => {
                    self.reconf_busy = false;
                    match res {
                        Ok(msg) => {
                            self.reconf_status = Some(msg);
                            self.reconf_error = None;
                        }
                        Err(e) => {
                            self.reconf_error = Some(e);
                        }
                    }
                }
                WorkerEvent::DoctorFinished(res) => {
                    self.doctor_busy = false;
                    match res {
                        Ok(rep) => {
                            self.doctor_report = Some(rep);
                            self.doctor_error = None;
                        }
                        Err(e) => {
                            self.doctor_error = Some(e);
                        }
                    }
                }
                WorkerEvent::ReportsLoaded(res) => {
                    self.reports_loading = false;
                    match res {
                        Ok(reports) => {
                            self.reports_error = None;
                            self.reports = reports;
                            self.selected_machine = 0;
                            self.selected_run = 0;
                            self.log_selection = LogSelection::ReportTxt;
                        }
                        Err(e) => {
                            self.reports_error = Some(e);
                        }
                    }
                }
            }
        }
        changed
    }

    pub fn active_flash_device_path(&self) -> Option<String> {
        let manual = self.manual_device_path.text.trim();
        if !manual.is_empty() {
            return Some(manual.to_string());
        }
        self.selected_device
            .and_then(|idx| self.devices.get(idx))
            .map(|d| d.path.clone())
    }

    pub fn active_flash_device_size_bytes(&self) -> u64 {
        self.selected_device
            .and_then(|idx| self.devices.get(idx))
            .map(|d| d.size_bytes)
            .unwrap_or(64 * 1024 * 1024 * 1024)
    }

    pub fn refresh_devices(&mut self) {
        if self.devices_loading {
            return;
        }
        self.devices_loading = true;
        self.devices_error = None;
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let res = list_removable_devices().map_err(|e| format!("{e:#}"));
            let _ = tx.send(WorkerEvent::DevicesLoaded(res));
            if let Some(w) = waker {
                w();
            }
        });
    }

    pub fn start_flash(&mut self) {
        if self.flash_busy {
            return;
        }
        let Some(dev_path) = self.active_flash_device_path() else {
            self.flash_error = Some("Select a removable USB drive or enter a target path.".into());
            return;
        };

        let allow_non_removable = !self.manual_device_path.text.trim().is_empty();
        let image = non_empty(&self.image_override.text);
        let ventoy_path = non_empty(&self.ventoy_path.text).map(PathBuf::from);
        let ycruncher_path = non_empty(&self.ycruncher_path.text).map(PathBuf::from);
        let opts = FlashOptions {
            device: PathBuf::from(&dev_path),
            image,
            with_ycruncher: self.inject_ycruncher && ycruncher_path.is_none(),
            ycruncher_path: if self.inject_ycruncher {
                ycruncher_path
            } else {
                None
            },
            wipe: self.wipe_disk,
            allow_non_removable,
            yes: true,
            smoke: false,
            no_ventoy: !self.install_ventoy,
            ventoy_path: if self.install_ventoy {
                ventoy_path
            } else {
                None
            },
        };

        self.flash_busy = true;
        self.flash_error = None;
        self.flash_status = Some(format!(
            "Flashing {dev_path}{}...",
            if self.install_ventoy {
                " with unified Ventoy + Burnstick layout"
            } else {
                " with 2-partition Burnstick layout"
            }
        ));

        let tx = self.tx.clone();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let res = run_flash(opts)
                .map(|()| format!("Flash completed and GPT header verified on {dev_path}."))
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(WorkerEvent::FlashFinished(res));
            if let Some(w) = waker {
                w();
            }
        });
    }

    pub fn start_reconfigure(&mut self) {
        if self.reconf_busy {
            return;
        }
        let dev = self.reconf_device_path.text.trim().to_string();
        if dev.is_empty() {
            self.reconf_error = Some("Enter a target burnstick device or image path.".into());
            return;
        }

        let image = non_empty(&self.reconf_image_path.text);
        let yc_local = non_empty(&self.reconf_ycruncher_path.text).map(PathBuf::from);
        let (with_ycruncher, ycruncher_path, remove_ycruncher) = match self.reconf_ycruncher_action
        {
            YcruncherAction::Keep => (false, None, false),
            YcruncherAction::Inject => (yc_local.is_none(), yc_local, false),
            YcruncherAction::Remove => (false, None, true),
        };
        let cfg = BurnstickConfig::for_profile(self.reconf_profile);

        let opts = ReconfigureOptions {
            image,
            config: Some(cfg),
            with_ycruncher,
            ycruncher_path,
            remove_ycruncher,
            allow_non_removable: true,
            yes: true,
        };

        self.reconf_busy = true;
        self.reconf_error = None;
        self.reconf_status = Some(format!("Updating {dev} in place..."));

        let tx = self.tx.clone();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let res = reconfigure_stick(PathBuf::from(&dev).as_path(), opts)
                .map(|rep| {
                    let mut parts = Vec::new();
                    if rep.updated_burnboot {
                        parts.push("BURNBOOT");
                    }
                    if rep.updated_ventoy_launcher {
                        parts.push("Ventoy launcher");
                    }
                    if rep.updated_config {
                        parts.push("burnstick.conf");
                    }
                    if rep.updated_ycruncher {
                        parts.push("y-cruncher injected");
                    }
                    if rep.removed_ycruncher {
                        parts.push("y-cruncher removed");
                    }
                    format!(
                        "Updated {} ({}). Ventoy ISOs and BURNLOG history preserved.",
                        dev,
                        parts.join(", ")
                    )
                })
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(WorkerEvent::ReconfigureFinished(res));
            if let Some(w) = waker {
                w();
            }
        });
    }

    pub fn start_doctor(&mut self) {
        if self.doctor_busy {
            return;
        }
        let dev = self.reconf_device_path.text.trim().to_string();
        if dev.is_empty() {
            self.doctor_error = Some("Enter a device or image path to inspect.".into());
            return;
        }

        self.doctor_busy = true;
        self.doctor_error = None;
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let res =
                inspect_doctor_report(PathBuf::from(&dev).as_path()).map_err(|e| format!("{e:#}"));
            let _ = tx.send(WorkerEvent::DoctorFinished(res));
            if let Some(w) = waker {
                w();
            }
        });
    }

    pub fn start_load_reports(&mut self) {
        if self.reports_loading {
            return;
        }
        let path = self.burnlog_path.text.trim().to_string();
        if path.is_empty() {
            self.reports_error = Some("Enter a mounted BURNLOG directory or raw .img path.".into());
            return;
        }
        self.reports_loading = true;
        self.reports_error = None;
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let res =
                load_machine_reports(PathBuf::from(&path).as_path()).map_err(|e| format!("{e:#}"));
            let _ = tx.send(WorkerEvent::ReportsLoaded(res));
            if let Some(w) = waker {
                w();
            }
        });
    }
}

fn non_empty(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Populate realistic USB drives and ready state for the `flash` headless screenshot scene.
pub fn scene_flash(s: &mut AppState) {
    s.tab = Tab::Flash;
    s.devices = vec![
        BlockDevice {
            path: "/dev/disk4".into(),
            size_bytes: 64 * 1024 * 1024 * 1024,
            model: "SanDisk Extreme PRO USB 3.2".into(),
            removable: true,
        },
        BlockDevice {
            path: "/dev/disk5".into(),
            size_bytes: 32 * 1024 * 1024 * 1024,
            model: "Samsung BAR Plus 32GB".into(),
            removable: true,
        },
    ];
    s.selected_device = Some(0);
    s.install_ventoy = true;
    s.inject_ycruncher = true;
    s.wipe_disk = false;
    s.flash_status = Some(
        "Ready to create a unified 4-partition Ventoy + Burnstick UEFI stick on /dev/disk4.".into(),
    );
    s.flash_error = None;
}

/// Populate realistic multi-machine telemetry and heartbeat data for the `reports` screenshot scene.
pub fn scene_reports(s: &mut AppState) {
    s.tab = Tab::Reports;
    s.burnlog_path = TextEdit::new("/Volumes/BURNLOG");
    s.reports = demo_machine_reports();
    s.selected_machine = 0;
    s.selected_run = 0;
    s.log_expanded = true;
    s.log_selection = LogSelection::ReportTxt;
    s.reports_error = None;
}

pub fn demo_machine_reports() -> Vec<MachineReport> {
    let ws_heartbeat = vec![
        HeartbeatSample {
            timestamp: "2026-12-10T02:10:00Z".into(),
            stage: "stressapptest".into(),
            max_temp_c: Some(46.0),
            edac_ce: 0,
            edac_ue: 0,
        },
        HeartbeatSample {
            timestamp: "2026-12-10T02:15:00Z".into(),
            stage: "stressapptest".into(),
            max_temp_c: Some(61.0),
            edac_ce: 0,
            edac_ue: 0,
        },
        HeartbeatSample {
            timestamp: "2026-12-10T02:25:00Z".into(),
            stage: "stressapptest".into(),
            max_temp_c: Some(67.5),
            edac_ce: 0,
            edac_ue: 0,
        },
        HeartbeatSample {
            timestamp: "2026-12-10T02:35:00Z".into(),
            stage: "stressapptest".into(),
            max_temp_c: Some(69.0),
            edac_ce: 0,
            edac_ue: 0,
        },
        HeartbeatSample {
            timestamp: "2026-12-10T02:45:00Z".into(),
            stage: "y-cruncher-vt3".into(),
            max_temp_c: Some(78.5),
            edac_ce: 0,
            edac_ue: 0,
        },
        HeartbeatSample {
            timestamp: "2026-12-10T02:55:00Z".into(),
            stage: "y-cruncher-vt3".into(),
            max_temp_c: Some(84.0),
            edac_ce: 1,
            edac_ue: 0,
        },
        HeartbeatSample {
            timestamp: "2026-12-10T03:05:00Z".into(),
            stage: "y-cruncher-vt3".into(),
            max_temp_c: Some(86.2),
            edac_ce: 2,
            edac_ue: 0,
        },
        HeartbeatSample {
            timestamp: "2026-12-10T03:15:00Z".into(),
            stage: "stress-ng-mem".into(),
            max_temp_c: Some(75.0),
            edac_ce: 2,
            edac_ue: 0,
        },
        HeartbeatSample {
            timestamp: "2026-12-10T03:25:00Z".into(),
            stage: "stress-ng-mem".into(),
            max_temp_c: Some(73.5),
            edac_ce: 2,
            edac_ue: 0,
        },
        HeartbeatSample {
            timestamp: "2026-12-10T03:35:00Z".into(),
            stage: "cpu-stress".into(),
            max_temp_c: Some(82.0),
            edac_ce: 2,
            edac_ue: 0,
        },
        HeartbeatSample {
            timestamp: "2026-12-10T03:45:00Z".into(),
            stage: "cpu-stress".into(),
            max_temp_c: Some(83.4),
            edac_ce: 2,
            edac_ue: 0,
        },
        HeartbeatSample {
            timestamp: "2026-12-10T03:52:00Z".into(),
            stage: "per-core-sweep".into(),
            max_temp_c: Some(71.0),
            edac_ce: 2,
            edac_ue: 0,
        },
        HeartbeatSample {
            timestamp: "2026-12-10T04:00:00Z".into(),
            stage: "per-core-sweep".into(),
            max_temp_c: Some(66.5),
            edac_ce: 2,
            edac_ue: 0,
        },
    ];

    let fail_heartbeat = vec![
        HeartbeatSample {
            timestamp: "2026-12-09T18:00:00Z".into(),
            stage: "stressapptest".into(),
            max_temp_c: Some(49.0),
            edac_ce: 0,
            edac_ue: 0,
        },
        HeartbeatSample {
            timestamp: "2026-12-09T18:10:00Z".into(),
            stage: "stressapptest".into(),
            max_temp_c: Some(64.0),
            edac_ce: 1,
            edac_ue: 0,
        },
        HeartbeatSample {
            timestamp: "2026-12-09T18:20:00Z".into(),
            stage: "stressapptest".into(),
            max_temp_c: Some(68.5),
            edac_ce: 4,
            edac_ue: 1,
        },
        HeartbeatSample {
            timestamp: "2026-12-09T18:30:00Z".into(),
            stage: "y-cruncher-vt3".into(),
            max_temp_c: Some(79.0),
            edac_ce: 6,
            edac_ue: 2,
        },
        HeartbeatSample {
            timestamp: "2026-12-09T18:40:00Z".into(),
            stage: "stress-ng-mem".into(),
            max_temp_c: Some(72.0),
            edac_ce: 6,
            edac_ue: 2,
        },
    ];

    let machine_a_components = ComponentInventory {
        board: BoardInfo {
            vendor: "ASUSTeK".into(),
            name: "ProArt X870E-CREATOR WIFI".into(),
            serial: "240938110042".into(),
            bios_version: "1401".into(),
            product_uuid: "4c4c4544-0034-5210-8058-c3c04f4d3533".into(),
        },
        cpu: CpuInfo {
            model: "AMD Ryzen 9 9950X 16-Core".into(),
            socket: "AM5".into(),
            serial: "RYZ9-9950X-0412".into(),
            processor_id: "00B40F40-00000000".into(),
            cores: 32,
        },
        dimms: vec![
            DimmInfo {
                locator: "DIMM_A2".into(),
                bank_locator: "P0 CHANNEL A".into(),
                manufacturer: "G.Skill".into(),
                part_number: "F5-6000J3038F32G".into(),
                serial: "000018A4".into(),
                size: "32 GiB".into(),
                speed: "6000 MT/s".into(),
            },
            DimmInfo {
                locator: "DIMM_B2".into(),
                bank_locator: "P0 CHANNEL B".into(),
                manufacturer: "G.Skill".into(),
                part_number: "F5-6000J3038F32G".into(),
                serial: "000018A5".into(),
                size: "32 GiB".into(),
                speed: "6000 MT/s".into(),
            },
        ],
        gpus: vec!["NVIDIA GeForce RTX 5080 (16 GB)".into()],
    };

    let machine_b_components = ComponentInventory {
        board: BoardInfo {
            vendor: "MSI".into(),
            name: "MAG Z790 TOMAHAWK WIFI".into(),
            serial: "MB-790-8831".into(),
            bios_version: "7D91vH9".into(),
            product_uuid: "9a1f22b0-0011-4422-8833-112233445566".into(),
        },
        cpu: CpuInfo {
            model: "Intel Core i9-14900K".into(),
            socket: "LGA1700".into(),
            serial: "I9-14900K-8821".into(),
            processor_id: "BFEBFBFF000B0671".into(),
            cores: 32,
        },
        dimms: vec![
            DimmInfo {
                locator: "DIMM_A2".into(),
                bank_locator: "BANK 0".into(),
                manufacturer: "G.Skill".into(),
                part_number: "F5-6000J3038F32G".into(),
                serial: "000018A5".into(),
                size: "32 GiB".into(),
                speed: "6000 MT/s".into(),
            },
            DimmInfo {
                locator: "DIMM_B2".into(),
                bank_locator: "BANK 1".into(),
                manufacturer: "Crucial".into(),
                part_number: "CT16G56C46U5".into(),
                serial: "DIMM-B2-02".into(),
                size: "16 GiB".into(),
                speed: "5600 MT/s".into(),
            },
        ],
        gpus: vec!["Intel UHD Graphics 770".into()],
    };

    let machine_a = MachineReport {
        machine: MachineInfo {
            machine_hash: "a4f9c2e17b03".into(),
            product_uuid: "4c4c4544-0034-5210-8058-c3c04f4d3533".into(),
            product_name: "ProArt Workstation".into(),
            board_vendor: "ASUSTeK".into(),
            board_name: "ProArt X870E-CREATOR WIFI".into(),
            board_serial: "240938110042".into(),
            bios_version: "1401".into(),
            cpu_model: "AMD Ryzen 9 9950X 16-Core".into(),
            cpu_cores: 32,
            ram_total_mb: 65536,
            dimm_count: 2,
            dimm_sizes: vec!["32 GiB".into(), "32 GiB".into()],
            dimm_serials: vec!["000018A4".into(), "000018A5".into()],
            pci_gpus: vec!["NVIDIA GeForce RTX 5080 (16 GB)".into()],
            components: machine_a_components.clone(),
            first_seen: "2026-12-08T09:12:00Z".into(),
            last_seen: "2026-12-10T04:01:00Z".into(),
        },
        runs: vec![
            RunReport {
                run_id: "20261210T021000Z".into(),
                summary: RunSummary {
                    run_id: "20261210T021000Z".into(),
                    machine_hash: Some("a4f9c2e17b03".into()),
                    status: "PASS".into(),
                    profile: "Standard".into(),
                    after_memtest: true,
                    stages: vec![
                        StageResult {
                            name: "stressapptest".into(),
                            status: "PASS".into(),
                            exit_code: 0,
                            duration_secs: 1800,
                            detail: "0 miscompares, 58.2 GiB tested".into(),
                        },
                        StageResult {
                            name: "y-cruncher-vt3".into(),
                            status: "PASS".into(),
                            exit_code: 0,
                            duration_secs: 1800,
                            detail: "18 iterations verified".into(),
                        },
                        StageResult {
                            name: "stress-ng-mem".into(),
                            status: "PASS".into(),
                            exit_code: 0,
                            duration_secs: 1800,
                            detail: "vm + stream clean".into(),
                        },
                        StageResult {
                            name: "cpu-stress".into(),
                            status: "PASS".into(),
                            exit_code: 0,
                            duration_secs: 1200,
                            detail: "32 threads AVX-512 clean".into(),
                        },
                        StageResult {
                            name: "per-core-sweep".into(),
                            status: "PASS".into(),
                            exit_code: 0,
                            duration_secs: 480,
                            detail: "all 32 logical cores passed".into(),
                        },
                    ],
                    failed_cores: Vec::new(),
                    edac_ce_count: 2,
                    edac_ue_count: 0,
                    mce_errors: 0,
                    kernel_hw_errors: 0,
                    memtest86plus: Some(MemtestResult {
                        status: "PASS".into(),
                        passes_completed: 4,
                        error_count: 0,
                        elapsed_secs: 5412,
                        first_err_addr: "0x0".into(),
                        last_err_addr: "0x0".into(),
                        source: "efi-nvram".into(),
                        detail: "4/4 bare-metal passes clean".into(),
                    }),
                    components: machine_a_components.clone(),
                },
                memtest: Some(MemtestResult {
                    status: "PASS".into(),
                    passes_completed: 4,
                    error_count: 0,
                    elapsed_secs: 5412,
                    first_err_addr: "0x0".into(),
                    last_err_addr: "0x0".into(),
                    source: "efi-nvram".into(),
                    detail: "4/4 bare-metal passes clean".into(),
                }),
                heartbeat: ws_heartbeat,
                hardware_txt: Some(
                    "CPU: AMD Ryzen 9 9950X 16-Core (32 threads)\nBoard: ASUSTeK ProArt X870E-CREATOR WIFI (BIOS 1401)\nRAM: 65536 MiB (2x 32 GiB DDR5-6000 ECC)\n"
                        .into(),
                ),
                report_txt: Some(
                    "BURNSTICK COMBINED HARDWARE REPORT\n\
                     Machine:   a4f9c2e17b03 (ASUSTeK ProArt X870E-CREATOR WIFI)\n\
                     Run ID:    20261210T021000Z (profile=Standard)\n\
                     Verdict:   PASS\n\
                     MemTest86+: PASS (4 passes, 0 errors, 1h 30m 12s)\n\
                     EDAC:      2 correctable (CE), 0 uncorrectable (UE)\n\
                     MCE:       0 events\n\
                     Peak Temp: 86.2 C during y-cruncher-vt3\n"
                        .into(),
                ),
                stage_logs: vec![
                    (
                        "stage1-stressapptest.log".into(),
                        "Stats: Completed: 2048192.00M in 1800.01s 1137.88MB/s, with 0 hardware incidents, 0 errors.\nStatus: PASS - please verify no corrected errors\n"
                            .into(),
                    ),
                    (
                        "stage2-ycruncher-vt3.log".into(),
                        "y-cruncher v0.8.5.9543 VT3 Stress Test\nIteration 18: Residual check passed (0.000e+00).\nTotal errors: 0\n"
                            .into(),
                    ),
                ],
            },
            RunReport {
                run_id: "20261208T091200Z".into(),
                summary: RunSummary {
                    run_id: "20261208T091200Z".into(),
                    machine_hash: Some("a4f9c2e17b03".into()),
                    status: "PASS".into(),
                    profile: "Quick".into(),
                    after_memtest: true,
                    stages: vec![
                        StageResult {
                            name: "stressapptest".into(),
                            status: "PASS".into(),
                            exit_code: 0,
                            duration_secs: 60,
                            detail: "0 miscompares".into(),
                        },
                        StageResult {
                            name: "y-cruncher-vt3".into(),
                            status: "SKIPPED".into(),
                            exit_code: 0,
                            duration_secs: 0,
                            detail: "/extras/y-cruncher absent".into(),
                        },
                        StageResult {
                            name: "stress-ng-mem".into(),
                            status: "PASS".into(),
                            exit_code: 0,
                            duration_secs: 60,
                            detail: "clean".into(),
                        },
                        StageResult {
                            name: "cpu-stress".into(),
                            status: "PASS".into(),
                            exit_code: 0,
                            duration_secs: 60,
                            detail: "clean".into(),
                        },
                        StageResult {
                            name: "per-core-sweep".into(),
                            status: "PASS".into(),
                            exit_code: 0,
                            duration_secs: 15,
                            detail: "clean".into(),
                        },
                    ],
                    failed_cores: Vec::new(),
                    edac_ce_count: 0,
                    edac_ue_count: 0,
                    mce_errors: 0,
                    kernel_hw_errors: 0,
                    memtest86plus: Some(MemtestResult {
                        status: "PASS".into(),
                        passes_completed: 1,
                        error_count: 0,
                        elapsed_secs: 1320,
                        first_err_addr: "0x0".into(),
                        last_err_addr: "0x0".into(),
                        source: "efi-nvram".into(),
                        detail: "1/1 pass clean".into(),
                    }),
                    components: machine_a_components,
                },
                memtest: Some(MemtestResult {
                    status: "PASS".into(),
                    passes_completed: 1,
                    error_count: 0,
                    elapsed_secs: 1320,
                    first_err_addr: "0x0".into(),
                    last_err_addr: "0x0".into(),
                    source: "efi-nvram".into(),
                    detail: "1/1 pass clean".into(),
                }),
                heartbeat: Vec::new(),
                hardware_txt: None,
                report_txt: Some("Quick profile passed with 0 errors.\n".into()),
                stage_logs: Vec::new(),
            },
        ],
    };

    let machine_b = MachineReport {
        machine: MachineInfo {
            machine_hash: "7d3e91c04a18".into(),
            product_uuid: "9a1f22b0-0011-4422-8833-112233445566".into(),
            product_name: "Bench Rig B2".into(),
            board_vendor: "MSI".into(),
            board_name: "MAG Z790 TOMAHAWK WIFI".into(),
            board_serial: "MB-790-8831".into(),
            bios_version: "7D91vH9".into(),
            cpu_model: "Intel Core i9-14900K".into(),
            cpu_cores: 32,
            ram_total_mb: 49152,
            dimm_count: 2,
            dimm_sizes: vec!["32 GiB".into(), "16 GiB".into()],
            dimm_serials: vec!["000018A5".into(), "DIMM-B2-02".into()],
            pci_gpus: vec!["Intel UHD Graphics 770".into()],
            components: machine_b_components.clone(),
            first_seen: "2026-12-09T18:00:00Z".into(),
            last_seen: "2026-12-09T18:45:00Z".into(),
        },
        runs: vec![RunReport {
            run_id: "20261209T180000Z".into(),
            summary: RunSummary {
                run_id: "20261209T180000Z".into(),
                machine_hash: Some("7d3e91c04a18".into()),
                status: "FAIL".into(),
                profile: "Standard".into(),
                after_memtest: true,
                stages: vec![
                    StageResult {
                        name: "stressapptest".into(),
                        status: "FAIL".into(),
                        exit_code: 1,
                        duration_secs: 1422,
                        detail: "2 miscompares at 0x4a81f000".into(),
                    },
                    StageResult {
                        name: "y-cruncher-vt3".into(),
                        status: "PASS".into(),
                        exit_code: 0,
                        duration_secs: 600,
                        detail: "6 iterations ok".into(),
                    },
                    StageResult {
                        name: "stress-ng-mem".into(),
                        status: "FAIL".into(),
                        exit_code: 1,
                        duration_secs: 410,
                        detail: "bogo verification mismatch".into(),
                    },
                    StageResult {
                        name: "cpu-stress".into(),
                        status: "PASS".into(),
                        exit_code: 0,
                        duration_secs: 600,
                        detail: "clean".into(),
                    },
                    StageResult {
                        name: "per-core-sweep".into(),
                        status: "PASS".into(),
                        exit_code: 0,
                        duration_secs: 60,
                        detail: "all 32 logical cores passed".into(),
                    },
                ],
                failed_cores: Vec::new(),
                edac_ce_count: 6,
                edac_ue_count: 2,
                mce_errors: 0,
                kernel_hw_errors: 0,
                memtest86plus: Some(MemtestResult {
                    status: "FAIL".into(),
                    passes_completed: 2,
                    error_count: 14,
                    elapsed_secs: 2810,
                    first_err_addr: "0x00000004a81f0040".into(),
                    last_err_addr: "0x00000004a81ff9c0".into(),
                    source: "efi-nvram".into(),
                    detail: "Test 6 [Moving inversions, 32-bit pattern]".into(),
                }),
                components: machine_b_components,
            },
            memtest: Some(MemtestResult {
                status: "FAIL".into(),
                passes_completed: 2,
                error_count: 14,
                elapsed_secs: 2810,
                first_err_addr: "0x00000004a81f0040".into(),
                last_err_addr: "0x00000004a81ff9c0".into(),
                source: "efi-nvram".into(),
                detail: "Test 6 [Moving inversions, 32-bit pattern]".into(),
            }),
            heartbeat: fail_heartbeat,
            hardware_txt: None,
            report_txt: Some(
                "BURNSTICK COMBINED HARDWARE REPORT\nVerdict: FAIL (RAM DIMM / Memory Stick)\nMemTest86+: 14 errors at 0x00000004a81f0040..0x00000004a81ff9c0\n"
                    .into(),
            ),
            stage_logs: vec![(
                "stage1-stressapptest.log".into(),
                "Hardware Error: miscompare on DIMM B2 at physical address 0x4a81f000\nStatus: FAIL\n"
                    .into(),
            )],
        }],
    };

    vec![machine_a, machine_b]
}
