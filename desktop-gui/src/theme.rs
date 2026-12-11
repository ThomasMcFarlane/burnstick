use rune::tok::motion;
use rune::{col, el, row, text, text_input, Color, El, TextEdit, TextStyle};

pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: 1.0,
    }
}

pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

pub const fn sans(size: f32) -> TextStyle {
    TextStyle::new(size, 400.0)
}

pub const fn sans_med(size: f32) -> TextStyle {
    TextStyle::new(size, 500.0)
}

pub const fn sans_semi(size: f32) -> TextStyle {
    TextStyle::new(size, 600.0)
}

pub const fn sans_bold(size: f32) -> TextStyle {
    TextStyle::new(size, 700.0)
}

pub const fn mono(size: f32) -> TextStyle {
    TextStyle::new(size, 400.0).mono()
}

pub const fn mono_med(size: f32) -> TextStyle {
    TextStyle::new(size, 500.0).mono()
}

pub const fn mono_semi(size: f32) -> TextStyle {
    TextStyle::new(size, 600.0).mono()
}

// Dark surface palette
pub const BG_APP: Color = rgb(13, 16, 23);
pub const BG_HEADER: Color = rgb(18, 22, 31);
pub const BG_SURFACE: Color = rgb(22, 27, 38);
pub const BG_SURFACE_ALT: Color = rgb(28, 34, 48);
pub const BG_INPUT: Color = rgb(15, 19, 28);
pub const BG_SELECTED: Color = rgba(56, 189, 248, 0.14);

pub const BORDER_SUBTLE: Color = rgba(148, 163, 184, 0.16);
pub const BORDER_STRONG: Color = rgba(148, 163, 184, 0.30);

pub const TEXT_PRIMARY: Color = rgb(241, 245, 249);
pub const TEXT_SECONDARY: Color = rgb(148, 163, 184);
pub const TEXT_MUTED: Color = rgb(100, 116, 139);

// Semantic & partition accents
pub const ACCENT: Color = rgb(56, 189, 248); // Sky 400
pub const ACCENT_SOLID: Color = rgb(14, 165, 233); // Sky 500

pub const SUCCESS: Color = rgb(52, 211, 153); // Emerald 400
pub const SUCCESS_BG: Color = rgba(16, 185, 129, 0.15);

pub const DANGER: Color = rgb(248, 113, 113); // Red 400
pub const DANGER_BG: Color = rgba(239, 68, 68, 0.16);

pub const WARN: Color = rgb(251, 191, 36); // Amber 400
pub const WARN_BG: Color = rgba(245, 158, 11, 0.16);

pub const PURPLE: Color = rgb(167, 139, 250); // Violet 400
pub const PART_VENTOY: Color = rgb(59, 130, 246); // Blue 500
pub const PART_VTOYEFI: Color = rgb(99, 102, 241); // Indigo 500
pub const PART_BURNBOOT: Color = rgb(245, 158, 11); // Amber 500
pub const PART_BURNLOG: Color = rgb(16, 185, 129); // Emerald 500

pub const CONTROL_OFF: Color = rgb(51, 65, 85);
pub const KNOB_WHITE: Color = rgb(248, 250, 252);

pub fn card() -> El {
    col()
        .fill(BG_SURFACE)
        .border(1.0, BORDER_SUBTLE)
        .radius(12.0)
        .padding(16.0)
        .gap(12.0)
}

pub fn section_title(title: impl Into<String>, subtitle: Option<&str>) -> El {
    let mut header = col()
        .gap(2.0)
        .child(text(title.into()).font(sans_semi(14.0)).color(TEXT_PRIMARY));
    if let Some(sub) = subtitle {
        header = header.child(text(sub.to_string()).font(sans(12.0)).color(TEXT_SECONDARY));
    }
    header
}

pub fn pill(label: impl Into<String>, fg: Color, bg: Color) -> El {
    row()
        .px(8.0)
        .py(3.0)
        .radius(6.0)
        .fill(bg)
        .border(1.0, fg.alpha(0.35))
        .center()
        .child(text(label.into()).font(sans_semi(11.0)).color(fg))
}

