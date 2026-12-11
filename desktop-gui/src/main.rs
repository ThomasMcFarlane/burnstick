#![forbid(unsafe_code)]

mod state;
mod theme;
mod views;

use rune::{App, AppSpec, Tx, Waker};
use state::{scene_flash, scene_reports, AppState};
use std::path::PathBuf;

const WINDOW_SIZE: (f32, f32) = (1220.0, 800.0);

fn build_spec() -> AppSpec<AppState> {
    AppSpec {
        min_size: Some((980.0, 640.0)),
        scenes: &[("flash", scene_flash), ("reports", scene_reports)],
        setup: Some(|s: &mut AppState, waker: Waker| {
            s.waker = Some(waker);
        }),
        poll: Some(|s: &mut AppState, _t: f64, _tx: &mut Tx| s.drain_worker_events()),
        ..AppSpec::new("Burnstick", WINDOW_SIZE, AppState::default, views::view)
    }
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
        App::new(build_spec())
            .args(["--scene", scene, "--snap", out_str.as_str(), "--scale", "2"].map(String::from))
            .try_run()?;
        println!("Rendered {out_str}");
    }
    Ok(())
}

fn main() {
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

    rune::run(build_spec());
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn tabs_switch_between_flash_reconfigure_and_reports() {
        let mut state = AppState::default();
        scene_flash(&mut state);
        let env = Env {
            system_dark: true,
            scale: 1.0,
        };
        let mut rt = Runtime::new(state, views::view, WINDOW_SIZE, env);
        rt.frame(0.0);
        assert_eq!(rt.state.tab, state::Tab::Flash);

        let (rx, ry) = rt.find("tab-reconfigure").expect("reconfigure tab");
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tab, state::Tab::Reconfigure);

        let (px, py) = rt.find("tab-reports").expect("reports tab");
        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tab, state::Tab::Reports);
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
}
