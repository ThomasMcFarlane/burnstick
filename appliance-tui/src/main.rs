mod app;
mod config;
mod hardware;
mod runner;
mod time_util;
mod uefi;
mod ui;

use crate::app::{App, AppCommand};
use crate::config::{read_cmdline_profile, write_grubenv_next_boot, BurnstickConfig};
use crate::hardware::collect_hardware_info;
use crate::runner::{run_linux_suite, RunRequest, RunnerEvent};
use crate::time_util::utc_run_id_now;
use crate::uefi::{ensure_efivarfs_mounted, execute_power_action, PowerAction};
use crossterm::event::{self, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

struct CliArgs {
    smoke: bool,
    burnlog_dir: PathBuf,
    efivars_dir: PathBuf,
    dmi_dir: PathBuf,
}

fn parse_args() -> CliArgs {
    let mut args = CliArgs {
        smoke: false,
        burnlog_dir: PathBuf::from(
            std::env::var("BURNLOG_MNT").unwrap_or_else(|_| "/mnt/burnlog".to_string()),
        ),
        efivars_dir: PathBuf::from(
            std::env::var("EFIVARS_DIR")
                .unwrap_or_else(|_| "/sys/firmware/efi/efivars".to_string()),
        ),
        dmi_dir: PathBuf::from(
            std::env::var("DMI_DIR").unwrap_or_else(|_| "/sys/class/dmi/id".to_string()),
        ),
    };

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--smoke" => args.smoke = true,
            "--burnlog" => {
                if let Some(val) = it.next() {
                    args.burnlog_dir = PathBuf::from(val);
                }
            }
            "--efivars" => {
                if let Some(val) = it.next() {
                    args.efivars_dir = PathBuf::from(val);
                }
            }
            "--dmi" => {
                if let Some(val) = it.next() {
                    args.dmi_dir = PathBuf::from(val);
                }
            }
            _ => {}
        }
    }
    args
}

fn ensure_burnlog_mounted(burnlog_dir: &Path) -> bool {
    if burnlog_dir.join("burnstick.conf").exists() || burnlog_dir.join("machines").exists() {
        return true;
    }
    let _ = fs::create_dir_all(burnlog_dir);
    let dev = Command::new("blkid")
        .args(["-L", "BURNLOG"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();

    if dev.is_empty() {
        return false;
    }

    let ok = Command::new("mount")
        .args([
            "-t",
            "vfat",
            "-o",
            "sync,flush,utf8",
            &dev,
            &burnlog_dir.to_string_lossy(),
        ])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if ok {
        return true;
    }

    Command::new("mount")
        .args([
            "-t",
            "vfat",
            "-o",
            "sync",
            &dev,
            &burnlog_dir.to_string_lossy(),
        ])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn run_headless_smoke(
    burnlog_dir: &Path,
    efivars_dir: &Path,
    hw: crate::hardware::HardwareInfo,
    cfg: &BurnstickConfig,
) {
    let _ = write_grubenv_next_boot(burnlog_dir, "linux");
    let req = RunRequest {
        burnlog_dir: burnlog_dir.to_path_buf(),
        efivars_dir: efivars_dir.to_path_buf(),
        hw,
        run_id: utc_run_id_now(),
        profile: cfg.profile.clone(),
        tools: cfg.to_tool_configs(),
        memtest_result: None,
        headless_log: true,
    };
    let summary = run_linux_suite(req, None);
    println!(
        "[burnstick] Headless smoke run complete: status={}",
        summary.status
    );
    if cfg.poweroff_on_complete {
        println!("[burnstick] POWEROFF_ON_COMPLETE=1: unmounting BURNLOG and powering off...");
        execute_power_action(PowerAction::ShutDown, burnlog_dir, efivars_dir);
    }
}

fn main() {
    let cli = parse_args();

    if !ensure_burnlog_mounted(&cli.burnlog_dir) {
        eprintln!(
            "FATAL: Could not mount BURNLOG at {}. Exiting to shell.",
            cli.burnlog_dir.display()
        );
        std::process::exit(1);
    }

    ensure_efivarfs_mounted(&cli.efivars_dir);

    let mut cfg = BurnstickConfig::load_from_file(&cli.burnlog_dir.join("burnstick.conf"));
    if let Ok(cmdline) = fs::read_to_string("/proc/cmdline") {
        if let Some(prof) = read_cmdline_profile(&cmdline) {
            cfg.apply_profile(&prof);
        }
    }
    if cli.smoke {
        cfg.apply_profile("smoke");
    }

    let hw = collect_hardware_info(&cli.dmi_dir);

    // Headless smoke mode for QEMU/OVMF CI (non-interactive, MEMTEST_PASSES=0, poweroff).
    if cli.smoke || cfg.profile == "smoke" {
        run_headless_smoke(&cli.burnlog_dir, &cli.efivars_dir, hw, &cfg);
        return;
    }

    if let Err(e) = run_interactive_tui(cli, hw, &cfg) {
        eprintln!("burnstick-tui error: {e}");
        std::process::exit(1);
    }
}

fn run_interactive_tui(
    cli: CliArgs,
    hw: crate::hardware::HardwareInfo,
    cfg: &BurnstickConfig,
) -> io::Result<()> {
    let mut app = App::new(hw, cfg, cli.burnlog_dir.clone(), cli.efivars_dir.clone());
    let should_auto_resume = app.check_auto_resume();

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let (tx, rx) = mpsc::channel::<RunnerEvent>();

    if should_auto_resume {
        let req = app.build_run_request();
        let tx_clone = tx.clone();
        thread::spawn(move || {
            run_linux_suite(req, Some(tx_clone));
        });
    }

    let mut pending_power: Option<PowerAction> = None;

    loop {
        while let Ok(ev) = rx.try_recv() {
            app.apply_runner_event(ev);
        }

        terminal.draw(|frame| ui::draw(frame, &app))?;

        if event::poll(Duration::from_millis(150))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                match app.handle_key(key) {
                    AppCommand::None => {}
                    AppCommand::StartLinuxSuite => {
                        let req = app.build_run_request();
                        let tx_clone = tx.clone();
                        thread::spawn(move || {
                            run_linux_suite(req, Some(tx_clone));
                        });
                    }
                    AppCommand::ExecutePower(action) => {
                        pending_power = Some(action);
                        break;
                    }
                    AppCommand::ExitToShell => {
                        break;
                    }
                }
            }
        }
    }

    // Restore terminal cleanly before executing power action or dropping to shell.
    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
    let _ = terminal.show_cursor();

    if let Some(action) = pending_power {
        execute_power_action(action, &cli.burnlog_dir, &cli.efivars_dir);
    }

    Ok(())
}
