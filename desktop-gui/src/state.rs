use burnstick::config::{BurnstickConfig, Profile};
use burnstick::devices::{list_removable_devices, BlockDevice};
use burnstick::doctor::inspect_doctor_report;
use burnstick::flash::{reconfigure_stick, run_flash, FlashOptions, ReconfigureOptions};
use burnstick::logs::{
    load_machine_reports, BoardInfo, ComponentInventory, CpuInfo, DimmInfo, HeartbeatSample,
    MachineInfo, MachineReport, MemtestResult, RunReport, RunSummary, StageResult,
};
use burnstick::updater::{
    apply_update, check_for_updates_on_channel, compute_file_sha256, download_and_verify_update,
    ReleaseChannel, TargetKind, UpdateInfo,
};
use rune::{Image, ImageCache, TextEdit, Waker};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;

pub const APP_ICON_PNG: &[u8] = include_bytes!("../../favicon.png");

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

/// The active USB drive or raw image selected by the user.
/// All three tabs (Flash USB, Reconfigure, Machines & Reports) operate exclusively on this drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedDrive {
    pub path: String,
    pub model: String,
    pub size_bytes: Option<u64>,
    pub removable: bool,
}

impl SelectedDrive {
    pub fn from_device(dev: BlockDevice) -> Self {
        Self {
            path: dev.path,
            model: dev.model,
            size_bytes: Some(dev.size_bytes),
            removable: dev.removable,
        }
    }

    pub fn from_manual_path(path: String) -> Self {
        let meta_size = std::fs::metadata(&path)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len());
        let label = Path::new(&path)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .map(|n| n.to_string())
            .unwrap_or_else(|| path.clone());
        Self {
            path,
            model: label,
            size_bytes: meta_size,
            removable: false,
        }
    }

    pub fn human_size(&self) -> Option<String> {
        let bytes = self.size_bytes?;
        const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
        const MIB: f64 = 1024.0 * 1024.0;
        if bytes as f64 >= GIB {
            Some(format!("{:.1} GiB", bytes as f64 / GIB))
        } else {
            Some(format!("{:.1} MiB", bytes as f64 / MIB))
        }
    }
}

#[derive(Debug)]
pub enum WorkerEvent {
    DevicesLoaded(Result<Vec<BlockDevice>, String>),
    FlashFinished(Result<String, String>),
    EjectFinished(Result<String, String>),
    ReconfigureFinished(Result<String, String>),
    DoctorFinished(Result<String, String>),
    ReportsLoaded {
        drive_path: String,
        result: Result<Vec<MachineReport>, String>,
    },
    UpdateCheckFinished(Result<UpdateInfo, String>),
    UpdateInstallFinished {
        verified_sha256: Option<String>,
        result: Result<String, String>,
    },
}

pub struct AppState {
    pub tab: Tab,
    pub waker: Option<Waker>,
    pub tx: Sender<WorkerEvent>,
    pub rx: Receiver<WorkerEvent>,
    pub logo: Image,

    // Landing screen / drive selection
    pub devices: Vec<BlockDevice>,
    pub devices_loading: bool,
    pub devices_error: Option<String>,
    pub selected_drive: Option<SelectedDrive>,
    pub manual_device_path: TextEdit,

    // Flash tab (scoped to selected_drive)
    pub install_ventoy: bool,
    pub ventoy_path: TextEdit,
    pub inject_ycruncher: bool,
    pub ycruncher_path: TextEdit,
    pub wipe_disk: bool,
    pub image_override: TextEdit,
    pub flash_busy: bool,
    pub flash_completed: bool,
    pub flash_status: Option<String>,
    pub flash_error: Option<String>,
    pub eject_busy: bool,
    pub eject_status: Option<String>,
    pub eject_error: Option<String>,

    // Reconfigure tab (scoped to selected_drive)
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

    // Reports tab (scoped exclusively to selected_drive)
    pub reports_loaded_for: Option<String>,
    pub reports_loading: bool,
    pub reports_notice: Option<String>,
    pub reports: Vec<MachineReport>,
    pub selected_machine: usize,
    pub selected_run: usize,
    pub log_expanded: bool,
    pub log_selection: LogSelection,

