use super::flash::allow_non_removable_row;
use crate::state::{AppState, DriveOp, SelectedDrive, YcruncherAction};
use crate::theme::{
    accent, accent_solid, bg_app, bg_input, bg_selected, bg_surface_alt, border_strong,
    border_subtle, danger, danger_bg, h_divider, labeled_input, mono, pill, primary_button, sans,
    sans_med, sans_semi, secondary_button, section_title, success, success_bg, text_muted,
    text_primary, text_secondary, v_divider, warn, warn_bg, wrapped_banner, wrapped_text,
};
use burnstick::config::Profile;
use rune::{col, row, text, El, ScrollSpec};

/// Reconfigure and Doctor view scoped exclusively to `drive`.
pub fn view(s: &AppState, drive: &SelectedDrive) -> El {
    let left = col()
        .grow(1.0)
        .min_w(0.0)
        .clip_x()
        .padding(24.0)
        .gap(18.0)
        .child(update_options_section(s, drive));

    let right = col()
        .grow(1.0)
        .min_w(0.0)
        .clip_x()
        .padding(24.0)
        .gap(16.0)
        .child(doctor_section(s, drive));

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .scroll(ScrollSpec::default())
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .child(left)
                .child(v_divider())
                .child(right),
        )
}

fn update_options_section(s: &AppState, drive: &SelectedDrive) -> El {
    let job = s.job(drive);
    let updating = job.is_running(DriveOp::Reconfigure);
    let subtitle = format!(
        "Update BURNBOOT, default profile, or y-cruncher on {} without touching Ventoy ISOs or BURNLOG history.",
        drive.path
    );

    let profiles = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(choice_chip(
            "reconf-prof-quick",
            "Quick",
            s.reconf_profile == Profile::Quick,
            |s| s.reconf_profile = Profile::Quick,
        ))
        .child(choice_chip(
            "reconf-prof-standard",
            "Standard",
            s.reconf_profile == Profile::Standard,
            |s| s.reconf_profile = Profile::Standard,
        ))
        .child(choice_chip(
            "reconf-prof-thorough",
            "Thorough",
            s.reconf_profile == Profile::Thorough,
            |s| s.reconf_profile = Profile::Thorough,
        ));

    let yc_actions = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(choice_chip(
            "reconf-yc-keep",
            "Keep",
            s.reconf_ycruncher_action == YcruncherAction::Keep,
            |s| s.reconf_ycruncher_action = YcruncherAction::Keep,
        ))
        .child(choice_chip(
            "reconf-yc-inject",
            "Inject / Update",
            s.reconf_ycruncher_action == YcruncherAction::Inject,
            |s| s.reconf_ycruncher_action = YcruncherAction::Inject,
        ))
        .child(choice_chip(
            "reconf-yc-remove",
            "Remove",
            s.reconf_ycruncher_action == YcruncherAction::Remove,
            |s| s.reconf_ycruncher_action = YcruncherAction::Remove,
        ));

    let mut c = col()
        .w_full()
        .min_w(0.0)
        .clip_x()
        .gap(16.0)
        .child(section_title("In-Place Reconfiguration", Some(&subtitle)))
        .child(labeled_input(
            "reconf-image-input",
            "Optional BURNBOOT replacement image path or URL (blank keeps current)",
            "/path/to/burnstick-x86_64.img.zst",
            &s.reconf_image_path,
            |s: &mut AppState| &mut s.reconf_image_path,
        ))
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .child(
                    text("Default boot profile written to BURNLOG/burnstick.conf")
                        .font(sans_med(11.5))
                        .color(text_secondary())
                        .w_full()
                        .truncate(),
                )
                .child(profiles),
        )
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .child(
                    text("y-cruncher VT3 payload")
                        .font(sans_med(11.5))
                        .color(text_secondary())
                        .w_full()
                        .truncate(),
                )
                .child(yc_actions),
        );

    if s.reconf_ycruncher_action == YcruncherAction::Inject {
        c = c.child(labeled_input(
            "reconf-yc-path",
            "Optional local y-cruncher .tar.xz or ELF path (blank downloads)",
            "/path/to/y-cruncher.tar.xz",
            &s.reconf_ycruncher_path,
            |s: &mut AppState| &mut s.reconf_ycruncher_path,
        ));
    }

    if !drive.removable {
        c = c.child(allow_non_removable_row(
            "reconf-toggle-allow-non-removable",
            s,
        ));
    }

    c = c.child(h_divider()).child(
        row()
            .w_full()
            .min_w(0.0)
            .justify_between()
            .center_y()
            .gap(12.0)
            .child(
                text("Ventoy ISOs and BURNLOG machine runs are preserved.")
                    .font(sans(11.5))
                    .color(text_muted())
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            )
            .child(primary_button(
                "reconf-apply-btn",
                match job.active {
                    Some(DriveOp::Reconfigure) => "Updating...",
                    Some(_) => "Drive busy...",
                    None => "Apply In-Place Update",
                },
                job.active.is_some(),
                |s: &mut AppState| s.start_reconfigure(),
            )),
    );

    if let Some(err) = &job.reconf_error {
        c = c.child(wrapped_banner(
            Some("reconf-error-banner"),
            format!("Reconfigure failed: {err}"),
            danger(),
            danger_bg(),
            0.35,
        ));
        if err.contains("Full Disk Access") {
            c = c.child(row().w_full().justify_end().child(secondary_button(
                "reconf-open-privacy-btn",
                "Open Full Disk Access Settings",
                false,
                |s: &mut AppState| s.open_macos_privacy_settings(),
            )));
        }
    } else if let Some(msg) = &job.reconf_status {
        let (fg, bg) = if updating {
            (warn(), warn_bg())
        } else {
            (success(), success_bg())
        };
        c = c.child(wrapped_banner(
            Some("reconf-status-banner"),
            msg.clone(),
            fg,
            bg,
            0.32,
        ));
    }

    c
}

