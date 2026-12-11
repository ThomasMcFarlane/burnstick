use crate::state::{AppState, YcruncherAction};
use crate::theme::{
    card, labeled_input, mono, pill, primary_button, sans, sans_med, sans_semi, secondary_button,
    section_title, ACCENT, ACCENT_SOLID, BG_APP, BG_INPUT, BG_SELECTED, BG_SURFACE_ALT,
    BORDER_STRONG, BORDER_SUBTLE, DANGER, DANGER_BG, SUCCESS, SUCCESS_BG, TEXT_MUTED, TEXT_PRIMARY,
    TEXT_SECONDARY, WARN, WARN_BG,
};
use burnstick::config::Profile;
use rune::{col, row, text, El, ScrollSpec};

pub fn view(s: &AppState) -> El {
    let left = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(16.0)
        .child(target_card(s))
        .child(update_options_card(s));

    let right = col().grow(1.0).min_w(0.0).gap(16.0).child(doctor_card(s));

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(
            row()
                .w_full()
                .padding(20.0)
                .gap(16.0)
                .child(left)
                .child(right),
        )
}

fn target_card(s: &AppState) -> El {
    let mut quick_picks = row().w_full().gap(8.0).wrap();
    for (idx, dev) in s.devices.iter().enumerate() {
        let active = s.reconf_device_path.text.trim() == dev.path;
        let path_clone = dev.path.clone();
        quick_picks = quick_picks.child(
            row()
                .key(format!("reconf-pick-{idx}"))
                .px(10.0)
                .py(6.0)
                .radius(7.0)
                .fill(if active { BG_SELECTED } else { BG_SURFACE_ALT })
                .border(1.0, if active { ACCENT } else { BORDER_SUBTLE })
                .gap(6.0)
                .center_y()
                .on_press(move |s: &mut AppState| {
                    s.reconf_device_path = rune::TextEdit::new(&path_clone);
                })
                .child(
                    text(dev.path.clone())
                        .font(sans_semi(12.0))
                        .color(TEXT_PRIMARY),
                )
                .child(
                    text(dev.human_size())
                        .font(sans(11.0))
                        .color(TEXT_SECONDARY),
                ),
        );
    }

    let mut c = card()
        .w_full()
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(section_title(
                    "Existing Burnstick Drive or Image",
                    Some("Update BURNBOOT and config in place without touching Ventoy ISOs or BURNLOG history."),
                ))
                .child(secondary_button(
                    "reconf-refresh",
                    if s.devices_loading {
                        "Scanning..."
                    } else {
                        "Refresh"
                    },
                    s.devices_loading,
                    |s: &mut AppState| s.refresh_devices(),
                )),
        )
        .child(labeled_input(
            "reconf-device-input",
            "Device path or raw .img file",
            "/dev/disk4 or ./burnstick-x86_64.img",
            &s.reconf_device_path,
            |s: &mut AppState| &mut s.reconf_device_path,
        ));

    if !s.devices.is_empty() {
        c = c.child(quick_picks);
    }
    c
}