    // Self-updater (available with or without a selected drive)
    pub showing_updates: bool,
    pub update_channel: ReleaseChannel,
    pub update_checking: bool,
    pub update_installing: bool,
    pub update_info: Option<UpdateInfo>,
    pub update_status: Option<String>,
    pub update_error: Option<String>,
    pub update_verified_sha256: Option<String>,
}

fn load_app_logo() -> Image {
    let cache = ImageCache::new(Arc::new(|| {}));
    let img = cache.load(APP_ICON_PNG);
    let _ = img.wait();
    img
}

impl Default for AppState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        let devices = list_removable_devices().unwrap_or_default();

        Self {
            tab: Tab::Flash,
            waker: None,
            tx,
            rx,
            logo: load_app_logo(),
            devices,
            devices_loading: false,
            devices_error: None,
            selected_drive: None,
            manual_device_path: TextEdit::new(""),
            install_ventoy: true,
            ventoy_path: TextEdit::new(""),
            inject_ycruncher: true,
            ycruncher_path: TextEdit::new(""),
            wipe_disk: false,
            image_override: TextEdit::new(""),
            flash_busy: false,
            flash_completed: false,
            flash_status: None,
            flash_error: None,
            eject_busy: false,
            eject_status: None,
            eject_error: None,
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
            reports_loaded_for: None,
            reports_loading: false,
            reports_notice: None,
            reports: Vec::new(),
            selected_machine: 0,
            selected_run: 0,
            log_expanded: true,
            log_selection: LogSelection::ReportTxt,
            showing_updates: false,
            update_channel: ReleaseChannel::default_for_version(env!("CARGO_PKG_VERSION")),
            update_checking: false,
            update_installing: false,
            update_info: None,
            update_status: None,
            update_error: None,
            update_verified_sha256: None,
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
                            self.flash_completed = true;
                            self.flash_status = Some(msg);
                            self.flash_error = None;
                            self.eject_status = None;
                            self.eject_error = None;
                        }
                        Err(e) => {
                            self.flash_completed = false;
                            self.flash_status = None;
                            self.flash_error = Some(e);
                        }
                    }
                }
                WorkerEvent::EjectFinished(res) => {
                    self.eject_busy = false;
                    match res {
                        Ok(msg) => {
                            self.eject_status = Some(msg);
                            self.eject_error = None;
                            self.refresh_devices();
                        }
                        Err(e) => {
                            self.eject_status = None;
                            self.eject_error = Some(e);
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
                            self.reconf_status = None;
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
                WorkerEvent::ReportsLoaded { drive_path, result } => {
                    if self.selected_drive.as_ref().map(|d| d.path.as_str())
                        != Some(drive_path.as_str())
                    {
                        continue;
                    }
                    self.reports_loading = false;
                    self.reports_loaded_for = Some(drive_path);
                    match result {
                        Ok(reports) => {
                            self.reports_notice = None;
                            self.reports = reports;
                            self.selected_machine = 0;
                            self.selected_run = 0;
                            self.log_selection = LogSelection::ReportTxt;
                        }
                        Err(note) => {
                            self.reports.clear();
                            self.reports_notice = Some(note);
                        }
                    }
                }
                WorkerEvent::UpdateCheckFinished(res) => {
                    self.update_checking = false;
                    match res {
                        Ok(info) => {
                            self.update_error = None;
                            self.update_verified_sha256 = None;
                            self.update_status = Some(if info.update_available {
                                format!(
                                    "{} update v{} is available (current: v{}).",
                                    info.channel.label(),
                                    info.latest_version,
                                    info.current_version
                                )
                            } else if info.is_different_version() {
                                format!(
                                    "{} release v{} is ready to install (current: v{}).",
                                    info.channel.label(),
                                    info.latest_version,
                                    info.current_version
                                )
                            } else {
                                format!(
                                    "Burnstick v{} is up to date on {}.",
                                    info.current_version,
                                    info.channel.label()
                                )
                            });
                            self.update_info = Some(info);
                        }
                        Err(e) => {
                            self.update_status = None;
                            self.update_error = Some(e);
                        }
                    }
                }
                WorkerEvent::UpdateInstallFinished {
                    verified_sha256,
                    result,
                } => {
                    self.update_installing = false;
                    if let Some(hash) = verified_sha256 {
                        self.update_verified_sha256 = Some(hash);
                    }
                    match result {
                        Ok(msg) => {
                            self.update_error = None;
                            self.update_status = Some(msg);
                        }
                        Err(e) => {
                            self.update_status = None;
                            self.update_error = Some(e);
                        }
                    }
                }
            }
        }
        changed
    }

    pub fn select_device(&mut self, idx: usize) {
        let Some(dev) = self.devices.get(idx).cloned() else {
            return;
        };
        self.set_selected_drive(SelectedDrive::from_device(dev));
    }

    pub fn select_manual_path(&mut self) {
        let raw = self.manual_device_path.text.trim().to_string();
        if raw.is_empty() {
            return;
        }
        self.set_selected_drive(SelectedDrive::from_manual_path(raw));
    }

    pub fn set_selected_drive(&mut self, drive: SelectedDrive) {
        self.selected_drive = Some(drive);
        self.showing_updates = false;
        self.tab = Tab::Flash;
        self.flash_completed = false;
        self.flash_status = None;
        self.flash_error = None;
        self.eject_busy = false;
        self.eject_status = None;
        self.eject_error = None;
        self.reconf_status = None;
        self.reconf_error = None;
        self.doctor_report = None;
        self.doctor_error = None;
        self.reports.clear();
        self.reports_notice = None;
        self.reports_loaded_for = None;
        self.selected_machine = 0;
        self.selected_run = 0;
        self.log_selection = LogSelection::ReportTxt;
        self.start_load_reports_for_selected_drive();
    }

    pub fn clear_selected_drive(&mut self) {
        self.selected_drive = None;
        self.showing_updates = false;
        self.tab = Tab::Flash;
        self.flash_completed = false;
        self.flash_status = None;
        self.flash_error = None;
        self.eject_busy = false;
        self.eject_status = None;
        self.eject_error = None;
        self.reconf_status = None;
        self.reconf_error = None;
        self.doctor_report = None;
        self.doctor_error = None;
        self.reports.clear();
        self.reports_notice = None;
        self.reports_loaded_for = None;
        self.reports_loading = false;
    }

    pub fn ensure_reports_loaded(&mut self) {
        let Some(drive) = &self.selected_drive else {
            return;
        };
        if self.reports_loaded_for.as_deref() != Some(drive.path.as_str()) && !self.reports_loading
        {
            self.start_load_reports_for_selected_drive();
        }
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
        let Some(drive) = self.selected_drive.clone() else {
            return;
        };

        let dev_path = drive.path.clone();
        let allow_non_removable = !drive.removable;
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
        self.flash_completed = false;
        self.flash_error = None;
        self.eject_busy = false;
        self.eject_status = None;
        self.eject_error = None;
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
            let res = run_flash_with_platform_auth(opts, &dev_path);
            let _ = tx.send(WorkerEvent::FlashFinished(res));
            if let Some(w) = waker {
                w();
            }
        });
    }

    pub fn start_eject(&mut self) {
        if self.eject_busy || self.flash_busy {
            return;
        }
        let Some(drive) = self.selected_drive.clone() else {
            return;
        };
        let dev_path = drive.path;
        self.eject_busy = true;
        self.eject_error = None;
        self.eject_status = Some(format!("Ejecting {dev_path}..."));

        let tx = self.tx.clone();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let res = burnstick::devices::eject_device(Path::new(&dev_path))
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(WorkerEvent::EjectFinished(res));
            if let Some(w) = waker {
                w();
            }
        });
    }

    pub fn start_reconfigure(&mut self) {
        if self.reconf_busy {
            return;
        }
        let Some(drive) = self.selected_drive.clone() else {
            return;
        };
        let dev = drive.path;

        let image = non_empty(&self.reconf_image_path.text);
        let yc_local = non_empty(&self.reconf_ycruncher_path.text).map(PathBuf::from);
        let (with_ycruncher, ycruncher_path, remove_ycruncher) = match self.reconf_ycruncher_action
        {
            YcruncherAction::Keep => (false, None, false),
            YcruncherAction::Inject => (yc_local.is_none(), yc_local, false),
            YcruncherAction::Remove => (false, None, true),
        };
        let profile_name = match self.reconf_profile {
            Profile::Quick => "quick",
            Profile::Standard => "standard",
            Profile::Thorough => "thorough",
            Profile::Smoke => "smoke",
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
            let res = run_reconfigure_with_platform_auth(&dev, profile_name, opts);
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
        let Some(drive) = self.selected_drive.clone() else {
            return;
        };
        let dev = drive.path;

        self.doctor_busy = true;
        self.doctor_error = None;
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let res = run_doctor_with_platform_auth(&dev);
            let _ = tx.send(WorkerEvent::DoctorFinished(res));
            if let Some(w) = waker {
                w();
            }
        });
    }

    pub fn start_load_reports_for_selected_drive(&mut self) {
        if self.reports_loading {
            return;
        }
        let Some(drive) = self.selected_drive.clone() else {
            return;
        };
        let drive_path = drive.path;
        self.reports_loading = true;
        self.reports_notice = None;
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let source = resolve_burnlog_source_for_drive(&drive_path);
            let result = load_machine_reports(&source).map_err(|e| format!("{e:#}"));
            let _ = tx.send(WorkerEvent::ReportsLoaded { drive_path, result });
            if let Some(w) = waker {
                w();
            }
        });
    }

    pub fn toggle_updates(&mut self) {
        if self.showing_updates {
            self.showing_updates = false;
        } else {
            self.open_updates();
        }
    }

    pub fn open_updates(&mut self) {
        self.showing_updates = true;
        if !self.update_checking && !self.update_installing {
            self.start_check_updates();
        }
    }

    pub fn set_update_channel(&mut self, channel: ReleaseChannel) {
        if self.update_channel == channel || self.update_installing {
            return;
        }
        self.update_channel = channel;
        self.update_info = None;
        self.update_error = None;
        self.update_verified_sha256 = None;
        self.update_checking = false;
        self.start_check_updates();
    }

    pub fn start_check_updates(&mut self) {
        if self.update_checking || self.update_installing {
            return;
        }
        let channel = self.update_channel;
        self.update_checking = true;
        self.update_error = None;
        self.update_status = Some(format!(
            "Checking GitHub Releases ({}) for updates...",
            channel.label()
        ));
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let res = check_for_updates_on_channel(TargetKind::Gui, channel)
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(WorkerEvent::UpdateCheckFinished(res));
            if let Some(w) = waker {
                w();
            }
        });
    }

    pub fn open_macos_privacy_settings(&self) {
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open")
                .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles")
                .spawn();
        }
    }

    pub fn start_install_update(&mut self) {
        if self.update_checking || self.update_installing {
            return;
        }
        let Some(info) = self.update_info.clone() else {
            return;
        };
        if !info.can_install() {
            return;
        }
        self.update_installing = true;
        self.update_error = None;
        self.update_status = Some(format!(
            "Downloading {} and verifying SHA-256...",
            info.asset_name
        ));
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let stage_dir =
                std::env::temp_dir().join(format!("burnstick-gui-update-{}", std::process::id()));
            let mut verified_sha256 = None;
            let result = match download_and_verify_update(&info, &stage_dir) {
                Ok(downloaded) => {
                    if info.checksums_url.is_some() {
                        verified_sha256 = compute_file_sha256(&downloaded).ok();
                    }
                    let apply_res = apply_update(&info, &downloaded, TargetKind::Gui)
                        .map_err(|e| format!("{e:#}"));
                    let _ = std::fs::remove_dir_all(&stage_dir);
                    #[cfg(target_os = "macos")]
                    if let Ok(ref msg) = apply_res {
                        if msg.contains("/Applications/Burnstick.app") {
                            let _ = std::process::Command::new("sh")
                                .arg("-c")
                                .arg("sleep 1 && open -n /Applications/Burnstick.app")
                                .spawn();
                            std::process::exit(0);
                        }
                    }
                    apply_res
                }
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&stage_dir);
                    Err(format!("{e:#}"))
                }
            };
            let _ = tx.send(WorkerEvent::UpdateInstallFinished {
                verified_sha256,
                result,
            });
            if let Some(w) = waker {
                w();
            }
        });
    }
}

