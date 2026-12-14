use crate::state::{AppState, SelectedDrive};
use crate::theme::{
    accent, bg_selected, bg_surface_alt, danger, danger_bg, h_divider, kv_item, labeled_input,
    mono, part_burnboot, part_burnlog, part_ventoy, part_vtoyefi, pill, primary_button, sans,
    sans_semi, secondary_button, section_title, success, success_bg, text_muted, text_primary,
    text_secondary, toggle_row, v_divider, warn, warn_bg, wrapped_banner, wrapped_text,
};
use rune::{col, el, row, text, Color, El, ScrollSpec};

/// Flash USB view operating exclusively on `drive` (no duplicate drive picker).
pub fn view(s: &AppState, drive: &SelectedDrive) -> El {
    let left_column = col()
        .grow(1.05)
        .min_w(0.0)
        .clip_x()
        .padding(24.0)
        .gap(20.0)
        .child(drive_summary_section(drive))
        .child(h_divider())
        .child(partition_preview_section(s, drive));

    let right_column = col()
        .grow(1.0)
        .min_w(0.0)
        .clip_x()
        .padding(24.0)
        .gap(18.0)
        .child(options_section(s))
        .child(h_divider())
        .child(flash_action_section(s, drive));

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
                .child(left_column)
                .child(v_divider())
                .child(right_column),
        )
}

fn drive_summary_section(drive: &SelectedDrive) -> El {
    let capacity = drive
        .human_size()
        .unwrap_or_else(|| "Unknown capacity".to_string());
    let kind_badge = if drive.removable {
        pill("Removable USB", success(), success_bg())
    } else {
        pill("Manual Path", accent(), bg_selected())
    };

    col()
        .w_full()
        .min_w(0.0)
        .clip_x()
        .gap(12.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .justify_between()
                .center_y()
                .gap(10.0)
                .child(
                    section_title(
                        "Selected Target Drive",
                        Some("Use Change Drive in the title bar to switch USB devices."),
                    )
                    .grow(1.0),
                )
                .child(kind_badge),
        )
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(16.0)
                .child(kv_item("MODEL", drive.model.clone()).grow(1.5))
                .child(kv_item("DEVICE", drive.path.clone()).grow(1.0))
                .child(kv_item("CAPACITY", capacity).grow(0.8)),
        )
}

fn partition_preview_section(s: &AppState, drive: &SelectedDrive) -> El {
    let fixed_mib: f64 = if s.install_ventoy {
        32.0 + 256.0 + 256.0
    } else {
        256.0 + 256.0
    };

    let ventoy_size_label = match drive.size_bytes {
        Some(total_bytes) => {
            let total_mib = total_bytes as f64 / (1024.0 * 1024.0);
            let remaining_mib = (total_mib - fixed_mib).max(0.0);
            if remaining_mib >= 1024.0 {
                format!("~{:.1} GiB", remaining_mib / 1024.0)
            } else {
                format!("~{remaining_mib:.0} MiB")
            }
        }
        None => "Remaining".to_string(),
    };

    let subtitle = if s.install_ventoy {
        "Unified 4-partition GPT layout: Ventoy ISO storage plus Burnstick UEFI and BURNLOG."
    } else {
        "Dedicated 2-partition GPT layout: Burnstick UEFI boot plus persistent BURNLOG storage."
    };

    let mut bar = row()
        .w_full()
        .min_w(0.0)
        .h(32.0)
        .radius(7.0)
        .clip_rounded(7.0)
        .gap(2.0)
        .fill(bg_surface_alt());

    if s.install_ventoy {
        bar = bar
            .child(partition_segment("Ventoy exFAT", part_ventoy(), 3.2))
            .child(partition_segment("VTOYEFI", part_vtoyefi(), 0.9))
            .child(partition_segment("BURNBOOT", part_burnboot(), 1.15))
            .child(partition_segment("BURNLOG", part_burnlog(), 1.15));
    } else {
        bar = bar
            .child(partition_segment("BURNBOOT 256 MiB", part_burnboot(), 1.0))
            .child(partition_segment("BURNLOG 256 MiB", part_burnlog(), 1.0));
    }

    let mut rows = col().w_full().min_w(0.0);
    if s.install_ventoy {
        rows = rows
            .child(partition_row(
                part_ventoy(),
                "1. Ventoy (exFAT)",
                ventoy_size_label,
                "Bootable Windows, Linux, and rescue ISOs",
            ))
            .child(h_divider())
            .child(partition_row(
                part_vtoyefi(),
                "2. VTOYEFI (FAT16)",
                "32 MiB".into(),
                "Ventoy UEFI bootloader and Burnstick menu entry",
            ))
            .child(h_divider())
            .child(partition_row(
                part_burnboot(),
                "3. BURNBOOT (FAT32)",
                "256 MiB".into(),
                "Burnstick GRUB, Linux kernel, initramfs, MemTest86+",
            ))
            .child(h_divider())
            .child(partition_row(
                part_burnlog(),
                "4. BURNLOG (FAT32)",
                "256 MiB".into(),
                "Per-machine reports, heartbeat logs, y-cruncher",
            ));
    } else {
        rows = rows
            .child(partition_row(
                part_burnboot(),
                "1. BURNBOOT (FAT32)",
                "256 MiB".into(),
                "Burnstick GRUB, Linux kernel, initramfs, MemTest86+",
            ))
            .child(h_divider())
            .child(partition_row(
                part_burnlog(),
                "2. BURNLOG (FAT32)",
                "256 MiB".into(),
                "Per-machine reports, heartbeat logs, y-cruncher",
            ));
    }

    col()
        .key("partition-preview")
        .w_full()
        .min_w(0.0)
        .clip_x()
        .gap(12.0)
        .child(section_title("GPT Partition Layout", Some(subtitle)))
        .child(bar)
        .child(rows)
}

