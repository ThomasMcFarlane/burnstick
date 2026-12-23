#![forbid(unsafe_code)]

mod privileged;
mod state;
mod theme;
mod views;

use rune::{App, AppSpec, ColorScheme, Titlebar, Tx, Waker};
use state::{
    scene_flash, scene_flash_confirm, scene_landing, scene_reconfigure, scene_reports,
    scene_reports_empty, scene_updates, AppState, APP_ICON_PNG,
};
use std::path::PathBuf;

const WINDOW_SIZE: (f32, f32) = (1220.0, 800.0);

fn build_spec() -> AppSpec<AppState> {
    AppSpec {
        min_size: Some((980.0, 640.0)),
        scenes: &[
            ("landing", scene_landing),
            ("flash", scene_flash),
            ("flash-confirm", scene_flash_confirm),
            ("reconfigure", scene_reconfigure),
            ("reports", scene_reports),
            ("reports-empty", scene_reports_empty),
            ("updates", scene_updates),
        ],
        setup: Some(|s: &mut AppState, waker: Waker| {
            s.waker = Some(waker);
        }),
        poll: Some(|s: &mut AppState, _t: f64, _tx: &mut Tx| s.drain_worker_events()),
        ..AppSpec::new("Burnstick", WINDOW_SIZE, AppState::default, views::view)
    }
}

fn build_app() -> App<AppState> {
    App::new(build_spec())
        .titlebar(Titlebar::new(views::TITLEBAR_HEIGHT))
        .color_scheme(ColorScheme::Dark)
}

fn render_screenshots(out_dir: &PathBuf) -> Result<(), String> {
    std::fs::create_dir_all(out_dir)
        .map_err(|e| format!("create output dir {}: {e}", out_dir.display()))?;

    let targets = [
        ("flash", out_dir.join("desktop-flash.png")),
        ("reports", out_dir.join("desktop-reports.png")),
    ];

    for (scene, out_path) in targets {
        let out_str = out_path.to_string_lossy().to_string();
        build_app()
            .args(["--scene", scene, "--snap", out_str.as_str(), "--scale", "2"].map(String::from))
            .try_run()?;
        println!("Rendered {out_str}");
    }
    Ok(())
}

