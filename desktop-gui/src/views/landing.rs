use crate::state::AppState;
use crate::theme::{
    accent, bg_selected, bg_surface_alt, border_subtle, danger, danger_bg, h_divider,
    labeled_input, mono, pill, primary_button, sans, sans_med, sans_semi, secondary_button,
    success, success_bg, text_muted, text_primary, text_secondary,
};
use rune::{col, row, text, El, ScrollSpec};

/// Focused drive-selection landing screen shown when no USB drive is selected.
/// Contains NO tabs and NO partition layout preview.
pub fn view(s: &AppState) -> El {
    let header = row()
        .w_full()
        .min_w(0.0)
        .justify_between()
        .center_y()
        .gap(16.0)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .clip_x()
                .gap(4.0)
                .child(
                    text("Select a USB Drive")
                        .font(sans_semi(20.0))
                        .color(text_primary())
                        .w_full()
                        .truncate(),
                )
                .child(
                    text("Choose a removable USB drive to flash, reconfigure, or inspect BURNLOG reports.")
                        .font(sans(12.5))
                        .color(text_secondary())
                        .w_full(),
                ),
        )
        .child(secondary_button(
            "landing-refresh-devices",
            if s.devices_loading {
                "Scanning..."
            } else {
                "Refresh"
            },
            s.devices_loading,
            |s: &mut AppState| s.refresh_devices(),
        ));

    let mut list = col().w_full().min_w(0.0);
    if s.devices.is_empty() {
        list = list.child(
            col()
                .key("landing-empty-devices")
                .w_full()
                .py(28.0)
                .gap(6.0)
                .child(
                    text("No removable USB drives detected")
                        .font(sans_semi(14.0))
                        .color(text_primary()),
                )
                .child(
                    text("Plug in a USB flash drive and click Refresh, or open a raw device or .img file below.")
                        .font(sans(12.5))
                        .color(text_secondary()),
                ),
        );
    } else {
        for (idx, dev) in s.devices.iter().enumerate() {
            if idx > 0 {
                list = list.child(h_divider());
            }
            let item = row()
                .key(format!("usb-device-{idx}"))
                .role("button")
                .focusable(true)
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .py(14.0)
                .radius(8.0)
                .justify_between()
                .center_y()
                .gap(14.0)
                .on_press(move |s: &mut AppState| s.select_device(idx))
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .clip_x()
                        .gap(3.0)
                        .child(
                            text(dev.model.clone())
                                .font(sans_semi(14.0))
                                .color(text_primary())
                                .w_full()
                                .truncate(),
                        )
                        .child(
                            text(dev.path.clone())
                                .font(mono(12.0))
                                .color(text_secondary())
                                .w_full()
                                .truncate(),
                        ),
                )
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(pill(dev.human_size(), accent(), bg_selected()))
                        .child(pill("USB", success(), success_bg()))
                        .child(
                            row()
                                .px(10.0)
                                .h(28.0)
                                .radius(6.0)
                                .fill(bg_surface_alt())
                                .border(1.0, border_subtle())
                                .center()
                                .child(text("Select").font(sans_med(12.0)).color(text_primary())),
                        ),
                );
            list = list.child(item);
        }
    }

    let mut content = col()
        .key("landing-screen")
        .w_full()
        .max_w(720.0)
        .min_w(0.0)
        .py(36.0)
        .px(28.0)
        .gap(20.0)
        .child(header)
        .child(h_divider())
        .child(list);

    if let Some(err) = &s.devices_error {
        content = content.child(
            row()
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .py(9.0)
                .radius(7.0)
                .fill(danger_bg())
                .child(
                    text(format!("Device scan error: {err}"))
                        .font(sans(12.0))
                        .color(danger())
                        .w_full(),
                ),
        );
    }

    let manual_has_text = !s.manual_device_path.text.trim().is_empty();
    let manual_row = row()
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .center()
        .child(col().grow(1.0).min_w(0.0).child(labeled_input(
            "landing-manual-device",
            "Or open a manual device or raw .img path",
            "/dev/disk4 or ./burnstick-test.img",
            &s.manual_device_path,
            |s: &mut AppState| &mut s.manual_device_path,
        )))
        .child(primary_button(
            "landing-select-manual",
            "Open Path",
            !manual_has_text,
            |s: &mut AppState| s.select_manual_path(),
        ));

    content = content
        .child(h_divider())
        .child(manual_row)
        .child(
            text("Selecting a drive unlocks Flash USB, Reconfigure, and Machines & Reports scoped to that drive.")
                .font(sans(11.5))
                .color(text_muted())
                .w_full(),
        );

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .scroll(ScrollSpec::default())
        .child(row().w_full().justify_center().child(content))
}