/// Resolve the BURNLOG mount point belonging exclusively to `drive_path` when mounted,
/// falling back to `drive_path` itself (for raw `.img` files or directly readable devices).
fn resolve_burnlog_source_for_drive(drive_path: &str) -> PathBuf {
    #[cfg(target_os = "macos")]
    if let Some(mount) = find_macos_burnlog_mount(drive_path) {
        return mount;
    }
    #[cfg(target_os = "linux")]
    if let Some(mount) = find_linux_burnlog_mount(drive_path) {
        return mount;
    }
    PathBuf::from(drive_path)
}

#[cfg(target_os = "macos")]
fn find_macos_burnlog_mount(drive_path: &str) -> Option<PathBuf> {
    use std::process::Command;

    let normalized = drive_path
        .strip_prefix("/dev/rdisk")
        .map(|rest| format!("/dev/disk{rest}"))
        .unwrap_or_else(|| drive_path.to_string());
    let part_prefix = format!("{normalized}s");

    let out = Command::new("mount").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        // Format: `/dev/disk4s4 on /Volumes/BURNLOG (msdos, local, ...)`
        let Some((dev, rest)) = line.split_once(" on ") else {
            continue;
        };
        if !dev.starts_with(&part_prefix) {
            continue;
        }
        let mount_path = rest.split(" (").next().unwrap_or("").trim();
        let name = Path::new(mount_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if name.starts_with("BURNLOG") && Path::new(mount_path).is_dir() {
            return Some(PathBuf::from(mount_path));
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn find_linux_burnlog_mount(drive_path: &str) -> Option<PathBuf> {
    use std::process::Command;

    let out = Command::new("lsblk")
        .args(["-nrpo", "LABEL,MOUNTPOINT", drive_path])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let mut parts = line.splitn(2, ' ');
        let label = parts.next().unwrap_or("").trim();
        let mp = parts.next().unwrap_or("").trim();
        if label.eq_ignore_ascii_case("BURNLOG") && !mp.is_empty() && Path::new(mp).is_dir() {
            return Some(PathBuf::from(mp));
        }
    }
    None
}

fn non_empty(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn demo_devices() -> Vec<BlockDevice> {
    vec![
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
    ]
}

/// Populate removable USB drives with NO drive selected for the `landing` screenshot scene.
pub fn scene_landing(s: &mut AppState) {
    s.devices = demo_devices();
    s.selected_drive = None;
    s.showing_updates = false;
    s.tab = Tab::Flash;
    s.devices_error = None;
}

/// Populate the Self-Updates screen with a sample release for the `updates` screenshot scene.
pub fn scene_updates(s: &mut AppState) {
    s.devices = demo_devices();
    s.selected_drive = None;
    s.showing_updates = true;
    s.update_checking = false;
    s.update_installing = false;
    s.update_error = None;
    s.update_verified_sha256 = None;
    s.update_status = Some("Update v0.4.2 is available (current: v0.4.1).".into());
    s.update_channel = ReleaseChannel::Canary;
    s.update_info = Some(UpdateInfo {
        current_version: env!("CARGO_PKG_VERSION").into(),
        latest_version: "0.5.0-canary.1".into(),
        tag_name: "v0.5.0-canary.1".into(),
        update_available: true,
        channel: ReleaseChannel::Canary,
        is_prerelease: true,
        release_notes: "Highlights:\n\
            - Pure-Rust flat framebuffer touch GUI with touch-enabled TUI fallback.\n\
            - Stable and Canary release channel switching with automatic update checks.\n\
            - Built-in GitHub Release self-updater with SHA-256 verification."
            .into(),
        release_url: "https://github.com/ThomasMcFarlane/burnstick/releases/tag/v0.5.0-canary.1".into(),
        asset_name: "Burnstick-macos-aarch64.dmg".into(),
        asset_url: "https://github.com/ThomasMcFarlane/burnstick/releases/download/v0.5.0-canary.1/Burnstick-macos-aarch64.dmg".into(),
        checksums_url: Some("https://github.com/ThomasMcFarlane/burnstick/releases/download/v0.5.0-canary.1/SHA256SUMS.txt".into()),
    });
}

/// Populate a selected USB drive and ready state for the `flash` headless screenshot scene.
pub fn scene_flash(s: &mut AppState) {
    let devs = demo_devices();
    let chosen = SelectedDrive::from_device(devs[0].clone());
    s.devices = devs;
    s.selected_drive = Some(chosen.clone());
    s.reports_loaded_for = Some(chosen.path);
    s.tab = Tab::Flash;
    s.install_ventoy = true;
    s.inject_ycruncher = true;
    s.wipe_disk = false;
    s.flash_status = Some(
        "Ready to create a unified 4-partition Ventoy + Burnstick UEFI stick on /dev/disk4.".into(),
    );
    s.flash_error = None;
}

/// Populate a selected USB drive and realistic doctor output for the `reconfigure` scene.
pub fn scene_reconfigure(s: &mut AppState) {
    let devs = demo_devices();
    let chosen = SelectedDrive::from_device(devs[0].clone());
    s.devices = devs;
    s.selected_drive = Some(chosen.clone());
    s.reports_loaded_for = Some(chosen.path);
    s.tab = Tab::Reconfigure;
    s.doctor_report = Some(
        "Image: /dev/disk4 (61056.0 MiB)\n\
         GPT: header CRC OK, entries CRC OK, 4 partition(s)\n\
         BURNBOOT: FAT OK, EFI/BOOT/BOOTX64.EFI present, EFI/burnstick/grubx64.efi present\n\
         BURNLOG: FAT32 OK\n\
           Profile: Standard\n\
           MemTest86+ passes: 4\n\
           y-cruncher: /extras/y-cruncher present\n"
            .into(),
    );
}

/// Populate a selected USB drive with multi-machine BURNLOG telemetry for the `reports` scene.
pub fn scene_reports(s: &mut AppState) {
    let devs = demo_devices();
    let chosen = SelectedDrive::from_device(devs[0].clone());
    s.devices = devs;
    s.selected_drive = Some(chosen.clone());
    s.reports_loaded_for = Some(chosen.path);
    s.tab = Tab::Reports;
    s.reports = demo_machine_reports();
    s.selected_machine = 0;
    s.selected_run = 0;
    s.log_expanded = true;
    s.log_selection = LogSelection::ReportTxt;
    s.reports_notice = None;
}

/// Populate a selected USB drive with no BURNLOG history for empty-state verification.
pub fn scene_reports_empty(s: &mut AppState) {
    let devs = demo_devices();
    let chosen = SelectedDrive::from_device(devs[1].clone());
    s.devices = devs;
    s.selected_drive = Some(chosen.clone());
    s.reports_loaded_for = Some(chosen.path);
    s.tab = Tab::Reports;
    s.reports = Vec::new();
    s.reports_notice = Some("No BURNLOG partition found on /dev/disk5.".into());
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

fn run_flash_with_platform_auth(opts: FlashOptions, dev_path: &str) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        if dev_path.starts_with("/dev/disk") || dev_path.starts_with("/dev/rdisk") {
            if let Some(cli_bin) = bundled_cli_path() {
                return run_macos_privileged_flash(&cli_bin, &opts, dev_path);
            }
        }
    }

    run_flash(opts)
        .map(|()| format!("Flash completed and GPT header verified on {dev_path}."))
        .map_err(|e| format!("{e:#}"))
}

#[cfg(target_os = "macos")]
fn bundled_cli_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let candidate = exe.parent()?.join("burnstick");
    if candidate.is_file() {
        Some(candidate)
    } else {
        None
    }
}

fn run_reconfigure_with_platform_auth(
    dev_path: &str,
    profile_name: &str,
    opts: ReconfigureOptions,
) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        if dev_path.starts_with("/dev/disk") || dev_path.starts_with("/dev/rdisk") {
            if let Some(cli_bin) = bundled_cli_path() {
                return run_macos_privileged_reconfigure(&cli_bin, dev_path, profile_name, &opts);
            }
        }
    }
    let _ = profile_name;

    reconfigure_stick(PathBuf::from(dev_path).as_path(), opts)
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
                dev_path,
                parts.join(", ")
            )
        })
        .map_err(|e| format!("{e:#}"))
}

