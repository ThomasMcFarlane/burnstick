mod app;
mod config;
mod evdev_input;
mod fb;
mod gui;
mod hardware;
mod iso_boot;
mod runner;
mod time_util;
mod uefi;
mod ui;

use crate::app::{App, AppAction, AppCommand};
use crate::config::{
    read_cmdline_profile, read_cmdline_rotation, read_cmdline_ui_mode, BurnstickConfig,
    DisplayRotation, UiMode,
};
use crate::evdev_input::{EvdevReader, InputEvent};
use crate::hardware::collect_hardware_info;
use crate::runner::{run_linux_suite, RunRequest, RunnerEvent};
use crate::time_util::utc_run_id_now;
use crate::uefi::{ensure_efivarfs_mounted, execute_power_action, PowerAction};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind, MouseButton, MouseEventKind,
};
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
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

struct CliArgs {
    smoke: bool,
    ui_mode: Option<UiMode>,
    rotation: Option<DisplayRotation>,
    screenshot_dir: Option<PathBuf>,
    screenshot_size: (u32, u32),
    burnlog_dir: PathBuf,
    efivars_dir: PathBuf,
    ventoy_dir: PathBuf,
    dmi_dir: PathBuf,
}

fn parse_args() -> CliArgs {
    let mut args = CliArgs {
        smoke: false,
        ui_mode: None,
        rotation: None,
        screenshot_dir: None,
        screenshot_size: (1280, 800),
        burnlog_dir: PathBuf::from(
            std::env::var("BURNLOG_MNT").unwrap_or_else(|_| "/mnt/burnlog".to_string()),
        ),
        efivars_dir: PathBuf::from(
            std::env::var("EFIVARS_DIR")
                .unwrap_or_else(|_| "/sys/firmware/efi/efivars".to_string()),
        ),
        ventoy_dir: PathBuf::from(
            std::env::var("VENTOY_MNT").unwrap_or_else(|_| "/mnt/ventoy".to_string()),
        ),
        dmi_dir: PathBuf::from(
            std::env::var("DMI_DIR").unwrap_or_else(|_| "/sys/class/dmi/id".to_string()),
        ),
    };

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--smoke" => args.smoke = true,
            "--gui" => args.ui_mode = Some(UiMode::Gui),
            "--tui" => args.ui_mode = Some(UiMode::Tui),
            "--rotate" => {
                if let Some(val) = it.next() {
                    args.rotation = DisplayRotation::from_degrees(&val);
                }
            }
            "--screenshot" => {
                if let Some(val) = it.next() {
                    args.screenshot_dir = Some(PathBuf::from(val));
                }
            }
            "--size" => {
                if let Some(val) = it.next() {
                    if let Some((w, h)) = val.split_once('x') {
                        if let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>()) {
                            args.screenshot_size = (w, h);
                        }
                    }
                }
            }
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
            "--ventoy" => {
                if let Some(val) = it.next() {
                    args.ventoy_dir = PathBuf::from(val);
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
    let Some(dev) = iso_boot::find_boot_disk_partition("LABEL=BURNLOG") else {
        return false;
    };
    // No `sync` option: every log line would wait for the USB stick. The writers sync themselves.
    ["flush,utf8", "rw"].iter().any(|options| {
        Command::new("mount")
            .args(["-t", "vfat", "-o", options, &dev])
            .arg(burnlog_dir)
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// Rotation of the text console, from `/sys/class/graphics/fbcon/rotate`. `DISPLAY_ROTATION`
/// turns only the framebuffer GUI, so the TUI must map touches to the console as it is.
fn console_rotation(fbcon_rotate: &str) -> DisplayRotation {
    match fbcon_rotate.trim() {
        "1" => DisplayRotation::Deg90,
        "2" => DisplayRotation::Deg180,
        "3" => DisplayRotation::Deg270,
        _ => DisplayRotation::Deg0,
    }
}

fn run_headless_smoke(
    burnlog_dir: &Path,
    efivars_dir: &Path,
    hw: crate::hardware::HardwareInfo,
    cfg: &BurnstickConfig,
) {
    let _ = crate::config::write_grubenv_linux(burnlog_dir);
    let req = RunRequest {
        burnlog_dir: burnlog_dir.to_path_buf(),
        efivars_dir: efivars_dir.to_path_buf(),
        hw,
        run_id: utc_run_id_now(),
        profile: cfg.profile.clone(),
        tools: cfg.to_tool_configs(),
        memtest_result: None,
        headless_log: true,
        abort: Arc::default(),
        // The caller powers off below, without the delay for a visible report.
        poweroff_on_complete: false,
        scratch_dir: PathBuf::from("/run"),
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

    if let Some(ref dir) = cli.screenshot_dir {
        let (w, h) = cli.screenshot_size;
        if let Err(e) = gui::render_demo_screenshots(dir, w, h) {
            eprintln!("Failed to render screenshots: {e}");
            std::process::exit(1);
        }
        println!("Rendered demo screenshots ({w}x{h}) to {}", dir.display());
        return;
    }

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
        if let Some(ui_mode) = read_cmdline_ui_mode(&cmdline) {
            cfg.ui_mode = ui_mode;
        }
        if let Some(rot) = read_cmdline_rotation(&cmdline) {
            cfg.display_rotation = rot;
        }
    }
    if let Some(ui_mode) = cli.ui_mode {
        cfg.ui_mode = ui_mode;
    }
    if let Some(rot) = cli.rotation {
        cfg.display_rotation = rot;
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

    let mut app = App::new(hw, &cfg, cli.burnlog_dir.clone(), cli.efivars_dir.clone());
    app.set_ventoy_dir(cli.ventoy_dir.clone());
    if iso_boot::ensure_ventoy_mounted(&cli.ventoy_dir) {
        iso_boot::reset_ventoy_default_to_burnstick(&cli.ventoy_dir);
    }
    let should_auto_resume = app.check_auto_resume();

    if cfg.ui_mode != UiMode::Tui {
        match gui::run_framebuffer_gui(&mut app, should_auto_resume, cfg.display_rotation) {
            Ok(pending_power) => {
                if let Some(action) = pending_power {
                    execute_power_action(action, &cli.burnlog_dir, &cli.efivars_dir);
                }
                return;
            }
            Err(e) => {
                eprintln!(
                    "[burnstick] Framebuffer GUI unavailable ({e}); falling back to touch TUI."
                );
            }
        }
    }

    if let Err(e) = run_interactive_tui(
        &mut app,
        should_auto_resume,
        console_rotation(
            &fs::read_to_string("/sys/class/graphics/fbcon/rotate").unwrap_or_default(),
        ),
        &cli.burnlog_dir,
        &cli.efivars_dir,
    ) {
        eprintln!("burnstick-tui error: {e}");
        std::process::exit(1);
    }
}

fn run_interactive_tui(
    app: &mut App,
    should_auto_resume: bool,
    rotation: DisplayRotation,
    burnlog_dir: &Path,
    efivars_dir: &Path,
) -> io::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let size = terminal.size()?;
    let mut evdev = EvdevReader::new(
        rotation,
        false,
        u32::from(size.width),
        u32::from(size.height),
    );
    let (tx, rx) = mpsc::channel::<RunnerEvent>();

    if should_auto_resume {
        let req = app.build_run_request();
        let tx_clone = tx.clone();
        thread::spawn(move || {
            run_linux_suite(req, Some(tx_clone));
        });
    }

    let mut pending_power: Option<PowerAction> = None;
    let mut touch_drag_last_row: Option<u16> = None;

    loop {
        while let Ok(ev) = rx.try_recv() {
            app.apply_runner_event(ev);
        }

        let mut hit_map = ui::TuiHitMap::default();
        terminal.draw(|frame| {
            hit_map = ui::draw(frame, app);
        })?;

        let term_size = terminal.size()?;
        let mut commands = Vec::new();

        // Poll Linux evdev touch/pointer events so raw touchscreens work on fbcon too.
        for ev in evdev.poll() {
            match ev {
                InputEvent::PointerDown { x, y, .. } => {
                    let col = ((x * term_size.width as f32).floor() as u16)
                        .min(term_size.width.saturating_sub(1));
                    let row = ((y * term_size.height as f32).floor() as u16)
                        .min(term_size.height.saturating_sub(1));
                    if let Some(action) = hit_map.hit_test(col, row) {
                        commands.push(app.handle_action(action));
                        touch_drag_last_row = None;
                    } else if hit_map.in_log_area(col, row) {
                        touch_drag_last_row = Some(row);
                    } else if let Some(backdrop) = hit_map.modal_backdrop.clone() {
                        commands.push(app.handle_action(backdrop));
                        touch_drag_last_row = None;
                    }
                }
                InputEvent::PointerMove { y, .. } => {
                    if let Some(prev_row) = touch_drag_last_row {
                        let row = ((y * term_size.height as f32).floor() as u16)
                            .min(term_size.height.saturating_sub(1));
                        let delta = row as i16 - prev_row as i16;
                        if delta != 0 {
                            touch_drag_last_row = Some(row);
                            commands.push(app.handle_action(AppAction::ScrollLogs(delta * 2)));
                        }
                    }
                }
                InputEvent::PointerUp { .. } => {
                    touch_drag_last_row = None;
                }
                InputEvent::ScrollWheel(delta) => {
                    commands.push(app.handle_action(AppAction::ScrollLogs((delta * 4) as i16)));
                }
                InputEvent::Key(_) => {}
            }
        }

        if event::poll(Duration::from_millis(60))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    commands.push(app.handle_key(key));
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let Some(action) = hit_map.hit_test(mouse.column, mouse.row) {
                            commands.push(app.handle_action(action));
                        } else if let Some(backdrop) = hit_map.modal_backdrop.clone() {
                            commands.push(app.handle_action(backdrop));
                        }
                    }
                    MouseEventKind::ScrollUp => {
                        commands.push(app.handle_action(AppAction::ScrollLogs(5)));
                    }
                    MouseEventKind::ScrollDown => {
                        commands.push(app.handle_action(AppAction::ScrollLogs(-5)));
                    }
                    _ => {}
                },
                _ => {}
            }
        }

        let mut exit_loop = false;
        for cmd in commands {
            match cmd {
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
                    exit_loop = true;
                    break;
                }
                AppCommand::ExitToShell => {
                    exit_loop = true;
                    break;
                }
            }
        }

        if exit_loop {
            break;
        }
    }

    // Restore terminal cleanly before executing power action or dropping to shell.
    let _ = disable_raw_mode();
    let _ = execute!(
        terminal.backend_mut(),
        DisableMouseCapture,
        LeaveAlternateScreen
    );
    let _ = terminal.show_cursor();

    if let Some(action) = pending_power {
        execute_power_action(action, burnlog_dir, efivars_dir);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tui_touch_follows_the_console_rotation_only() {
        assert_eq!(console_rotation(""), DisplayRotation::Deg0);
        assert_eq!(console_rotation("0\n"), DisplayRotation::Deg0);
        assert_eq!(console_rotation("1\n"), DisplayRotation::Deg90);
        assert_eq!(console_rotation("2\n"), DisplayRotation::Deg180);
        assert_eq!(console_rotation("3\n"), DisplayRotation::Deg270);
    }
}
