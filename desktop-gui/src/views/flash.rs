use crate::state::AppState;
use crate::theme::{
    card, labeled_input, pill, primary_button, sans, sans_med, sans_semi, secondary_button,
    section_title, toggle_row, ACCENT, BG_SELECTED, BG_SURFACE_ALT, BORDER_STRONG, BORDER_SUBTLE,
    DANGER, DANGER_BG, PART_BURNBOOT, PART_BURNLOG, PART_VENTOY, PART_VTOYEFI, SUCCESS, SUCCESS_BG,
    TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARN, WARN_BG,
};
use rune::{col, el, row, text, Color, El, ScrollSpec};

pub fn view(s: &AppState) -> El {
    let left_column = col()
        .grow(1.1)
        .min_w(0.0)
        .gap(16.0)
        .child(devices_card(s))
        .child(partition_preview_card(s));

    let right_column = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(16.0)
        .child(options_card(s))
        .child(flash_action_card(s));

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
                .child(left_column)
                .child(right_column),
        )
}

fn devices_card(s: &AppState) -> El {
    let header = row()
        .w_full()
        .justify_between()
        .center_y()
        .child(section_title(
            "Target Removable USB Drive",
            Some("Only removable USB devices are shown by default."),
        ))
        .child(secondary_button(
            "flash-refresh-devices",
            if s.devices_loading {
                "Scanning..."
            } else {
                "Refresh"
            },
            s.devices_loading,
            |s: &mut AppState| s.refresh_devices(),
        ));

    let mut list = col().w_full().gap(8.0);
    if s.devices.is_empty() {
        list = list.child(
            row()
                .w_full()
                .padding(14.0)
                .radius(8.0)
                .fill(BG_SURFACE_ALT)
                .border(1.0, BORDER_SUBTLE)
                .child(
                    text("No removable USB drives detected. Plug in a USB drive and click Refresh, or enter a raw image path below.")
                        .font(sans(12.0))
                        .color(TEXT_SECONDARY),
                ),
        );
    } else {
        for (idx, dev) in s.devices.iter().enumerate() {
            let selected =
                s.selected_device == Some(idx) && s.manual_device_path.text.trim().is_empty();
            let item = row()
                .key(format!("usb-device-{idx}"))
                .w_full()
                .px(12.0)
                .py(10.0)
                .radius(9.0)
                .fill(if selected {
                    BG_SELECTED
                } else {
                    BG_SURFACE_ALT
                })
                .border(1.0, if selected { ACCENT } else { BORDER_SUBTLE })
                .justify_between()
                .center_y()
                .gap(10.0)
                .on_press(move |s: &mut AppState| {
                    s.selected_device = Some(idx);
                    s.manual_device_path.text.clear();
                    s.reconf_device_path = rune::TextEdit::new(&s.devices[idx].path);
                })
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .gap(2.0)
                        .child(
                            text(dev.model.clone())
                                .font(sans_semi(13.0))
                                .color(TEXT_PRIMARY)
                                .truncate(),
                        )
                        .child(
                            text(dev.path.clone())
                                .font(sans(11.5))
                                .color(TEXT_SECONDARY)
                                .truncate(),
                        ),
                )
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(pill(dev.human_size(), ACCENT, BG_SELECTED))
                        .child(pill("USB", SUCCESS, SUCCESS_BG)),
                );
            list = list.child(item);
        }
    }

    let mut box_card = card().w_full().child(header).child(list);

    if let Some(err) = &s.devices_error {
        box_card = box_card.child(
            row()
                .w_full()
                .px(10.0)
                .py(8.0)
                .radius(7.0)
                .fill(DANGER_BG)
                .child(
                    text(format!("Device scan error: {err}"))
                        .font(sans(11.5))
                        .color(DANGER),
                ),
        );
    }

    box_card.child(labeled_input(
        "flash-manual-device",
        "Optional manual device or raw .img path",
        "/dev/sdX or ./burnstick-test.img",
        &s.manual_device_path,
        |s: &mut AppState| &mut s.manual_device_path,
    ))
}