fn partition_segment(label: &str, color: Color, weight: f32) -> El {
    row()
        .grow(weight)
        .min_w(0.0)
        .clip_x()
        .h_full()
        .fill(color)
        .center()
        .px(6.0)
        .child(
            text(label.to_string())
                .font(sans_semi(10.5))
                .color(text_primary())
                .truncate(),
        )
}

fn partition_row(color: Color, name: &str, size: String, desc: &str) -> El {
    row()
        .w_full()
        .min_w(0.0)
        .py(9.0)
        .center_y()
        .gap(10.0)
        .child(el().size(9.0, 9.0).radius(3.0).fill(color))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .clip_x()
                .gap(2.0)
                .child(
                    text(name.to_string())
                        .font(sans_semi(12.5))
                        .color(text_primary())
                        .w_full()
                        .truncate(),
                )
                .child(
                    text(desc.to_string())
                        .font(sans(11.5))
                        .color(text_secondary())
                        .w_full()
                        .truncate(),
                ),
        )
        .child(text(size).font(mono(11.5)).color(text_muted()))
}

fn options_section(s: &AppState) -> El {
    let mut c = col()
        .w_full()
        .min_w(0.0)
        .clip_x()
        .gap(14.0)
        .child(section_title(
            "Flash Options",
            Some("Configure Ventoy multi-boot, optional y-cruncher VT3, and disk mode."),
        ))
        .child(toggle_row(
            "toggle-ventoy",
            "Install Ventoy ISO Partition",
            "Unified 4-partition Ventoy + Burnstick layout (downloads latest Ventoy if blank).",
            s.install_ventoy,
            |s: &mut AppState| s.install_ventoy = !s.install_ventoy,
        ));

    if s.install_ventoy {
        c = c.child(labeled_input(
            "flash-ventoy-path",
            "Optional local Ventoy .tar.gz path",
            "/path/to/ventoy-1.x-linux.tar.gz",
            &s.ventoy_path,
            |s: &mut AppState| &mut s.ventoy_path,
        ));
    }

    c = c.child(h_divider()).child(toggle_row(
        "toggle-ycruncher",
        "Inject y-cruncher VT3",
        "Install Linux x86_64 y-cruncher into BURNLOG/extras/y-cruncher.",
        s.inject_ycruncher,
        |s: &mut AppState| s.inject_ycruncher = !s.inject_ycruncher,
    ));

    if s.inject_ycruncher {
        c = c.child(labeled_input(
            "flash-ycruncher-path",
            "Optional local y-cruncher .tar.xz or ELF path",
            "/path/to/y-cruncher.tar.xz",
            &s.ycruncher_path,
            |s: &mut AppState| &mut s.ycruncher_path,
        ));
    }

    c = c
        .child(h_divider())
        .child(toggle_row(
            "toggle-wipe",
            "Wipe whole disk",
            "Erase all existing partitions instead of using trailing free GPT space.",
            s.wipe_disk,
            |s: &mut AppState| s.wipe_disk = !s.wipe_disk,
        ))
        .child(labeled_input(
            "flash-image-override",
            "Optional local burnstick .img / .img.zst override",
            "/path/to/burnstick-x86_64.img.zst",
            &s.image_override,
            |s: &mut AppState| &mut s.image_override,
        ));

    c
}