fn main() {
    let _ = rune::set_app_icon(APP_ICON_PNG);

    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--render-screenshots") {
        let out_dir = args
            .get(pos + 1)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("docs/screenshots"));
        if let Err(err) = render_screenshots(&out_dir) {
            eprintln!("Failed to render screenshots: {err}");
            std::process::exit(1);
        }
        return;
    }

    build_app().run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn no_drive_selected_hides_tabs_and_partition_preview() {
        let mut state = AppState::default();
        scene_landing(&mut state);
        let env = Env {
            system_dark: true,
            scale: 1.0,
        };
        let mut rt = Runtime::new(state, views::view, WINDOW_SIZE, env);
        rt.frame(0.0);

        assert!(rt.state.selected_drive.is_none());
        assert!(rt.find("landing-screen").is_some());
        assert!(rt.find("app-logo").is_some());
        assert!(rt.find("tab-flash").is_none());
        assert!(rt.find("tab-reconfigure").is_none());
        assert!(rt.find("tab-reports").is_none());
        assert!(rt.find("partition-preview").is_none());
        assert!(rt.find("change-drive-btn").is_none());
    }

    #[test]
    fn selecting_drive_reveals_tabs_and_change_drive_returns_to_landing() {
        let mut state = AppState::default();
        scene_landing(&mut state);
        let env = Env {
            system_dark: true,
            scale: 1.0,
        };
        let mut rt = Runtime::new(state, views::view, WINDOW_SIZE, env);
        rt.frame(0.0);

        let (dx, dy) = rt.find("usb-device-0").expect("first removable drive");
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
        rt.frame(1.0 / 60.0);

        let drive = rt
            .state
            .selected_drive
            .as_ref()
            .expect("selected drive set");
        assert_eq!(drive.path, "/dev/disk4");
        assert_eq!(rt.state.tab, state::Tab::Flash);
        assert!(rt.find("partition-preview").is_some());
        assert!(rt.find("tab-flash").is_some());
        assert!(rt.find("tab-reconfigure").is_some());
        assert!(rt.find("tab-reports").is_some());
        assert!(rt.find("change-drive-btn").is_some());

        let (rx, ry) = rt.find("tab-reconfigure").expect("reconfigure tab");
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        rt.frame(2.0 / 60.0);
        assert_eq!(rt.state.tab, state::Tab::Reconfigure);

        let (px, py) = rt.find("tab-reports").expect("reports tab");
        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(3.0 / 60.0);
        assert_eq!(rt.state.tab, state::Tab::Reports);

        let (cx, cy) = rt.find("change-drive-btn").expect("change drive button");
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(4.0 / 60.0);
        assert!(rt.state.selected_drive.is_none());
        assert!(rt.find("landing-screen").is_some());
        assert!(rt.find("tab-flash").is_none());
        assert!(rt.find("partition-preview").is_none());
    }

    #[test]
    fn flash_dialog_blocks_the_page_and_cancels() {
        let mut state = AppState::default();
        scene_flash_confirm(&mut state);
        let env = Env {
            system_dark: true,
            scale: 1.0,
        };
        let mut rt = Runtime::new(state, views::view, WINDOW_SIZE, env);
        rt.frame(0.0);
        assert!(rt.find("flash-confirm-dialog").is_some());
        assert!(rt.find("flash-confirm-action").is_some());

        // The page behind the dialog does not react.
        let wipe = rt.state.wipe_disk;
        let (tx, ty) = rt.find("toggle-wipe").expect("wipe toggle");
        rt.pointer_down(tx, ty);
        rt.pointer_up(tx, ty);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.wipe_disk, wipe);
        assert!(rt.state.flash_confirm.is_some());

        let (x, y) = rt.find("flash-confirm-cancel").expect("cancel button");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(2.0 / 60.0);
        assert!(rt.state.flash_confirm.is_none());
        assert!(rt.state.jobs.values().all(|job| job.active.is_none()));
    }

    #[test]
    fn flash_button_opens_the_dialog_instead_of_flashing() {
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("target.img");
        std::fs::write(&img, vec![0u8; 4096]).unwrap();
        let mut state = AppState::default();
        state.set_selected_drive(state::SelectedDrive::from_manual_path(
            img.to_string_lossy().into_owned(),
        ));
        let env = Env {
            system_dark: true,
            scale: 1.0,
        };
        let mut rt = Runtime::new(state, views::view, WINDOW_SIZE, env);
        rt.frame(0.0);
        assert!(rt.find("toggle-allow-non-removable").is_some());

        rt.click("flash-start-button");
        rt.frame(1.0 / 60.0);
        assert!(rt.find("flash-confirm-dialog").is_none());
        assert!(rt.find("flash-error-banner").is_some());

        rt.state.allow_non_removable = true;
        rt.click("flash-start-button");
        rt.frame(2.0 / 60.0);
        assert!(rt.find("flash-confirm-dialog").is_some());
        assert!(rt.find("flash-confirm-non-removable").is_some());
        assert_eq!(std::fs::read(&img).unwrap(), vec![0u8; 4096]);
    }

    #[test]
    fn ventoy_toggle_updates_state() {
        let mut state = AppState::default();
        scene_flash(&mut state);
        let env = Env {
            system_dark: true,
            scale: 1.0,
        };
        let mut rt = Runtime::new(state, views::view, WINDOW_SIZE, env);
        rt.frame(0.0);
        assert!(rt.state.install_ventoy);

        let (x, y) = rt.find("toggle-ventoy").expect("ventoy toggle");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.install_ventoy);
    }

    #[test]
    fn reports_scene_selects_machine_and_renders_chart() {
        let mut state = AppState::default();
        scene_reports(&mut state);
        let env = Env {
            system_dark: true,
            scale: 1.0,
        };
        let mut rt = Runtime::new(state, views::view, WINDOW_SIZE, env);
        rt.frame(0.0);
        assert_eq!(rt.state.selected_machine, 0);
        assert!(rt.find("component-serials-panel").is_some());
        assert!(rt.find("dimm-row-0").is_some());
        assert!(rt.find("component-serial-0").is_some());

        let (x, y) = rt.find("machine-item-1").expect("second machine");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.selected_machine, 1);
    }

    #[test]
    fn reports_empty_scene_shows_clean_empty_state() {
        let mut state = AppState::default();
        scene_reports_empty(&mut state);
        let env = Env {
            system_dark: true,
            scale: 1.0,
        };
        let mut rt = Runtime::new(state, views::view, WINDOW_SIZE, env);
        rt.frame(0.0);
        assert!(rt.find("reports-empty-state").is_some());
        assert!(rt.find("reports-refresh-btn").is_some());
    }

    #[test]
    fn updates_accessible_without_and_with_drive() {
        let mut state = AppState::default();
        scene_landing(&mut state);
        let env = Env {
            system_dark: true,
            scale: 1.0,
        };
        let mut rt = Runtime::new(state, views::view, WINDOW_SIZE, env);
        rt.frame(0.0);

        let (ux, uy) = rt.find("header-updates-btn").expect("updates button");
        rt.pointer_down(ux, uy);
        rt.pointer_up(ux, uy);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.showing_updates);
        assert!(rt.find("updates-screen").is_some());
        assert!(rt.find("updates-check-btn").is_some());

        let (bx, by) = rt.find("updates-back-btn").expect("back button");
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(2.0 / 60.0);
        assert!(!rt.state.showing_updates);
        assert!(rt.find("landing-screen").is_some());

        // Select a drive, open Updates, and return via a drive tab.
        let (dx, dy) = rt.find("usb-device-0").expect("first drive");
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
        rt.frame(3.0 / 60.0);
        assert!(rt.state.selected_drive.is_some());

        let (ux2, uy2) = rt
            .find("header-updates-btn")
            .expect("updates button with drive");
        rt.pointer_down(ux2, uy2);
        rt.pointer_up(ux2, uy2);
        rt.frame(4.0 / 60.0);
        assert!(rt.state.showing_updates);
        assert!(rt.find("updates-screen").is_some());

        let (rx, ry) = rt.find("tab-reconfigure").expect("reconfigure tab");
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        rt.frame(5.0 / 60.0);
        assert!(!rt.state.showing_updates);
        assert_eq!(rt.state.tab, state::Tab::Reconfigure);
    }
}
