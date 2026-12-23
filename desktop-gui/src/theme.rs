use rune::tok::motion;
use rune::{col, el, row, text, text_input, Color, El, TextEdit, TextStyle};

/// Convert an 8-bit sRGB channel to linear sRGB for Rune's linear `Color`.
fn srgb_u8(v: u8) -> f32 {
    let x = v as f32 / 255.0;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

pub fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: srgb_u8(r),
        g: srgb_u8(g),
        b: srgb_u8(b),
        a: 1.0,
    }
}

pub fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color {
        r: srgb_u8(r),
        g: srgb_u8(g),
        b: srgb_u8(b),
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

pub const fn mono(size: f32) -> TextStyle {
    TextStyle::new(size, 400.0).mono()
}

pub const fn mono_med(size: f32) -> TextStyle {
    TextStyle::new(size, 500.0).mono()
}

pub const fn mono_semi(size: f32) -> TextStyle {
    TextStyle::new(size, 600.0).mono()
}

// Calm native macOS dark palette (linear sRGB via srgb_u8)
pub fn bg_app() -> Color {
    rgb(18, 20, 26)
}
pub fn bg_header() -> Color {
    rgb(24, 27, 35)
}
pub fn bg_surface() -> Color {
    rgb(27, 31, 41)
}
pub fn bg_surface_alt() -> Color {
    rgb(35, 40, 53)
}
pub fn bg_input() -> Color {
    rgb(14, 16, 22)
}
pub fn bg_selected() -> Color {
    rgba(56, 189, 248, 0.14)
}

pub fn border_subtle() -> Color {
    rgba(226, 232, 240, 0.10)
}
pub fn border_strong() -> Color {
    rgba(226, 232, 240, 0.20)
}

pub fn text_primary() -> Color {
    rgb(241, 245, 249)
}
pub fn text_secondary() -> Color {
    rgb(156, 167, 184)
}
pub fn text_muted() -> Color {
    rgb(107, 119, 138)
}

// Semantic & partition accents
pub fn accent() -> Color {
    rgb(56, 189, 248) // Sky 400
}
pub fn accent_solid() -> Color {
    rgb(14, 165, 233) // Sky 500
}

pub fn success() -> Color {
    rgb(52, 211, 153) // Emerald 400
}
pub fn success_bg() -> Color {
    rgba(16, 185, 129, 0.16)
}

pub fn danger() -> Color {
    rgb(248, 113, 113) // Red 400
}
pub fn danger_bg() -> Color {
    rgba(239, 68, 68, 0.16)
}

pub fn warn() -> Color {
    rgb(251, 191, 36) // Amber 400
}
pub fn warn_bg() -> Color {
    rgba(245, 158, 11, 0.16)
}

pub fn purple() -> Color {
    rgb(167, 139, 250) // Violet 400
}
pub fn part_ventoy() -> Color {
    rgb(59, 130, 246) // Blue 500
}
pub fn part_vtoyefi() -> Color {
    rgb(99, 102, 241) // Indigo 500
}
pub fn part_burnboot() -> Color {
    rgb(245, 158, 11) // Amber 500
}
pub fn part_burnlog() -> Color {
    rgb(16, 185, 129) // Emerald 500
}

pub fn control_off() -> Color {
    rgb(58, 66, 84)
}
pub fn knob_white() -> Color {
    rgb(248, 250, 252)
}

pub fn h_divider() -> El {
    el().w_full().h(1.0).fill(border_subtle())
}

pub fn v_divider() -> El {
    el().w(1.0).h_full().fill(border_subtle())
}

pub fn section_title(title: impl Into<String>, subtitle: Option<&str>) -> El {
    let mut header = col().min_w(0.0).clip_x().gap(3.0).child(
        text(title.into())
            .font(sans_semi(14.5))
            .color(text_primary())
            .w_full()
            .truncate(),
    );
    if let Some(sub) = subtitle {
        header = header.child(
            text(sub.to_string())
                .font(sans(12.0))
                .color(text_secondary())
                .w_full()
                .min_w(0.0)
                .wrap(),
        );
    }
    header
}

pub fn pill(label: impl Into<String>, fg: Color, bg: Color) -> El {
    row()
        .px(7.0)
        .py(2.5)
        .radius(5.0)
        .fill(bg)
        .border(1.0, fg.alpha(0.32))
        .center()
        .child(text(label.into()).font(sans_semi(10.5)).color(fg))
}

pub fn status_badge(status: &str) -> El {
    if status.eq_ignore_ascii_case("PASS") {
        pill("PASS", success(), success_bg())
    } else if status.eq_ignore_ascii_case("SKIPPED") {
        pill("SKIPPED", text_secondary(), bg_surface_alt())
    } else if status.eq_ignore_ascii_case("INCOMPLETE") {
        pill("INCOMPLETE", warn(), warn_bg())
    } else {
        pill(status.to_uppercase(), danger(), danger_bg())
    }
}

/// Flat key-value column without an enclosing card or border.
pub fn kv_item(label: &str, value: impl Into<String>) -> El {
    col()
        .min_w(0.0)
        .clip_x()
        .gap(2.0)
        .child(
            text(label.to_string())
                .font(sans_semi(10.0))
                .color(text_muted())
                .w_full()
                .truncate(),
        )
        .child(
            text(value.into())
                .font(sans_med(12.5))
                .color(text_primary())
                .w_full()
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
        .fill(knob_white())
        .absolute(if on { 20.0 } else { 3.0 }, 3.0);

    let switch = el()
        .key(key)
        .role("switch")
        .label(title)
        .checked(on)
        .focusable(true)
        .size(40.0, 22.0)
        .radius(11.0)
        .fill(if on { accent_solid() } else { control_off() })
        .motion(motion::SNAPPY)
        .on_press(on_toggle)
        .child(knob);

    row()
        .w_full()
        .min_w(0.0)
        .justify_between()
        .center_y()
        .gap(14.0)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .clip_x()
                .gap(2.0)
                .child(
                    text(title.to_string())
                        .font(sans_med(13.0))
                        .color(text_primary())
                        .w_full()
                        .truncate(),
                )
                .child(
                    text(description.to_string())
                        .font(sans(11.5))
                        .color(text_secondary())
                        .w_full()
                        .min_w(0.0)
                        .wrap(),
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
        .h(34.0)
        .radius(7.0)
        .center()
        .fill(if disabled {
            control_off()
        } else {
            accent_solid()
        })
        .child(text(label.into()).font(sans_semi(12.5)).color(if disabled {
            text_muted()
        } else {
            bg_app()
        }));
    if disabled {
        base
    } else {
        base.on_press(on_press)
    }
}

/// Button for an action that destroys data.
pub fn danger_button<S: 'static>(
    key: &'static str,
    label: impl Into<String>,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    row()
        .key(key)
        .role("button")
        .focusable(true)
        .px(16.0)
        .h(34.0)
        .radius(7.0)
        .center()
        .fill(danger())
        .on_press(on_press)
        .child(text(label.into()).font(sans_semi(12.5)).color(bg_app()))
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
        .h(30.0)
        .radius(7.0)
        .center()
        .fill(bg_surface_alt())
        .border(1.0, border_strong())
        .child(text(label.into()).font(sans_med(12.0)).color(if disabled {
            text_muted()
        } else {
            text_primary()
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
        .min_w(0.0)
        .clip_x()
        .gap(5.0)
        .child(
            text(label.to_string())
                .font(sans_med(11.5))
                .color(text_secondary())
                .w_full()
                .truncate(),
        )
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .h(32.0)
                .px(10.0)
                .center_y()
                .radius(7.0)
                .fill(bg_input())
                .border(1.0, border_strong())
                .clip_x()
                .child(
                    text_input(edit, sans(12.0).lh(18.0))
                        .key(key)
                        .label(label)
                        .single_line()
                        .grow(1.0)
                        .min_w(0.0)
                        .color(text_primary())
                        .placeholder(placeholder, text_muted())
                        .on_edit(accessor),
                ),
        )
}

/// Insert zero-width break opportunities inside long URLs and file paths so
/// wrapped status/error banners never clip horizontally.
pub fn insert_wrap_opportunities(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 32);
    for ch in input.chars() {
        out.push(ch);
        if matches!(ch, '/' | '?' | '&' | '=' | ':') {
            out.push('\u{200B}');
        }
    }
    out
}

/// Multi-line wrapped text that always stays inside its container width,
/// including long URLs, paths, and error chains.
pub fn wrapped_text(content: impl AsRef<str>, style: TextStyle, color: Color) -> El {
    text(insert_wrap_opportunities(content.as_ref()))
        .font(style)
        .color(color)
        .w_full()
        .min_w(0.0)
        .wrap()
}

/// Multi-line wrapped status or error banner.
pub fn wrapped_banner(
    key: Option<&'static str>,
    message: String,
    fg: Color,
    bg: Color,
    border_alpha: f32,
) -> El {
    let mut box_el = col()
        .w_full()
        .min_w(0.0)
        .clip_x()
        .px(12.0)
        .py(9.0)
        .radius(7.0)
        .fill(bg)
        .border(1.0, fg.alpha(border_alpha))
        .child(wrapped_text(&message, sans(12.0).lh(17.0), fg));
    if let Some(k) = key {
        box_el = box_el.key(k);
    }
    box_el
}

#[cfg(test)]
mod tests {
    use super::insert_wrap_opportunities;
    use std::fs;
    use std::path::Path;

    #[test]
    fn wrap_opportunities_break_urls_and_paths() {
        let s = insert_wrap_opportunities("https://github.com/ThomasMcFarlane/burnstick/pull/19");
        assert!(s.contains("/\u{200B}"));
        assert!(s.contains(":\u{200B}"));
    }

    #[test]
    fn views_have_no_unbounded_long_text_calls() {
        // Every multi-line or long text() call in desktop-gui/src/views/ must use
        // wrapped_text(), wrapped_banner(), .wrap(), or .truncate() so text never
        // overflows its container or window horizontally.
        let views_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/views");
        let mut violations = Vec::new();
        for entry in fs::read_dir(&views_dir).expect("read views dir") {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let src = fs::read_to_string(&path).expect("read view file");
            let lines: Vec<&str> = src.lines().collect();
            for (idx, line) in lines.iter().enumerate() {
                if !line.contains("text(")
                    || line.contains("wrapped_text(")
                    || line.contains("text_input(")
                    || line.contains("text_primary")
                    || line.contains("text_secondary")
                    || line.contains("text_muted")
                {
                    continue;
                }
                // Inspect the statement window (up to 10 lines) for .wrap() or .truncate().
                let end = (idx + 12).min(lines.len());
                let chunk = lines[idx..end].join("\n");
                let is_short_static_badge = chunk.contains("sans_semi(10")
                    || chunk.contains("sans_med(11")
                    || chunk.contains("sans_med(12")
                    || chunk.contains("sans_semi(12")
                    || chunk.contains("mono_med(11")
                    || chunk.contains("mono(11")
                    || chunk.contains("mono(10")
                    || chunk.contains("sans(10")
                    || chunk.contains("text(\"Burnstick\")");
                if !chunk.contains(".wrap()")
                    && !chunk.contains(".truncate()")
                    && !is_short_static_badge
                {
                    violations.push(format!("{}:{}", path.display(), idx + 1));
                }
            }
        }
        assert!(
            violations.is_empty(),
            "Found text() calls without .wrap() or .truncate(): {violations:?}"
        );
    }
}