fn partition_preview_card(s: &AppState) -> El {
    let total_bytes = s.active_flash_device_size_bytes();
    let fixed_mib: f64 = if s.install_ventoy {
        32.0 + 256.0 + 256.0
    } else {
        256.0 + 256.0
    };
    let total_mib = (total_bytes as f64 / (1024.0 * 1024.0)).max(fixed_mib + 512.0);
    let ventoy_gib = ((total_mib - fixed_mib) / 1024.0).max(0.5);

    let subtitle = if s.install_ventoy {
        "Unified 4-partition GPT layout: bootable Ventoy ISO storage plus Burnstick UEFI + logs."
    } else {
        "Dedicated 2-partition GPT layout: Burnstick UEFI boot plus persistent BURNLOG storage."
    };

    let mut bar = row()
        .w_full()
        .h(34.0)
        .radius(8.0)
        .clip_rounded(8.0)
        .gap(2.0)
        .fill(BG_SURFACE_ALT);

    if s.install_ventoy {
        bar = bar
            .child(partition_segment("Ventoy exFAT", PART_VENTOY, 3.4))
            .child(partition_segment("VTOYEFI", PART_VTOYEFI, 0.85))
            .child(partition_segment("BURNBOOT", PART_BURNBOOT, 1.15))
            .child(partition_segment("BURNLOG", PART_BURNLOG, 1.15));
    } else {
        bar = bar
            .child(partition_segment("BURNBOOT 256 MiB", PART_BURNBOOT, 1.0))
            .child(partition_segment("BURNLOG 256 MiB", PART_BURNLOG, 1.0));
    }

    let mut legend = col().w_full().gap(6.0);
    if s.install_ventoy {
        legend = legend
            .child(partition_row(
                PART_VENTOY,
                "1. Ventoy (exFAT)",
                format!("~{ventoy_gib:.1} GiB"),
                "Drop Windows, Linux, and rescue ISOs here",
            ))
            .child(partition_row(
                PART_VTOYEFI,
                "2. VTOYEFI (FAT16 EFI)",
                "32 MiB".into(),
                "Official Ventoy UEFI bootloader + Burnstick entry",
            ))
            .child(partition_row(
                PART_BURNBOOT,
                "3. BURNBOOT (FAT32 EFI)",
                "256 MiB".into(),
                "Burnstick GRUB, Linux kernel, initramfs, MemTest86+",
            ))
            .child(partition_row(
                PART_BURNLOG,
                "4. BURNLOG (FAT32)",
                "256 MiB".into(),
                "Persistent per-machine reports, heartbeat, y-cruncher",
            ));
    } else {
        legend = legend
            .child(partition_row(
                PART_BURNBOOT,
                "1. BURNBOOT (FAT32 EFI)",
                "256 MiB".into(),
                "Burnstick GRUB, Linux kernel, initramfs, MemTest86+",
            ))
            .child(partition_row(
                PART_BURNLOG,
                "2. BURNLOG (FAT32)",
                "256 MiB".into(),
                "Persistent per-machine reports, heartbeat, y-cruncher",
            ));
    }

    card()
        .w_full()
        .child(section_title(
            "GPT Partition Layout Preview",
            Some(subtitle),
        ))
        .child(bar)
        .child(legend)
}

fn partition_segment(label: &str, color: Color, weight: f32) -> El {
    row()
        .grow(weight)
        .h_full()
        .fill(color)
        .center()
        .px(6.0)
        .child(
            text(label.to_string())
                .font(sans_semi(11.0))
                .color(TEXT_PRIMARY)
                .truncate(),
        )
}

fn partition_row(color: Color, name: &str, size: String, desc: &str) -> El {
    row()
        .w_full()
        .px(10.0)
        .py(7.0)
        .radius(7.0)
        .fill(BG_SURFACE_ALT)
        .center_y()
        .gap(10.0)
        .child(el().size(10.0, 10.0).radius(3.0).fill(color))
        .child(
            text(name.to_string())
                .font(sans_semi(12.0))
                .color(TEXT_PRIMARY)
                .w(150.0),
        )
        .child(
            text(desc.to_string())
                .font(sans(11.5))
                .color(TEXT_SECONDARY)
                .grow(1.0)
                .truncate(),
        )
        .child(text(size).font(sans_med(11.5)).color(TEXT_MUTED))
}