pub fn status_badge(status: &str) -> El {
    if status.eq_ignore_ascii_case("PASS") {
        pill("PASS", SUCCESS, SUCCESS_BG)
    } else if status.eq_ignore_ascii_case("SKIPPED") {
        pill("SKIPPED", TEXT_SECONDARY, BG_SURFACE_ALT)
    } else if status.eq_ignore_ascii_case("INCOMPLETE") {
        pill("INCOMPLETE", WARN, WARN_BG)
    } else {
        pill(status.to_uppercase(), DANGER, DANGER_BG)
    }
}

pub fn kv_chip(label: &str, value: impl Into<String>) -> El {
    col()
        .fill(BG_SURFACE_ALT)
        .border(1.0, BORDER_SUBTLE)
        .radius(8.0)
        .px(10.0)
        .py(7.0)
        .gap(2.0)
        .child(
            text(label.to_string())
                .font(sans_semi(10.5))
                .color(TEXT_MUTED),
        )
        .child(
            text(value.into())
                .font(sans_med(12.5))
                .color(TEXT_PRIMARY)
                .truncate(),
        )
}

pub fn toggle_row<S: 'static>(
    key: &'static str,
    title: &str,
    description: &str,
    on: bool,
    on_toggle: impl Fn(&mut S) + 'static,
) -> El {
    let knob = el()
        .key(format!("{key}-knob"))
        .size(16.0, 16.0)
        .radius(8.0)
        .fill(KNOB_WHITE)
        .absolute(if on { 20.0 } else { 3.0 }, 3.0);

    let switch = el()
        .key(key)
        .role("switch")
        .label(title)
        .checked(on)
        .focusable(true)
        .size(40.0, 22.0)
        .radius(11.0)
        .fill(if on { ACCENT_SOLID } else { CONTROL_OFF })
        .motion(motion::SNAPPY)
        .on_press(on_toggle)
        .child(knob);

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
                    text(title.to_string())
                        .font(sans_med(13.0))
                        .color(TEXT_PRIMARY)
                        .w_full(),
                )
                .child(
                    text(description.to_string())
                        .font(sans(11.5))
                        .color(TEXT_SECONDARY)
                        .w_full()
                        .truncate(),
                ),
        )
        .child(switch)
}

pub fn primary_button<S: 'static>(
    key: &'static str,
    label: impl Into<String>,
    disabled: bool,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    let base = row()
        .key(key)
        .role("button")
        .focusable(!disabled)
        .px(16.0)
        .h(36.0)
        .radius(8.0)
        .center()
        .fill(if disabled { CONTROL_OFF } else { ACCENT_SOLID })
        .child(text(label.into()).font(sans_semi(13.0)).color(if disabled {
            TEXT_MUTED
        } else {
            BG_APP
        }));
    if disabled {
        base
    } else {
        base.on_press(on_press)
    }
}

pub fn secondary_button<S: 'static>(
    key: &'static str,
    label: impl Into<String>,
    disabled: bool,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    let base = row()
        .key(key)
        .role("button")
        .focusable(!disabled)
        .px(12.0)
        .h(32.0)
        .radius(8.0)
        .center()
        .fill(BG_SURFACE_ALT)
        .border(1.0, BORDER_STRONG)
        .child(text(label.into()).font(sans_med(12.0)).color(if disabled {
            TEXT_MUTED
        } else {
            TEXT_PRIMARY
        }));
    if disabled {
        base
    } else {
        base.on_press(on_press)
    }
}

pub fn labeled_input<S: 'static>(
    key: &'static str,
    label: &str,
    placeholder: &str,
    edit: &TextEdit,
    accessor: impl Fn(&mut S) -> &mut TextEdit + 'static,
) -> El {
    col()
        .w_full()
        .gap(5.0)
        .child(
            text(label.to_string())
                .font(sans_med(11.5))
                .color(TEXT_SECONDARY),
        )
        .child(
            row()
                .w_full()
                .h(34.0)
                .px(10.0)
                .center_y()
                .radius(8.0)
                .fill(BG_INPUT)
                .border(1.0, BORDER_STRONG)
                .child(
                    text_input(edit, sans(12.5).lh(20.0))
                        .key(key)
                        .label(label)
                        .single_line()
                        .grow(1.0)
                        .color(TEXT_PRIMARY)
                        .placeholder(placeholder, TEXT_MUTED)
                        .on_edit(accessor),
                ),
        )
}