fn run_doctor_with_platform_auth(dev_path: &str) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        if dev_path.starts_with("/dev/disk") || dev_path.starts_with("/dev/rdisk") {
            if let Some(cli_bin) = bundled_cli_path() {
                let args = vec![
                    "--errors-to-stdout".to_string(),
                    "doctor".to_string(),
                    dev_path.to_string(),
                ];
                return burnstick::macos_auth::execute_privileged(&cli_bin, &args)
                    .map_err(|err| format_macos_auth_error(dev_path, &format!("{err:#}")));
            }
        }
    }

    inspect_doctor_report(PathBuf::from(dev_path).as_path()).map_err(|e| format!("{e:#}"))
}

#[cfg(target_os = "macos")]
fn format_macos_auth_error(dev_path: &str, detail: &str) -> String {
    if detail.contains("Operation not permitted") || detail.contains("os error 1") {
        format!(
            "macOS blocked raw disk access on {dev_path} (TCC). Enable Burnstick in System Settings > Privacy & Security > Full Disk Access, relaunch Burnstick, and retry.\n\nOriginal error: {detail}"
        )
    } else {
        detail.to_string()
    }
}

#[cfg(target_os = "macos")]
fn run_macos_privileged_flash(
    cli_bin: &Path,
    opts: &FlashOptions,
    dev_path: &str,
) -> Result<String, String> {
    let mut args = vec![
        "--errors-to-stdout".to_string(),
        "flash".to_string(),
        "--device".to_string(),
        dev_path.to_string(),
        "--yes".to_string(),
    ];
    if let Some(img) = &opts.image {
        args.push("--image".to_string());
        args.push(img.clone());
    }
    if opts.with_ycruncher {
        args.push("--with-ycruncher".to_string());
    }
    if let Some(yc) = &opts.ycruncher_path {
        args.push("--ycruncher-path".to_string());
        args.push(yc.to_string_lossy().to_string());
    }
    if opts.wipe {
        args.push("--wipe".to_string());
    }
    if opts.allow_non_removable {
        args.push("--allow-non-removable".to_string());
    }
    if opts.no_ventoy {
        args.push("--no-ventoy".to_string());
    }
    if let Some(vp) = &opts.ventoy_path {
        args.push("--ventoy-path".to_string());
        args.push(vp.to_string_lossy().to_string());
    }

    match burnstick::macos_auth::execute_privileged(cli_bin, &args) {
        Ok(_) => Ok(format!(
            "Flash completed and GPT header verified on {dev_path}."
        )),
        Err(err) => Err(format_macos_auth_error(dev_path, &format!("{err:#}"))),
    }
}