fn doctor_section(s: &AppState, drive: &SelectedDrive) -> El {
    let job = s.job(drive);
    let badge = if job.is_running(DriveOp::Doctor) {
        pill("RUNNING", warn(), warn_bg())
    } else if job.doctor_error.is_some() {
        pill("FAIL", danger(), danger_bg())
    } else if job.doctor_report.is_some() {
        pill("HEALTHY", success(), success_bg())
    } else {
        pill("READY", accent(), bg_selected())
    };

    let subtitle = format!(
        "Verify GPT CRCs, BURNBOOT UEFI loaders, BURNLOG FAT32, and y-cruncher on {}.",
        drive.path
    );

    let mut c = col().w_full().min_w(0.0).clip_x().gap(14.0).child(
        row()
            .w_full()
            .min_w(0.0)
            .justify_between()
            .center_y()
            .gap(12.0)
            .child(section_title("Doctor Validation", Some(&subtitle)).grow(1.0))
            .child(row().gap(8.0).center_y().child(badge).child(primary_button(
                "reconf-run-doctor",
                match job.active {
                    Some(DriveOp::Doctor) => "Running...",
                    Some(_) => "Drive busy...",
                    None => "Run Doctor",
                },
                job.active.is_some(),
                |s: &mut AppState| s.start_doctor(),
            ))),
    );

    if let Some(err) = &job.doctor_error {
        c = c.child(wrapped_banner(
            Some("doctor-error-banner"),
            format!("Doctor check failed: {err}"),
            danger(),
            danger_bg(),
            0.35,
        ));
        if err.contains("Full Disk Access") {
            c = c.child(row().w_full().justify_end().child(secondary_button(
                "doctor-open-privacy-btn",
                "Open Full Disk Access Settings",
                false,
                |s: &mut AppState| s.open_macos_privacy_settings(),
            )));
        }
    }

    let report_body = job.doctor_report.clone().unwrap_or_else(|| {
        format!(
            "Click Run Doctor to inspect GPT headers, BURNBOOT EFI loaders, BURNLOG/burnstick.conf, and /extras/y-cruncher on {}.",
            drive.path
        )
    });

    c.child(
        col()
            .w_full()
            .min_w(0.0)
            .clip_x()
            .padding(14.0)
            .radius(8.0)
            .fill(bg_input())
            .border(1.0, border_strong())
            .child(wrapped_text(
                &report_body,
                mono(12.0).lh(18.0),
                if job.doctor_report.is_some() {
                    text_primary()
                } else {
                    text_secondary()
                },
            )),
    )
}

fn choice_chip(
    key: &'static str,
    label: &'static str,
    active: bool,
    on_press: fn(&mut AppState),
) -> El {
    row()
        .key(key)
        .role("button")
        .focusable(true)
        .grow(1.0)
        .min_w(0.0)
        .clip_x()
        .h(30.0)
        .px(8.0)
        .radius(6.0)
        .center()
        .fill(if active {
            accent_solid()
        } else {
            bg_surface_alt()
        })
        .border(1.0, if active { accent() } else { border_subtle() })
        .on_press(on_press)
        .child(
            text(label)
                .font(sans_semi(11.5))
                .color(if active { bg_app() } else { text_primary() })
                .truncate(),
        )
}
