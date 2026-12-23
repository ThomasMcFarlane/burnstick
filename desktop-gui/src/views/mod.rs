pub mod flash;
pub mod landing;
pub mod reconfigure;
pub mod reports;
pub mod updates;

use crate::state::{AppState, SelectedDrive, Tab};
use crate::theme::{
    accent, accent_solid, bg_app, bg_header, bg_selected, bg_surface, bg_surface_alt,
    border_strong, border_subtle, danger, danger_bg, h_divider, mono, sans_med, sans_semi,
    secondary_button, success, success_bg, text_muted, text_primary, text_secondary,
    wrapped_banner,
};
use rune::{col, el, row, text, Cx, El, SurfaceFit};

pub const TITLEBAR_HEIGHT: f32 = 54.0;
pub const MIN_TRAFFIC_LIGHT_INSET: f32 = 88.0;

pub fn view(s: &AppState, cx: &mut Cx<AppState>) -> El {
    let insets = cx.chrome_insets();
    let left_pad = insets.leading.max(MIN_TRAFFIC_LIGHT_INSET);
    let right_pad = insets.trailing.max(20.0);

    let body = if s.showing_updates {
        updates::view(s)
    } else {
        match &s.selected_drive {
            None => landing::view(s),
            Some(drive) => match s.tab {
                Tab::Flash => flash::view(s, drive),
                Tab::Reconfigure => reconfigure::view(s, drive),
                Tab::Reports => reports::view(s, drive),
            },
        }
    };

    let mut root = col()
        .w_full()
        .h_full()
        .fill(bg_app())
        .child(header(s, left_pad, right_pad))
        .child(h_divider());
    if let Some(notice) = &s.background_notice {
        root = root.child(background_notice(notice));
    }
    root = root.child(
        col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .min_w(0.0)
            .clip_x()
            .child(body),
    );
    if let Some(plan) = &s.flash_confirm {
        root = root.child(flash::confirm_dialog(plan));
    }
    root
}

/// Result of an operation on a drive that the user no longer has selected.
fn background_notice(notice: &Result<String, String>) -> El {
    let (message, fg, bg) = match notice {
        Ok(message) => (message, success(), success_bg()),
        Err(message) => (message, danger(), danger_bg()),
    };
    row()
        .w_full()
        .min_w(0.0)
        .clip_x()
        .px(24.0)
        .py(10.0)
        .gap(12.0)
        .center_y()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .clip_x()
                .child(wrapped_banner(
                    Some("background-notice"),
                    message.clone(),
                    fg,
                    bg,
                    0.35,
                )),
        )
        .child(secondary_button(
            "background-notice-dismiss",
            "Dismiss",
            false,
            |s: &mut AppState| s.background_notice = None,
        ))
}

fn header(s: &AppState, left_pad: f32, right_pad: f32) -> El {
    let logo = el()
        .key("app-logo")
        .size(28.0, 28.0)
        .radius(7.0)
        .clip_rounded(7.0)
        .pixels_fit(s.logo.pixels(), SurfaceFit::Fit);

    let brand = row()
        .center_y()
        .gap(9.0)
        .child(logo)
        .child(
            text("Burnstick")
                .font(sans_semi(15.0))
                .color(text_primary()),
        )
        .child(
            text(format!("v{}", env!("CARGO_PKG_VERSION")))
                .font(mono(11.0))
                .color(text_muted()),
        );

    let mut bar = row()
        .key("app-titlebar")
        .w_full()
        .h(TITLEBAR_HEIGHT)
        .pl(left_pad)
        .pr(right_pad)
        .fill(bg_header())
        .center_y()
        .justify_between()
        .gap(14.0)
        .window_drag()
        .child(brand);

    if let Some(drive) = &s.selected_drive {
        let nav = row()
            .key("main-tabs")
            .padding(3.0)
            .gap(3.0)
            .radius(8.0)
            .fill(bg_surface())
            .border(1.0, border_subtle())
            .child(nav_tab(
                "tab-flash",
                "Flash USB",
                !s.showing_updates && s.tab == Tab::Flash,
                |s| {
                    s.showing_updates = false;
                    s.tab = Tab::Flash;
                },
            ))
            .child(nav_tab(
                "tab-reconfigure",
                "Reconfigure",
                !s.showing_updates && s.tab == Tab::Reconfigure,
                |s| {
                    s.showing_updates = false;
                    s.tab = Tab::Reconfigure;
                },
            ))
            .child(nav_tab(
                "tab-reports",
                "Machines & Reports",
                !s.showing_updates && s.tab == Tab::Reports,
                |s| {
                    s.showing_updates = false;
                    s.tab = Tab::Reports;
                    s.ensure_reports_loaded();
                },
            ));

        let right = row()
            .center_y()
            .gap(8.0)
            .min_w(0.0)
            .child(selected_drive_controls(drive))
            .child(updates_button(s.showing_updates));

        bar = bar.child(nav).child(right);
    } else {
        bar = bar.child(updates_button(s.showing_updates));
    }

    bar
}

fn updates_button(active: bool) -> El {
    row()
        .key("header-updates-btn")
        .role("button")
        .focusable(true)
        .px(10.0)
        .h(28.0)
        .radius(6.0)
        .center()
        .fill(if active { bg_selected() } else { bg_surface() })
        .border(
            1.0,
            if active {
                accent().alpha(0.45)
            } else {
                border_subtle()
            },
        )
        .on_press(|s: &mut AppState| s.toggle_updates())
        .child(text("Updates").font(sans_med(11.5)).color(if active {
            accent()
        } else {
            text_secondary()
        }))
}

fn selected_drive_controls(drive: &SelectedDrive) -> El {
    let size_suffix = drive
        .human_size()
        .map(|sz| format!(" · {sz}"))
        .unwrap_or_default();

    let drive_label = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .clip_x()
        .gap(1.0)
        .child(
            text(drive.model.clone())
                .font(sans_med(12.0))
                .color(text_primary())
                .w_full()
                .truncate(),
        )
        .child(
            text(format!("{}{}", drive.path, size_suffix))
                .font(mono(10.5))
                .color(text_secondary())
                .w_full()
                .truncate(),
        );

    let change_btn = row()
        .key("change-drive-btn")
        .role("button")
        .focusable(true)
        .px(10.0)
        .h(28.0)
        .radius(6.0)
        .center()
        .fill(bg_surface_alt())
        .border(1.0, border_strong())
        .on_press(|s: &mut AppState| s.clear_selected_drive())
        .child(
            text("Change Drive")
                .font(sans_med(11.5))
                .color(text_primary()),
        );

    row()
        .key("selected-drive-indicator")
        .max_w(225.0)
        .min_w(0.0)
        .center_y()
        .gap(8.0)
        .child(drive_label)
        .child(change_btn)
}

fn nav_tab(
    key: &'static str,
    label: &'static str,
    active: bool,
    on_press: fn(&mut AppState),
) -> El {
    row()
        .key(key)
        .role("tab")
        .focusable(true)
        .px(12.0)
        .h(28.0)
        .radius(6.0)
        .center()
        .fill(if active { accent_solid() } else { bg_surface() })
        .on_press(on_press)
        .child(text(label).font(sans_semi(12.0)).color(if active {
            bg_app()
        } else {
            text_secondary()
        }))
}