fn flash_action_section(s: &AppState, drive: &SelectedDrive) -> El {
    let mut c = col().w_full().min_w(0.0).clip_x().gap(12.0).child(
        row()
            .w_full()
            .min_w(0.0)
            .justify_between()
            .center_y()
            .gap(12.0)
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .clip_x()
                    .gap(2.0)
                    .child(
                        text(format!("Target: {}", drive.path))
                            .font(sans_semi(13.0))
                            .color(text_primary())
                            .w_full()
                            .truncate(),
                    )
                    .child(wrapped_text(
                        if s.wipe_disk {
                            "Whole disk will be erased and rewritten."
                        } else {
                            "Keeps existing GPT partitions if >= 520 MiB free space exists."
                        },
                        sans(11.5),
                        if s.wipe_disk {
                            warn()
                        } else {
                            text_secondary()
                        },
                    )),
            )
            .child(primary_button(
                "flash-start-button",
                if s.flash_busy {
                    "Flashing..."
                } else {
                    "Flash USB Drive"
                },
                s.flash_busy,
                |s: &mut AppState| s.start_flash(),
            )),
    );

    if let Some(err) = &s.flash_error {
        c = c.child(wrapped_banner(
            Some("flash-error-banner"),
            format!("Flash failed: {err}"),
            danger(),
            danger_bg(),
            0.35,
        ));
        if err.contains("Full Disk Access") {
            c = c.child(row().w_full().justify_end().child(secondary_button(
                "flash-open-privacy-btn",
                "Open Full Disk Access Settings",
                false,
                |s: &mut AppState| s.open_macos_privacy_settings(),
            )));
        }
    } else if let Some(status) = &s.flash_status {
        let (fg, bg) = if s.flash_busy {
            (warn(), warn_bg())
        } else {
            (success(), success_bg())
        };
        c = c.child(wrapped_banner(
            Some("flash-status-banner"),
            status.clone(),
            fg,
            bg,
            0.32,
        ));
    }

    if s.flash_completed && !s.flash_busy && s.flash_error.is_none() {
        let ejected = s
            .eject_status
            .as_deref()
            .is_some_and(|m| m.starts_with("Safe to unplug"));
        c = c.child(
            row()
                .w_full()
                .min_w(0.0)
                .justify_between()
                .center_y()
                .gap(12.0)
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .clip_x()
                        .child(wrapped_text(
                            if ejected {
                                "Drive ejected. You can safely unplug the USB drive now."
                            } else {
                                "Eject the USB drive before unplugging it from this computer."
                            },
                            sans(11.5),
                            if ejected { success() } else { text_secondary() },
                        )),
                )
                .child(secondary_button(
                    "flash-eject-button",
                    if s.eject_busy {
                        "Ejecting..."
                    } else if ejected {
                        "Ejected"
                    } else {
                        "Eject Drive Now"
                    },
                    s.eject_busy || ejected,
                    |s: &mut AppState| s.start_eject(),
                )),
        );
    }

    if let Some(err) = &s.eject_error {
        c = c.child(wrapped_banner(
            Some("flash-eject-error-banner"),
            format!("Eject failed: {err}"),
            danger(),
            danger_bg(),
            0.35,
        ));
    } else if let Some(msg) = &s.eject_status {
        let (fg, bg) = if s.eject_busy {
            (warn(), warn_bg())
        } else {
            (success(), success_bg())
        };
        c = c.child(wrapped_banner(
            Some("flash-eject-status-banner"),
            msg.clone(),
            fg,
            bg,
            0.32,
        ));
    }

    if s.flash_status.is_none() && s.flash_error.is_none() {
        c = c.child(wrapped_text(
            "Flashing runs in the background and verifies the GPT header after sync.",
            sans(11.5),
            text_muted(),
        ));
    }

    c
}