#[cfg(target_os = "macos")]
fn run_macos_privileged_reconfigure(
    cli_bin: &Path,
    dev_path: &str,
    profile_name: &str,
    opts: &ReconfigureOptions,
) -> Result<String, String> {
    let mut args = vec![
        "--errors-to-stdout".to_string(),
        "reconfigure".to_string(),
        "--device".to_string(),
        dev_path.to_string(),
        "--profile".to_string(),
        profile_name.to_string(),
        "--allow-non-removable".to_string(),
        "--yes".to_string(),
    ];
    if let Some(img) = &opts.image {
        args.push("--image".to_string());
        args.push(img.clone());
    }
    if opts.with_ycruncher {
        args.push("--with-ycruncher".to_string());
    }
    if let Some(yc) = &opts.ycruncher_path {
        args.push("--ycruncher-path".to_string());
        args.push(yc.to_string_lossy().to_string());
    }
    if opts.remove_ycruncher {
        args.push("--remove-ycruncher".to_string());
    }

    match burnstick::macos_auth::execute_privileged(cli_bin, &args) {
        Ok(_) => Ok(format!(
            "Updated {dev_path}. Ventoy ISOs and BURNLOG history preserved."
        )),
        Err(err) => Err(format_macos_auth_error(dev_path, &format!("{err:#}"))),
    }
}