fn options_card(s: &AppState) -> El {
    let mut c = card()
        .w_full()
        .child(section_title(
            "Flash Options",
            Some("Configure Ventoy multi-boot, optional y-cruncher VT3, and disk mode."),
        ))
        .child(toggle_row(
            "toggle-ventoy",
            "Install Ventoy ISO Partition",
            "Unified 4-partition Ventoy + Burnstick drive (downloads latest Ventoy).",
            s.install_ventoy,
            |s: &mut AppState| s.install_ventoy = !s.install_ventoy,
        ));

    if s.install_ventoy {
        c = c.child(labeled_input(
            "flash-ventoy-path",
            "Optional local Ventoy .tar.gz path (blank downloads latest)",
            "/path/to/ventoy-1.x-linux.tar.gz",
            &s.ventoy_path,
            |s: &mut AppState| &mut s.ventoy_path,
        ));
    }

    c = c
        .child(el().w_full().h(1.0).fill(BORDER_SUBTLE))
        .child(toggle_row(
            "toggle-ycruncher",
            "Inject y-cruncher VT3",
            "Inject the Linux x86_64 y-cruncher binary into BURNLOG/extras/y-cruncher.",
            s.inject_ycruncher,
            |s: &mut AppState| s.inject_ycruncher = !s.inject_ycruncher,
        ));

    if s.inject_ycruncher {
        c = c.child(labeled_input(
            "flash-ycruncher-path",
            "Optional local y-cruncher .tar.xz or ELF path (blank downloads)",
            "/path/to/y-cruncher.tar.xz",
            &s.ycruncher_path,
            |s: &mut AppState| &mut s.ycruncher_path,
        ));
    }

    c = c
        .child(el().w_full().h(1.0).fill(BORDER_SUBTLE))
        .child(toggle_row(
            "toggle-wipe",
            "Wipe whole disk",
            "Erase all existing partitions instead of installing into trailing free GPT space.",
            s.wipe_disk,
            |s: &mut AppState| s.wipe_disk = !s.wipe_disk,
        ))
        .child(labeled_input(
            "flash-image-override",
            "Optional local burnstick .img / .img.zst path (blank downloads latest release)",
            "/path/to/burnstick-x86_64.img.zst",
            &s.image_override,
            |s: &mut AppState| &mut s.image_override,
        ));

    c
}

fn flash_action_card(s: &AppState) -> El {
    let target = s
        .active_flash_device_path()
        .unwrap_or_else(|| "No device selected".to_string());
    let can_flash = !s.flash_busy && s.active_flash_device_path().is_some();

    let mut c = card().w_full().child(
        row()
            .w_full()
            .justify_between()
            .center_y()
            .gap(12.0)
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text(format!("Target: {target}"))
                            .font(sans_semi(13.0))
                            .color(TEXT_PRIMARY)
                            .w_full()
                            .truncate(),
                    )
                    .child(
                        text(if s.wipe_disk {
                            "Whole disk will be erased and rewritten."
                        } else {
                            "Keeps existing GPT partitions if >= 520 MiB free space exists."
                        })
                        .font(sans(11.5))
                        .color(if s.wipe_disk { WARN } else { TEXT_SECONDARY })
                        .w_full()
                        .truncate(),
                    ),
            )
            .child(primary_button(
                "flash-start-button",
                if s.flash_busy {
                    "Flashing..."
                } else {
                    "Flash USB Drive"
                },
                !can_flash,
                |s: &mut AppState| s.start_flash(),
            )),
    );

    if let Some(status) = &s.flash_status {
        let (fg, bg) = if s.flash_busy {
            (WARN, WARN_BG)
        } else {
            (SUCCESS, SUCCESS_BG)
        };
        c = c.child(
            row()
                .w_full()
                .px(12.0)
                .py(9.0)
                .radius(8.0)
                .fill(bg)
                .border(1.0, fg.alpha(0.35))
                .child(text(status.clone()).font(sans_med(12.0)).color(fg)),
        );
    }

    if let Some(err) = &s.flash_error {
        c = c.child(
            row()
                .w_full()
                .px(12.0)
                .py(9.0)
                .radius(8.0)
                .fill(DANGER_BG)
                .border(1.0, DANGER.alpha(0.4))
                .child(
                    text(format!("Flash failed: {err}"))
                        .font(sans(12.0))
                        .color(DANGER),
                ),
        );
    }

    if s.flash_status.is_none() && s.flash_error.is_none() {
        c = c.child(
            row()
                .w_full()
                .px(12.0)
                .py(8.0)
                .radius(8.0)
                .fill(BG_SURFACE_ALT)
                .border(1.0, BORDER_STRONG)
                .child(
                    text("Flashing runs on a background thread and verifies the GPT header after sync.")
                        .font(sans(11.5))
                        .color(TEXT_SECONDARY),
                ),
        );
    }

    c
}