fn update_options_card(s: &AppState) -> El {
    let profiles = row()
        .w_full()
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
        .gap(8.0)
        .child(choice_chip(
            "reconf-yc-keep",
            "Keep y-cruncher",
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

    let mut c = card()
        .w_full()
        .child(section_title(
            "In-Place Reconfiguration",
            Some("Replace BURNBOOT, change default burn-in profile, or manage y-cruncher VT3."),
        ))
        .child(labeled_input(
            "reconf-image-input",
            "Optional BURNBOOT replacement image path or URL (blank keeps current BURNBOOT)",
            "/path/to/burnstick-x86_64.img.zst",
            &s.reconf_image_path,
            |s: &mut AppState| &mut s.reconf_image_path,
        ))
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(
                    text("Default boot profile written to BURNLOG/burnstick.conf")
                        .font(sans_med(11.5))
                        .color(TEXT_SECONDARY),
                )
                .child(profiles),
        )
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(
                    text("y-cruncher VT3 payload")
                        .font(sans_med(11.5))
                        .color(TEXT_SECONDARY),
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

    c = c.child(
        row()
            .w_full()
            .justify_between()
            .center_y()
            .gap(10.0)
            .child(
                text("Ventoy ISOs and BURNLOG machine runs are never erased.")
                    .font(sans(11.5))
                    .color(TEXT_MUTED),
            )
            .child(primary_button(
                "reconf-apply-btn",
                if s.reconf_busy {
                    "Updating..."
                } else {
                    "Apply In-Place Update"
                },
                s.reconf_busy,
                |s: &mut AppState| s.start_reconfigure(),
            )),
    );

    if let Some(msg) = &s.reconf_status {
        let (fg, bg) = if s.reconf_busy {
            (WARN, WARN_BG)
        } else {
            (SUCCESS, SUCCESS_BG)
        };
        c = c.child(
            row()
                .w_full()
                .px(10.0)
                .py(8.0)
                .radius(7.0)
                .fill(bg)
                .child(text(msg.clone()).font(sans(12.0)).color(fg)),
        );
    }

    if let Some(err) = &s.reconf_error {
        c = c.child(
            row()
                .w_full()
                .px(10.0)
                .py(8.0)
                .radius(7.0)
                .fill(DANGER_BG)
                .child(
                    text(format!("Reconfigure failed: {err}"))
                        .font(sans(12.0))
                        .color(DANGER),
                ),
        );
    }

    c
}

fn doctor_card(s: &AppState) -> El {
    let badge = if s.doctor_error.is_some() {
        pill("FAIL", DANGER, DANGER_BG)
    } else if s.doctor_report.is_some() {
        pill("HEALTHY", SUCCESS, SUCCESS_BG)
    } else {
        pill("READY", ACCENT, BG_SELECTED)
    };

    let mut c = card().w_full().child(
        row()
            .w_full()
            .justify_between()
            .center_y()
            .child(section_title(
                "Burnstick Doctor Validation",
                Some("Verify GPT CRCs, BURNBOOT UEFI loaders, BURNLOG FAT32, and y-cruncher."),
            ))
            .child(row().gap(8.0).center_y().child(badge).child(primary_button(
                "reconf-run-doctor",
                if s.doctor_busy {
                    "Running..."
                } else {
                    "Run Doctor"
                },
                s.doctor_busy,
                |s: &mut AppState| s.start_doctor(),
            ))),
    );

    if let Some(err) = &s.doctor_error {
        c = c.child(
            row()
                .w_full()
                .px(12.0)
                .py(10.0)
                .radius(8.0)
                .fill(DANGER_BG)
                .border(1.0, DANGER.alpha(0.4))
                .child(
                    text(format!("Doctor check failed: {err}"))
                        .font(sans(12.0))
                        .color(DANGER),
                ),
        );
    }

    let report_body = s.doctor_report.clone().unwrap_or_else(|| {
        "Click Run Doctor to inspect GPT headers, BURNBOOT EFI files, BURNLOG/burnstick.conf, and /extras/y-cruncher without mounting."
            .to_string()
    });

    c.child(
        col()
            .w_full()
            .padding(14.0)
            .radius(9.0)
            .fill(BG_INPUT)
            .border(1.0, BORDER_STRONG)
            .child(text(report_body).font(mono(12.0).lh(18.0)).color(
                if s.doctor_report.is_some() {
                    TEXT_PRIMARY
                } else {
                    TEXT_SECONDARY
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
        .h(32.0)
        .radius(7.0)
        .center()
        .fill(if active { ACCENT_SOLID } else { BG_SURFACE_ALT })
        .border(1.0, if active { ACCENT } else { BORDER_SUBTLE })
        .on_press(on_press)
        .child(
            text(label)
                .font(sans_semi(12.0))
                .color(if active { BG_APP } else { TEXT_PRIMARY }),
        )
}
