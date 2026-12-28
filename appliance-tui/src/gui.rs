use crate::app::{App, AppAction, AppCommand, AppMode, ToolStatus};
use crate::config::{DisplayRotation, TestTool};
use crate::evdev_input::{EvdevReader, InputEvent};
use crate::fb::Framebuffer;
use crate::runner::{run_linux_suite, RunnerEvent};
use crate::uefi::PowerAction;
use crossterm::event::KeyCode;
use fontdue::{Font, FontSettings, Metrics};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter};
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};

static FONT_SANS_REG: &[u8] = include_bytes!("../assets/fonts/LiberationSans-Regular.ttf");
static FONT_SANS_BOLD: &[u8] = include_bytes!("../assets/fonts/LiberationSans-Bold.ttf");
static FONT_MONO_REG: &[u8] = include_bytes!("../assets/fonts/LiberationMono-Regular.ttf");

// Flat dark palette matching desktop-gui/src/theme.rs
const BG_APP: (u8, u8, u8) = (18, 20, 26);
const BG_HEADER: (u8, u8, u8) = (22, 25, 33);
const BG_SIDEBAR: (u8, u8, u8) = (21, 24, 31);
const BG_SURFACE_ALT: (u8, u8, u8) = (32, 37, 49);
const BG_SURFACE_PRESS: (u8, u8, u8) = (46, 54, 70);
const BG_INPUT: (u8, u8, u8) = (13, 15, 20);
const BG_MODAL: (u8, u8, u8) = (24, 28, 37);
const DIVIDER: (u8, u8, u8, u8) = (226, 232, 240, 24);
const TEXT_PRIMARY: (u8, u8, u8) = (241, 245, 249);
const TEXT_SECONDARY: (u8, u8, u8) = (156, 167, 184);
const TEXT_MUTED: (u8, u8, u8) = (107, 119, 138);
const ACCENT: (u8, u8, u8) = (56, 189, 248);
const ACCENT_SOLID: (u8, u8, u8) = (14, 165, 233);
const ACCENT_PRESS: (u8, u8, u8) = (2, 132, 199);
const SUCCESS: (u8, u8, u8) = (52, 211, 153);
const DANGER: (u8, u8, u8) = (248, 113, 113);
const WARN: (u8, u8, u8) = (251, 191, 36);
const CONTROL_OFF: (u8, u8, u8) = (58, 66, 84);
const KNOB_WHITE: (u8, u8, u8) = (248, 250, 252);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum FontKind {
    SansReg,
    SansBold,
    MonoReg,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    kind: FontKind,
    ch: char,
    size_q: u16,
}

struct CachedGlyph {
    metrics: Metrics,
    bitmap: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
struct RectF {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl RectF {
    fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self {
            x,
            y,
            w: w.max(0.0),
            h: h.max(0.0),
        }
    }

    fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

struct HitTarget {
    id: u32,
    rect: RectF,
    action: AppAction,
}

/// Vertical finger travel, at scale 1.0, that turns a press on a list row into a drag.
const LIST_DRAG_THRESHOLD: f32 = 20.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListKind {
    Isos,
    Sensors,
}

/// The scrollable list on screen, as drawn in the last frame.
#[derive(Clone, Copy, Debug)]
struct ListArea {
    kind: ListKind,
    rect: RectF,
    row_h: f32,
    visible: usize,
    total: usize,
}

#[derive(Default)]
struct ListScroll {
    first: usize,
    /// Selection that was last scrolled into view.
    followed: Option<usize>,
}

impl ListScroll {
    /// Range of rows to draw. A changed selection scrolls into view. An unchanged one does not,
    /// so the user can drag away from it.
    fn layout(
        &mut self,
        total: usize,
        visible: usize,
        selected: Option<usize>,
    ) -> std::ops::Range<usize> {
        if self.followed != selected {
            self.followed = selected;
            if let Some(sel) = selected {
                self.first = self.first.clamp((sel + 1).saturating_sub(visible), sel);
            }
        }
        self.first = self.first.min(total.saturating_sub(visible));
        self.first..(self.first + visible).min(total)
    }
}

pub struct GuiRenderer {
    sans_reg: Font,
    sans_bold: Font,
    mono_reg: Font,
    glyph_cache: HashMap<GlyphKey, CachedGlyph>,
    pixmap: Pixmap,
    hit_targets: Vec<HitTarget>,
    log_area: Option<RectF>,
    list_area: Option<ListArea>,
    iso_scroll: ListScroll,
    sensor_scroll: ListScroll,
    modal_backdrop_action: Option<AppAction>,
    pressed_id: Option<u32>,
    next_id: u32,
}

impl GuiRenderer {
    pub fn new(width: u32, height: u32) -> Self {
        let sans_reg = Font::from_bytes(FONT_SANS_REG, FontSettings::default())
            .expect("embedded LiberationSans-Regular");
        let sans_bold = Font::from_bytes(FONT_SANS_BOLD, FontSettings::default())
            .expect("embedded LiberationSans-Bold");
        let mono_reg = Font::from_bytes(FONT_MONO_REG, FontSettings::default())
            .expect("embedded LiberationMono-Regular");
        let pixmap = Pixmap::new(width.max(320), height.max(240)).expect("create gui pixmap");
        Self {
            sans_reg,
            sans_bold,
            mono_reg,
            glyph_cache: HashMap::new(),
            pixmap,
            hit_targets: Vec::new(),
            log_area: None,
            list_area: None,
            iso_scroll: ListScroll::default(),
            sensor_scroll: ListScroll::default(),
            modal_backdrop_action: None,
            pressed_id: None,
            next_id: 1,
        }
    }

    pub fn width(&self) -> u32 {
        self.pixmap.width()
    }

    pub fn height(&self) -> u32 {
        self.pixmap.height()
    }

    fn scale(&self) -> f32 {
        let (w, h) = (self.width() as f32, self.height() as f32);
        (w / 1180.0).min(h / 720.0).clamp(0.72, 1.85)
    }

    pub fn data(&self) -> &[u8] {
        self.pixmap.data()
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        id
    }

    fn font(&self, kind: FontKind) -> &Font {
        match kind {
            FontKind::SansReg => &self.sans_reg,
            FontKind::SansBold => &self.sans_bold,
            FontKind::MonoReg => &self.mono_reg,
        }
    }

    fn glyph(&mut self, kind: FontKind, ch: char, size: f32) -> &CachedGlyph {
        let size_q = (size * 2.0).round().clamp(16.0, 200.0) as u16;
        let key = GlyphKey { kind, ch, size_q };
        self.glyph_cache.entry(key).or_insert_with(|| {
            let font = match kind {
                FontKind::SansReg => &self.sans_reg,
                FontKind::SansBold => &self.sans_bold,
                FontKind::MonoReg => &self.mono_reg,
            };
            let (metrics, bitmap) = font.rasterize(ch, size_q as f32 / 2.0);
            CachedGlyph { metrics, bitmap }
        })
    }

    fn measure_text(&mut self, kind: FontKind, text: &str, size: f32) -> f32 {
        let mut width = 0.0;
        for ch in text.chars() {
            width += self.glyph(kind, ch, size).metrics.advance_width;
        }
        width
    }

    fn truncate_text(&mut self, kind: FontKind, text: &str, size: f32, max_w: f32) -> String {
        if max_w <= 4.0 {
            return String::new();
        }
        if self.measure_text(kind, text, size) <= max_w {
            return text.to_string();
        }
        let ell_w = self.measure_text(kind, "...", size);
        if ell_w >= max_w {
            return String::new();
        }
        let mut out = String::new();
        let mut w = 0.0;
        for ch in text.chars() {
            let cw = self.glyph(kind, ch, size).metrics.advance_width;
            if w + cw + ell_w > max_w {
                break;
            }
            out.push(ch);
            w += cw;
        }
        out.push_str("...");
        out
    }

    fn wrap_text(&mut self, kind: FontKind, text: &str, size: f32, max_w: f32) -> Vec<String> {
        if max_w <= 12.0 {
            return vec![];
        }
        let mut lines = Vec::new();
        for paragraph in text.split('\n') {
            if paragraph.is_empty() {
                lines.push(String::new());
                continue;
            }
            let mut current = String::new();
            let mut current_w = 0.0;
            let space_w = self.glyph(kind, ' ', size).metrics.advance_width;

            for word in paragraph.split_whitespace() {
                let word_w = self.measure_text(kind, word, size);
                if current.is_empty() {
                    if word_w <= max_w {
                        current.push_str(word);
                        current_w = word_w;
                    } else {
                        let mut part = String::new();
                        let mut pw = 0.0;
                        for ch in word.chars() {
                            let cw = self.glyph(kind, ch, size).metrics.advance_width;
                            if pw + cw > max_w && !part.is_empty() {
                                lines.push(part);
                                part = String::new();
                                pw = 0.0;
                            }
                            part.push(ch);
                            pw += cw;
                        }
                        current = part;
                        current_w = pw;
                    }
                } else if current_w + space_w + word_w <= max_w {
                    current.push(' ');
                    current.push_str(word);
                    current_w += space_w + word_w;
                } else {
                    lines.push(current);
                    if word_w <= max_w {
                        current = word.to_string();
                        current_w = word_w;
                    } else {
                        let mut part = String::new();
                        let mut pw = 0.0;
                        for ch in word.chars() {
                            let cw = self.glyph(kind, ch, size).metrics.advance_width;
                            if pw + cw > max_w && !part.is_empty() {
                                lines.push(part);
                                part = String::new();
                                pw = 0.0;
                            }
                            part.push(ch);
                            pw += cw;
                        }
                        current = part;
                        current_w = pw;
                    }
                }
            }
            if !current.is_empty() {
                lines.push(current);
            }
        }
        lines
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &mut self,
        kind: FontKind,
        text: &str,
        x: f32,
        y_top: f32,
        size: f32,
        color: (u8, u8, u8),
        max_w: f32,
    ) {
        let fitted = self.truncate_text(kind, text, size, max_w);
        self.draw_text_raw(kind, &fitted, x, y_top, size, color);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_centered(
        &mut self,
        kind: FontKind,
        text: &str,
        rect: RectF,
        size: f32,
        color: (u8, u8, u8),
    ) {
        let fitted = self.truncate_text(kind, text, size, (rect.w - 10.0).max(4.0));
        let tw = self.measure_text(kind, &fitted, size);
        let x = rect.x + (rect.w - tw) * 0.5;
        let y = rect.y + (rect.h - size) * 0.5 - size * 0.08;
        self.draw_text_raw(kind, &fitted, x, y, size, color);
    }

    fn draw_text_raw(
        &mut self,
        kind: FontKind,
        text: &str,
        x: f32,
        y_top: f32,
        size: f32,
        color: (u8, u8, u8),
    ) {
        let ascent = self
            .font(kind)
            .horizontal_line_metrics(size)
            .map(|m| m.ascent)
            .unwrap_or(size * 0.8);
        let baseline = y_top + ascent;
        let mut pen_x = x;
        let pw = self.pixmap.width() as i32;
        let ph = self.pixmap.height() as i32;

        for ch in text.chars() {
            let (metrics, bitmap) = {
                let g = self.glyph(kind, ch, size);
                (g.metrics, g.bitmap.clone())
            };
            let gx = (pen_x + metrics.xmin as f32).round() as i32;
            let gy = (baseline - metrics.height as f32 - metrics.ymin as f32).round() as i32;
            let data = self.pixmap.data_mut();

            for row in 0..metrics.height {
                let py = gy + row as i32;
                if py < 0 || py >= ph {
                    continue;
                }
                let row_off = row * metrics.width;
                for col in 0..metrics.width {
                    let px = gx + col as i32;
                    if px < 0 || px >= pw {
                        continue;
                    }
                    let alpha = bitmap[row_off + col];
                    if alpha == 0 {
                        continue;
                    }
                    let idx = ((py as usize) * (pw as usize) + (px as usize)) * 4;
                    if alpha == 255 {
                        data[idx] = color.0;
                        data[idx + 1] = color.1;
                        data[idx + 2] = color.2;
                        data[idx + 3] = 255;
                    } else {
                        let a = alpha as u32;
                        let inv = 255 - a;
                        data[idx] = ((color.0 as u32 * a + data[idx] as u32 * inv) / 255) as u8;
                        data[idx + 1] =
                            ((color.1 as u32 * a + data[idx + 1] as u32 * inv) / 255) as u8;
                        data[idx + 2] =
                            ((color.2 as u32 * a + data[idx + 2] as u32 * inv) / 255) as u8;
                        data[idx + 3] = 255;
                    }
                }
            }
            pen_x += metrics.advance_width;
        }
    }

    fn fill_rect(&mut self, rect: RectF, rgba: (u8, u8, u8, u8)) {
        self.fill_rounded_rect(rect, 0.0, rgba);
    }

    fn fill_rounded_rect(&mut self, rect: RectF, radius: f32, rgba: (u8, u8, u8, u8)) {
        if rect.w <= 0.5 || rect.h <= 0.5 {
            return;
        }
        let Some(path) = rounded_rect_path(rect, radius) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color_rgba8(rgba.0, rgba.1, rgba.2, rgba.3);
        paint.anti_alias = true;
        self.pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    fn stroke_rounded_rect(
        &mut self,
        rect: RectF,
        radius: f32,
        width: f32,
        rgba: (u8, u8, u8, u8),
    ) {
        if rect.w <= 1.0 || rect.h <= 1.0 {
            return;
        }
        let Some(path) = rounded_rect_path(rect, radius) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color_rgba8(rgba.0, rgba.1, rgba.2, rgba.3);
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        self.pixmap
            .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_button(
        &mut self,
        rect: RectF,
        label: &str,
        font_size: f32,
        bg: (u8, u8, u8),
        bg_press: (u8, u8, u8),
        fg: (u8, u8, u8),
        border: Option<(u8, u8, u8, u8)>,
        radius: f32,
        action: AppAction,
    ) {
        let id = self.alloc_id();
        let is_pressed = self.pressed_id == Some(id);
        let fill = if is_pressed { bg_press } else { bg };
        self.fill_rounded_rect(rect, radius, (fill.0, fill.1, fill.2, 255));
        if let Some(b) = border {
            self.stroke_rounded_rect(rect, radius, 1.0, b);
        }
        self.draw_text_centered(FontKind::SansBold, label, rect, font_size, fg);
        self.hit_targets.push(HitTarget { id, rect, action });
    }

    fn draw_switch(&mut self, rect: RectF, on: bool, action: AppAction) {
        let id = self.alloc_id();
        let r = rect.h * 0.5;
        let track = if on { ACCENT_SOLID } else { CONTROL_OFF };
        self.fill_rounded_rect(rect, r, (track.0, track.1, track.2, 255));
        let pad = (rect.h * 0.14).max(3.0);
        let knob_d = rect.h - pad * 2.0;
        let knob_x = if on {
            rect.x + rect.w - pad - knob_d
        } else {
            rect.x + pad
        };
        self.fill_rounded_rect(
            RectF::new(knob_x, rect.y + pad, knob_d, knob_d),
            knob_d * 0.5,
            (KNOB_WHITE.0, KNOB_WHITE.1, KNOB_WHITE.2, 255),
        );
        let hit_rect = RectF::new(rect.x - 8.0, rect.y - 8.0, rect.w + 16.0, rect.h + 16.0);
        self.hit_targets.push(HitTarget {
            id,
            rect: hit_rect,
            action,
        });
    }

    fn draw_tag(
        &mut self,
        rect: RectF,
        label: &str,
        font_size: f32,
        fg: (u8, u8, u8),
        bg_rgba: (u8, u8, u8, u8),
    ) {
        self.fill_rounded_rect(rect, 4.0, bg_rgba);
        self.draw_text_centered(FontKind::SansBold, label, rect, font_size, fg);
    }

    pub fn render(&mut self, app: &App, mouse_cursor: Option<(f32, f32)>) {
        self.hit_targets.clear();
        self.log_area = None;
        self.list_area = None;
        if app.mode != AppMode::BootIsos {
            // Show the selected image again when the list opens next time.
            self.iso_scroll = ListScroll::default();
        }
        self.modal_backdrop_action = None;
        self.next_id = 1;

        let w = self.pixmap.width() as f32;
        let h = self.pixmap.height() as f32;
        let s = self.scale();

        self.pixmap
            .fill(Color::from_rgba8(BG_APP.0, BG_APP.1, BG_APP.2, 255));

        let header_h = 56.0 * s;
        let footer_h = 74.0 * s;

        let header_rect = RectF::new(0.0, 0.0, w, header_h);
        let footer_rect = RectF::new(0.0, h - footer_h, w, footer_h);
        let body_rect = RectF::new(0.0, header_h, w, (h - header_h - footer_h).max(120.0));

        self.draw_header(app, header_rect, s);
        self.draw_body(app, body_rect, s);
        self.draw_footer(app, footer_rect, s);

        match app.mode {
            AppMode::EditingValue => {
                self.hit_targets.clear();
                self.modal_backdrop_action = Some(AppAction::EditCancel);
                self.draw_keypad_modal(app, w, h, s);
            }
            AppMode::PowerMenu => {
                self.hit_targets.clear();
                self.modal_backdrop_action = Some(AppAction::ClosePowerMenu);
                self.draw_power_modal(w, h, s);
            }
            _ => {}
        }

        if let Some((mx, my)) = mouse_cursor {
            self.draw_mouse_cursor(mx * w, my * h, s);
        }
    }

    fn draw_header(&mut self, app: &App, rect: RectF, s: f32) {
        self.fill_rect(rect, (BG_HEADER.0, BG_HEADER.1, BG_HEADER.2, 255));
        self.fill_rect(RectF::new(0.0, rect.h - 1.0, rect.w, 1.0), DIVIDER);

        let pad = 18.0 * s;
        let tag_h = 28.0 * s;
        let tag_y = (rect.h - tag_h) * 0.5;

        // Flat brand label with subtle accent bar
        self.fill_rect(
            RectF::new(0.0, 0.0, 4.0 * s, rect.h),
            (ACCENT_SOLID.0, ACCENT_SOLID.1, ACCENT_SOLID.2, 255),
        );
        self.draw_text(
            FontKind::SansBold,
            "BURNSTICK",
            pad,
            rect.y + (rect.h - 16.0 * s) * 0.5,
            16.0 * s,
            ACCENT,
            120.0 * s,
        );

        let brand_end = pad + 112.0 * s;
        self.fill_rect(
            RectF::new(brand_end, 14.0 * s, 1.0, rect.h - 28.0 * s),
            DIVIDER,
        );

        // Mode status tag on far right (clickable in FinalReport to open/close REPORT.txt)
        let (mode_label, mode_fg, mode_bg) = match app.mode {
            AppMode::Setup | AppMode::EditingValue => ("SETUP", ACCENT, (56, 189, 248, 32)),
            AppMode::BootIsos => ("BOOT ISOS", ACCENT, (56, 189, 248, 32)),
            AppMode::PowerMenu => ("POWER", WARN, (245, 158, 11, 36)),
            AppMode::Running => ("RUNNING", WARN, (245, 158, 11, 40)),
            AppMode::FinalReport => {
                if app.show_report {
                    ("LOGS", ACCENT, (56, 189, 248, 40))
                } else {
                    match app.overall_status.as_deref() {
                        Some("PASS") => ("REPORT", SUCCESS, (16, 185, 129, 44)),
                        Some("FAIL") => ("REPORT", DANGER, (239, 68, 68, 44)),
                        _ => ("REPORT", WARN, (245, 158, 11, 44)),
                    }
                }
            }
        };
        let mode_w = 104.0 * s;
        let mode_rect = RectF::new(rect.w - pad - mode_w, tag_y, mode_w, tag_h);
        if app.mode == AppMode::FinalReport {
            self.draw_button(
                mode_rect,
                mode_label,
                12.5 * s,
                (mode_bg.0, mode_bg.1, mode_bg.2),
                BG_SURFACE_PRESS,
                mode_fg,
                Some((mode_fg.0, mode_fg.1, mode_fg.2, 140)),
                4.0 * s,
                AppAction::ToggleReportView,
            );
        } else {
            self.draw_tag(mode_rect, mode_label, 12.5 * s, mode_fg, mode_bg);
        }

        // Profile text left of mode tag
        let prof_label = format!("Profile: {}", app.profile_name);
        let prof_w = self
            .measure_text(FontKind::SansReg, &prof_label, 13.0 * s)
            .min(160.0 * s);
        let prof_x = mode_rect.x - 16.0 * s - prof_w;
        self.draw_text(
            FontKind::SansReg,
            &prof_label,
            prof_x,
            rect.y + (rect.h - 13.0 * s) * 0.5,
            13.0 * s,
            TEXT_SECONDARY,
            prof_w + 4.0,
        );

        // Hardware summary + machine ID
        let mid_x = brand_end + 16.0 * s;
        let mid_w = (prof_x - mid_x - 16.0 * s).max(40.0);
        let id_str = format!("ID {}", app.hw.machine_hash);
        self.draw_text(
            FontKind::SansBold,
            &id_str,
            mid_x,
            rect.y + 10.0 * s,
            13.5 * s,
            WARN,
            mid_w,
        );
        self.draw_text(
            FontKind::SansReg,
            &app.hw.summary_line(),
            mid_x,
            rect.y + 29.0 * s,
            12.5 * s,
            TEXT_SECONDARY,
            mid_w,
        );
    }

    fn draw_body(&mut self, app: &App, area: RectF, s: f32) {
        if app.mode == AppMode::BootIsos {
            self.draw_boot_isos_panel(app, area, s);
            return;
        }

        let sidebar_w = (area.w * 0.33).clamp(240.0 * s, 410.0 * s);
        let sidebar = RectF::new(area.x, area.y, sidebar_w, area.h);
        let detail = RectF::new(
            area.x + sidebar_w + 1.0,
            area.y,
            (area.w - sidebar_w - 1.0).max(200.0),
            area.h,
        );

        self.draw_sidebar(app, sidebar, s);
        self.fill_rect(RectF::new(area.x + sidebar_w, area.y, 1.0, area.h), DIVIDER);

        match app.mode {
            AppMode::Setup | AppMode::EditingValue | AppMode::PowerMenu | AppMode::BootIsos => {
                self.draw_setup_panel(app, detail, s);
            }
            AppMode::Running | AppMode::FinalReport => {
                self.draw_run_panel(app, detail, s);
            }
        }
    }

    fn draw_boot_isos_panel(&mut self, app: &App, area: RectF, s: f32) {
        let pad = 26.0 * s;
        let inner_x = area.x + pad;
        let inner_w = area.w - pad * 2.0;

        self.draw_text(
            FontKind::SansBold,
            "Bootable ISOs & Images",
            inner_x,
            area.y + pad,
            22.0 * s,
            TEXT_PRIMARY,
            inner_w - 140.0 * s,
        );
        self.draw_text(
            FontKind::SansReg,
            "Tap an image on the Ventoy USB partition to boot it automatically with no keyboard.",
            inner_x,
            area.y + pad + 32.0 * s,
            13.5 * s,
            TEXT_SECONDARY,
            inner_w - 140.0 * s,
        );

        self.draw_button(
            RectF::new(
                area.x + area.w - pad - 116.0 * s,
                area.y + pad,
                116.0 * s,
                40.0 * s,
            ),
            "Refresh",
            14.0 * s,
            BG_SURFACE_ALT,
            BG_SURFACE_PRESS,
            ACCENT,
            Some((ACCENT.0, ACCENT.1, ACCENT.2, 85)),
            5.0 * s,
            AppAction::RefreshIsos,
        );

        let list_top = area.y + pad + 64.0 * s;
        self.fill_rect(RectF::new(inner_x, list_top, inner_w, 1.0), DIVIDER);

        let status_h = 38.0 * s;
        let list_bottom = area.y + area.h - pad - status_h - 14.0 * s;
        let list_h = (list_bottom - list_top - 1.0).max(80.0);

        if app.iso_entries.is_empty() {
            self.draw_text(
                FontKind::SansBold,
                "No bootable ISO, IMG, WIM, or EFI files found",
                inner_x,
                list_top + 28.0 * s,
                16.0 * s,
                TEXT_PRIMARY,
                inner_w,
            );
            self.draw_text(
                FontKind::SansReg,
                "Copy .iso files onto the Ventoy partition of this USB stick, then tap Refresh.",
                inner_x,
                list_top + 56.0 * s,
                14.0 * s,
                TEXT_SECONDARY,
                inner_w,
            );
        } else {
            let row_h = 64.0 * s;
            let visible = (list_h / row_h).floor().max(1.0) as usize;
            let total = app.iso_entries.len();
            let rows = self
                .iso_scroll
                .layout(total, visible, Some(app.selected_iso));
            let list_rect = RectF::new(inner_x, list_top + 1.0, inner_w, visible as f32 * row_h);
            let row_w = self.show_list(ListKind::Isos, list_rect, row_h, visible, total, s);

            for (vis_idx, idx) in rows.enumerate() {
                let entry = &app.iso_entries[idx];
                let ry = list_top + 1.0 + vis_idx as f32 * row_h;
                let row_rect = RectF::new(inner_x, ry, row_w, row_h);
                let selected = idx == app.selected_iso;
                let row_id = self.alloc_id();
                let pressed = self.pressed_id == Some(row_id);

                if pressed {
                    self.fill_rect(
                        row_rect,
                        (
                            BG_SURFACE_PRESS.0,
                            BG_SURFACE_PRESS.1,
                            BG_SURFACE_PRESS.2,
                            255,
                        ),
                    );
                } else if selected {
                    self.fill_rect(row_rect, (56, 189, 248, 24));
                    self.fill_rect(
                        RectF::new(row_rect.x, row_rect.y, 3.0 * s, row_rect.h),
                        (ACCENT.0, ACCENT.1, ACCENT.2, 255),
                    );
                }
                self.fill_rect(
                    RectF::new(row_rect.x, row_rect.y + row_rect.h - 1.0, row_rect.w, 1.0),
                    DIVIDER,
                );

                let size_w = 110.0 * s;
                self.draw_text(
                    FontKind::SansBold,
                    &entry.name,
                    row_rect.x + 18.0 * s,
                    row_rect.y + 12.0 * s,
                    16.0 * s,
                    if selected {
                        TEXT_PRIMARY
                    } else {
                        (222, 228, 238)
                    },
                    row_rect.w - size_w - 36.0 * s,
                );
                self.draw_text(
                    FontKind::MonoReg,
                    &entry.rel_path,
                    row_rect.x + 18.0 * s,
                    row_rect.y + 37.0 * s,
                    12.5 * s,
                    TEXT_SECONDARY,
                    row_rect.w - size_w - 36.0 * s,
                );
                self.draw_text(
                    FontKind::SansBold,
                    &entry.size_label(),
                    row_rect.x + row_rect.w - size_w - 14.0 * s,
                    row_rect.y + (row_rect.h - 14.0 * s) * 0.5,
                    14.0 * s,
                    TEXT_SECONDARY,
                    size_w,
                );

                self.hit_targets.push(HitTarget {
                    id: row_id,
                    rect: row_rect,
                    action: AppAction::SelectIso(idx),
                });
            }
        }

        // Bottom status strip
        let banner = RectF::new(inner_x, area.y + area.h - pad - status_h, inner_w, status_h);
        self.fill_rect(banner, (56, 189, 248, 18));
        self.fill_rect(
            RectF::new(banner.x, banner.y, 3.0 * s, banner.h),
            (ACCENT.0, ACCENT.1, ACCENT.2, 220),
        );
        self.draw_text(
            FontKind::SansReg,
            &app.status_message,
            banner.x + 14.0 * s,
            banner.y + (banner.h - 13.5 * s) * 0.5,
            13.5 * s,
            TEXT_PRIMARY,
            banner.w - 24.0 * s,
        );
    }

    fn draw_sidebar(&mut self, app: &App, area: RectF, s: f32) {
        self.fill_rect(area, (BG_SIDEBAR.0, BG_SIDEBAR.1, BG_SIDEBAR.2, 255));

        let pad_x = 18.0 * s;
        let head_h = 38.0 * s;
        self.draw_text(
            FontKind::SansBold,
            "TEST STAGES",
            area.x + pad_x,
            area.y + 13.0 * s,
            11.5 * s,
            TEXT_MUTED,
            area.w - pad_x * 2.0,
        );
        self.fill_rect(RectF::new(area.x, area.y + head_h, area.w, 1.0), DIVIDER);

        let list_y = area.y + head_h + 1.0;
        let list_h = (area.h - head_h - 1.0).max(60.0);
        let count = app.items.len().max(1);
        let row_h = (list_h / count as f32).clamp(48.0 * s, 96.0 * s);

        let is_setup = matches!(
            app.mode,
            AppMode::Setup | AppMode::EditingValue | AppMode::PowerMenu
        );

        for (idx, item) in app.items.iter().enumerate() {
            let ry = list_y + idx as f32 * row_h;
            let row_rect = RectF::new(area.x, ry, area.w, row_h);
            let selected = idx == app.selected_index;
            let row_id = self.alloc_id();
            let pressed = self.pressed_id == Some(row_id);

            if pressed {
                self.fill_rect(
                    row_rect,
                    (
                        BG_SURFACE_PRESS.0,
                        BG_SURFACE_PRESS.1,
                        BG_SURFACE_PRESS.2,
                        255,
                    ),
                );
            } else if selected {
                self.fill_rect(row_rect, (56, 189, 248, 24));
                self.fill_rect(
                    RectF::new(row_rect.x, row_rect.y, 3.0 * s, row_rect.h),
                    (ACCENT.0, ACCENT.1, ACCENT.2, 255),
                );
            }

            // Hairline row separator
            self.fill_rect(
                RectF::new(row_rect.x, row_rect.y + row_rect.h - 1.0, row_rect.w, 1.0),
                DIVIDER,
            );

            self.hit_targets.push(HitTarget {
                id: row_id,
                rect: row_rect,
                action: AppAction::SelectStage(idx),
            });

            let right_w = if is_setup { 54.0 * s } else { 82.0 * s };
            let text_x = row_rect.x + pad_x;
            let text_w = (row_rect.w - right_w - pad_x * 2.0 - 10.0 * s).max(40.0);

            self.draw_text(
                FontKind::SansBold,
                item.config.tool.display_name(),
                text_x,
                row_rect.y + row_rect.h * 0.20,
                15.5 * s,
                if selected {
                    TEXT_PRIMARY
                } else {
                    (218, 224, 235)
                },
                text_w,
            );

            let sub = if is_setup {
                if item.config.enabled {
                    format_stage_value(item.config.tool, item.config.value)
                } else {
                    "Disabled".to_string()
                }
            } else if !item.detail.is_empty() {
                item.detail.clone()
            } else {
                format_stage_value(item.config.tool, item.config.value)
            };
            self.draw_text(
                FontKind::SansReg,
                &sub,
                text_x,
                row_rect.y + row_rect.h * 0.56,
                12.5 * s,
                TEXT_SECONDARY,
                text_w,
            );

            if is_setup {
                let sw_h = 28.0 * s;
                let sw_w = 50.0 * s;
                let sw_rect = RectF::new(
                    row_rect.x + row_rect.w - sw_w - pad_x,
                    row_rect.y + (row_rect.h - sw_h) * 0.5,
                    sw_w,
                    sw_h,
                );
                self.draw_switch(sw_rect, item.config.enabled, AppAction::ToggleStage(idx));
            } else {
                let (fg, bg) = match item.status {
                    ToolStatus::Pending => (TEXT_MUTED, (58, 66, 84, 110)),
                    ToolStatus::Running => (WARN, (245, 158, 11, 40)),
                    ToolStatus::Pass => (SUCCESS, (16, 185, 129, 40)),
                    ToolStatus::Fail => (DANGER, (239, 68, 68, 40)),
                    ToolStatus::Skipped => (ACCENT, (56, 189, 248, 32)),
                };
                let badge_h = 26.0 * s;
                let badge_w = 78.0 * s;
                let badge_rect = RectF::new(
                    row_rect.x + row_rect.w - badge_w - pad_x,
                    row_rect.y + (row_rect.h - badge_h) * 0.5,
                    badge_w,
                    badge_h,
                );
                self.draw_tag(badge_rect, item.status.badge(), 11.0 * s, fg, bg);
            }
        }
    }

    fn draw_setup_panel(&mut self, app: &App, area: RectF, s: f32) {
        let pad = 26.0 * s;
        let inner_x = area.x + pad;
        let inner_w = area.w - pad * 2.0;

        if let Some(item) = app.items.get(app.selected_index) {
            // Stage header directly on BG_APP
            let sw_w = 58.0 * s;
            let sw_h = 32.0 * s;
            self.draw_text(
                FontKind::SansBold,
                item.config.tool.display_name(),
                inner_x,
                area.y + pad,
                25.0 * s,
                TEXT_PRIMARY,
                inner_w - sw_w - 92.0 * s,
            );
            let enabled_lbl = if item.config.enabled {
                "ENABLED"
            } else {
                "DISABLED"
            };
            self.draw_text(
                FontKind::SansBold,
                enabled_lbl,
                area.x + area.w - pad - sw_w - 86.0 * s,
                area.y + pad + 8.0 * s,
                12.5 * s,
                if item.config.enabled {
                    SUCCESS
                } else {
                    TEXT_MUTED
                },
                82.0 * s,
            );
            self.draw_switch(
                RectF::new(area.x + area.w - pad - sw_w, area.y + pad, sw_w, sw_h),
                item.config.enabled,
                AppAction::ToggleSelected,
            );

            // Wrapped description
            let mut cur_y = area.y + pad + 42.0 * s;
            let desc_lines = self.wrap_text(
                FontKind::SansReg,
                item.config.tool.description(),
                15.0 * s,
                inner_w,
            );
            for line in desc_lines.iter().take(4) {
                self.draw_text_raw(
                    FontKind::SansReg,
                    line,
                    inner_x,
                    cur_y,
                    15.0 * s,
                    TEXT_SECONDARY,
                );
                cur_y += 22.0 * s;
            }

            // Hairline divider before controls
            cur_y += 14.0 * s;
            self.fill_rect(RectF::new(inner_x, cur_y, inner_w, 1.0), DIVIDER);
            cur_y += 20.0 * s;

            self.draw_text(
                FontKind::SansBold,
                if item.config.tool == TestTool::MemTest86Plus {
                    "PASSES"
                } else {
                    "DURATION"
                },
                inner_x,
                cur_y,
                11.5 * s,
                TEXT_MUTED,
                inner_w,
            );
            cur_y += 22.0 * s;

            // Flat stepper bar
            let ctrl_h = 52.0 * s;
            let btn_sq = 58.0 * s;
            let keypad_w = 124.0 * s;
            let val_w = (inner_w - btn_sq * 2.0 - keypad_w - 24.0 * s).clamp(110.0 * s, 260.0 * s);

            self.draw_button(
                RectF::new(inner_x, cur_y, btn_sq, ctrl_h),
                "-",
                24.0 * s,
                BG_SURFACE_ALT,
                BG_SURFACE_PRESS,
                TEXT_PRIMARY,
                Some((226, 232, 240, 32)),
                5.0 * s,
                AppAction::StepDownSelected,
            );

            let val_rect = RectF::new(inner_x + btn_sq + 8.0 * s, cur_y, val_w, ctrl_h);
            self.fill_rounded_rect(val_rect, 5.0 * s, (BG_INPUT.0, BG_INPUT.1, BG_INPUT.2, 255));
            self.stroke_rounded_rect(val_rect, 5.0 * s, 1.0, (226, 232, 240, 28));
            let val_str = format!("{} {}", item.config.value, item.config.tool.unit_label());
            self.draw_text_centered(FontKind::SansBold, &val_str, val_rect, 19.0 * s, WARN);
            let val_id = self.alloc_id();
            self.hit_targets.push(HitTarget {
                id: val_id,
                rect: val_rect,
                action: AppAction::StartEditSelected,
            });

            self.draw_button(
                RectF::new(val_rect.x + val_rect.w + 8.0 * s, cur_y, btn_sq, ctrl_h),
                "+",
                24.0 * s,
                BG_SURFACE_ALT,
                BG_SURFACE_PRESS,
                TEXT_PRIMARY,
                Some((226, 232, 240, 32)),
                5.0 * s,
                AppAction::StepUpSelected,
            );

            self.draw_button(
                RectF::new(
                    val_rect.x + val_rect.w + btn_sq + 16.0 * s,
                    cur_y,
                    keypad_w,
                    ctrl_h,
                ),
                "Keypad",
                14.5 * s,
                BG_SURFACE_ALT,
                BG_SURFACE_PRESS,
                ACCENT,
                Some((ACCENT.0, ACCENT.1, ACCENT.2, 85)),
                5.0 * s,
                AppAction::StartEditSelected,
            );

            // One-tap button to disable all other stages and run only the selected test
            cur_y += ctrl_h + 14.0 * s;
            let solo_w = 180.0 * s;
            let solo_h = 42.0 * s;
            self.draw_button(
                RectF::new(inner_x, cur_y, solo_w, solo_h),
                "Run Only This",
                14.0 * s,
                BG_SURFACE_ALT,
                BG_SURFACE_PRESS,
                WARN,
                Some((WARN.0, WARN.1, WARN.2, 85)),
                5.0 * s,
                AppAction::SoloSelected,
            );

            // Flat Presets section anchored near bottom of detail area
            let preset_section_h = 112.0 * s;
            let status_h = 38.0 * s;
            let preset_top = area.y + area.h - pad - status_h - 14.0 * s - preset_section_h;

            self.fill_rect(RectF::new(inner_x, preset_top, inner_w, 1.0), DIVIDER);
            self.draw_text(
                FontKind::SansBold,
                "PRESETS",
                inner_x,
                preset_top + 16.0 * s,
                11.5 * s,
                TEXT_MUTED,
                inner_w,
            );

            let presets = [
                ("memtest", "MemTest Only", "1 pass · RAM only"),
                ("quick", "Quick", "1 pass · 60s stages"),
                ("standard", "Standard", "4 passes · 30m / 20m"),
                ("thorough", "Thorough", "8 passes · 2h / 1h"),
            ];
            let seg_y = preset_top + 38.0 * s;
            let seg_h = 66.0 * s;
            let seg_w = inner_w / presets.len() as f32;

            for (i, (key, title, sub)) in presets.iter().enumerate() {
                let pr = RectF::new(inner_x + i as f32 * seg_w, seg_y, seg_w, seg_h);
                let active = app.profile_name.eq_ignore_ascii_case(key);
                let id = self.alloc_id();
                let pressed = self.pressed_id == Some(id);
                let bg = if pressed {
                    (
                        BG_SURFACE_PRESS.0,
                        BG_SURFACE_PRESS.1,
                        BG_SURFACE_PRESS.2,
                        255,
                    )
                } else if active {
                    (56, 189, 248, 24)
                } else {
                    (BG_HEADER.0, BG_HEADER.1, BG_HEADER.2, 255)
                };
                self.fill_rect(pr, bg);
                // Top and bottom hairlines + vertical dividers between segments
                self.fill_rect(RectF::new(pr.x, pr.y, pr.w, 1.0), DIVIDER);
                if active {
                    self.fill_rect(
                        RectF::new(pr.x, pr.y + pr.h - 2.5 * s, pr.w, 2.5 * s),
                        (ACCENT.0, ACCENT.1, ACCENT.2, 255),
                    );
                } else {
                    self.fill_rect(RectF::new(pr.x, pr.y + pr.h - 1.0, pr.w, 1.0), DIVIDER);
                }
                if i > 0 {
                    self.fill_rect(RectF::new(pr.x, pr.y, 1.0, pr.h), DIVIDER);
                }

                self.draw_text(
                    FontKind::SansBold,
                    title,
                    pr.x + 14.0 * s,
                    pr.y + 13.0 * s,
                    16.0 * s,
                    if active { ACCENT } else { TEXT_PRIMARY },
                    pr.w - 24.0 * s,
                );
                self.draw_text(
                    FontKind::SansReg,
                    sub,
                    pr.x + 14.0 * s,
                    pr.y + 38.0 * s,
                    12.0 * s,
                    TEXT_SECONDARY,
                    pr.w - 24.0 * s,
                );
                self.hit_targets.push(HitTarget {
                    id,
                    rect: pr,
                    action: AppAction::ApplyPreset(key),
                });
            }

            // Flat left-accent status strip at bottom
            let banner = RectF::new(inner_x, area.y + area.h - pad - status_h, inner_w, status_h);
            self.fill_rect(banner, (56, 189, 248, 18));
            self.fill_rect(
                RectF::new(banner.x, banner.y, 3.0 * s, banner.h),
                (ACCENT.0, ACCENT.1, ACCENT.2, 220),
            );
            self.draw_text(
                FontKind::SansReg,
                &app.status_message,
                banner.x + 14.0 * s,
                banner.y + (banner.h - 13.5 * s) * 0.5,
                13.5 * s,
                TEXT_PRIMARY,
                banner.w - 24.0 * s,
            );
        }
    }

    fn draw_run_panel(&mut self, app: &App, area: RectF, s: f32) {
        let metric_h = 72.0 * s;
        let banner_h = 40.0 * s;

        // Flat hairline-separated telemetry strip (CPU, RAM, Errors, Timer/Verdict)
        let tile_w = area.w / 4.0;
        let (cpu_lbl, cpu_val) = cpu_tile(app);
        let ram_val = if app.telemetry.ram_total_mb > 0 {
            format!(
                "{:.1}/{:.1}G ({}%)",
                app.telemetry.ram_used_mb as f64 / 1024.0,
                app.telemetry.ram_total_mb as f64 / 1024.0,
                app.telemetry.ram_usage_pct
            )
        } else {
            format!("{:.1} GiB", app.hw.ram_total_mb as f64 / 1024.0)
        };
        let err_val = format!(
            "{}/{} · {}",
            app.edac_ce,
            app.edac_ue,
            app.mce_errors + app.kernel_hw_errors
        );
        let err_col = if app.edac_ue > 0 || app.mce_errors > 0 || app.kernel_hw_errors > 0 {
            DANGER
        } else {
            SUCCESS
        };
        let (time_lbl, time_val, time_col) = if let Some(started) = app.stage_started_at {
            let elapsed = started.elapsed().as_secs();
            let rem = app.stage_target_secs.saturating_sub(elapsed);
            ("STAGE TIMER", format!("{elapsed}s / ~{rem}s"), ACCENT)
        } else if let Some(ref st) = app.overall_status {
            let col = if st == "PASS" { SUCCESS } else { DANGER };
            ("VERDICT", st.clone(), col)
        } else {
            ("STAGE TIMER", "Idle".to_string(), TEXT_SECONDARY)
        };

        let tiles = [
            (cpu_lbl.as_str(), cpu_val, WARN),
            ("RAM USAGE", ram_val, ACCENT),
            ("EDAC · MCE/HW", err_val, err_col),
            (time_lbl, time_val, time_col),
        ];

        for (i, (lbl, val, col)) in tiles.iter().enumerate() {
            let tx = area.x + i as f32 * tile_w;
            if i > 0 {
                self.fill_rect(
                    RectF::new(tx, area.y + 12.0 * s, 1.0, metric_h - 24.0 * s),
                    DIVIDER,
                );
            }
            self.draw_text(
                FontKind::SansBold,
                lbl,
                tx + 18.0 * s,
                area.y + 14.0 * s,
                11.0 * s,
                TEXT_MUTED,
                tile_w - 28.0 * s,
            );
            self.draw_text(
                FontKind::SansBold,
                val,
                tx + 18.0 * s,
                area.y + 34.0 * s,
                20.0 * s,
                *col,
                tile_w - 28.0 * s,
            );
        }
        self.fill_rect(RectF::new(area.x, area.y + metric_h, area.w, 1.0), DIVIDER);

        // Flat Status / Verdict strip (tap to expand/collapse long truncated text)
        let (b_text, b_fg, b_bg) =
            if let (Some(status), Some(fault)) = (&app.overall_status, &app.fault_domain) {
                let text = if let Some(ref rel) = app.run_dir_rel {
                    format!("{status} | Fault: {fault} | Saved: BURNLOG/{rel}")
                } else {
                    format!("{status} | Fault Isolation: {fault}")
                };
                if status == "PASS" {
                    (text, SUCCESS, (16, 185, 129, 28))
                } else {
                    (text, DANGER, (239, 68, 68, 30))
                }
            } else {
                (app.status_message.clone(), ACCENT, (56, 189, 248, 22))
            };
        let banner_font_sz = 13.5 * s;
        let banner_line_h = 19.0 * s;
        let banner_text_w = (area.w - 110.0 * s).max(80.0);
        let banner_wrapped =
            self.wrap_text(FontKind::SansBold, &b_text, banner_font_sz, banner_text_w);
        let banner_overflows = banner_wrapped.len() > 1;
        let expanded_lines = if app.banner_expanded && !banner_wrapped.is_empty() {
            banner_wrapped.len().min(6)
        } else {
            1
        };
        let actual_banner_h = if expanded_lines > 1 {
            (expanded_lines as f32 * banner_line_h + 18.0 * s).max(banner_h)
        } else {
            banner_h
        };
        let banner = RectF::new(area.x, area.y + metric_h + 1.0, area.w, actual_banner_h);
        let banner_id = self.alloc_id();
        self.fill_rect(banner, b_bg);
        self.fill_rect(
            RectF::new(banner.x, banner.y, 3.0 * s, banner.h),
            (b_fg.0, b_fg.1, b_fg.2, 220),
        );
        if expanded_lines > 1 {
            for (row, line) in banner_wrapped.iter().take(expanded_lines).enumerate() {
                self.draw_text_raw(
                    FontKind::SansBold,
                    line,
                    banner.x + 18.0 * s,
                    banner.y + 9.0 * s + row as f32 * banner_line_h,
                    banner_font_sz,
                    b_fg,
                );
            }
        } else {
            self.draw_text(
                FontKind::SansBold,
                &b_text,
                banner.x + 18.0 * s,
                banner.y + (banner.h - banner_font_sz) * 0.5,
                banner_font_sz,
                b_fg,
                banner_text_w,
            );
        }
        if banner_overflows || app.banner_expanded {
            let hint = if app.banner_expanded {
                "Collapse"
            } else {
                "Expand"
            };
            let hint_w = 70.0 * s;
            self.draw_text(
                FontKind::SansBold,
                hint,
                banner.x + banner.w - hint_w - 14.0 * s,
                banner.y + 11.0 * s,
                11.5 * s,
                TEXT_PRIMARY,
                hint_w,
            );
        }
        self.hit_targets.push(HitTarget {
            id: banner_id,
            rect: banner,
            action: AppAction::ToggleBannerExpand,
        });
        self.fill_rect(
            RectF::new(area.x, banner.y + banner.h, area.w, 1.0),
            DIVIDER,
        );

        // Full-bleed flat Log Header + Log Well
        let log_top = banner.y + banner.h + 1.0;
        let head_h = 44.0 * s;
        self.fill_rect(
            RectF::new(area.x, log_top, area.w, head_h),
            (BG_HEADER.0, BG_HEADER.1, BG_HEADER.2, 255),
        );
        self.fill_rect(RectF::new(area.x, log_top + head_h, area.w, 1.0), DIVIDER);

        let btn_h = 30.0 * s;
        let btn_y = log_top + (head_h - btn_h) * 0.5;
        let btn_w = 58.0 * s;
        let wrap_w = 88.0 * s;
        let lr_w = 34.0 * s;
        let mut cursor_x = area.x + area.w - 14.0 * s;

        // Live / Top button
        cursor_x -= btn_w;
        self.draw_button(
            RectF::new(cursor_x, btn_y, btn_w, btn_h),
            if app.show_sensors || app.show_report {
                "Top"
            } else {
                "Live"
            },
            12.0 * s,
            BG_SURFACE_ALT,
            BG_SURFACE_PRESS,
            ACCENT,
            Some((ACCENT.0, ACCENT.1, ACCENT.2, 75)),
            4.0 * s,
            AppAction::ScrollLogsToBottom,
        );

        // Down button
        cursor_x -= btn_w + 6.0 * s;
        self.draw_button(
            RectF::new(cursor_x, btn_y, btn_w, btn_h),
            "Down",
            12.0 * s,
            BG_SURFACE_ALT,
            BG_SURFACE_PRESS,
            TEXT_PRIMARY,
            Some((226, 232, 240, 30)),
            4.0 * s,
            AppAction::ScrollLogs(-8),
        );

        // Up button
        cursor_x -= btn_w + 6.0 * s;
        self.draw_button(
            RectF::new(cursor_x, btn_y, btn_w, btn_h),
            "Up",
            12.0 * s,
            BG_SURFACE_ALT,
            BG_SURFACE_PRESS,
            TEXT_PRIMARY,
            Some((226, 232, 240, 30)),
            4.0 * s,
            AppAction::ScrollLogs(8),
        );

        // Horizontal scroll buttons when Word Wrap is OFF (Logs only)
        if !app.log_wrap && !app.show_sensors && !app.show_report {
            cursor_x -= lr_w + 6.0 * s;
            self.draw_button(
                RectF::new(cursor_x, btn_y, lr_w, btn_h),
                ">",
                13.0 * s,
                BG_SURFACE_ALT,
                BG_SURFACE_PRESS,
                TEXT_PRIMARY,
                Some((226, 232, 240, 30)),
                4.0 * s,
                AppAction::ScrollLogsX(12),
            );
            cursor_x -= lr_w + 4.0 * s;
            self.draw_button(
                RectF::new(cursor_x, btn_y, lr_w, btn_h),
                "<",
                13.0 * s,
                BG_SURFACE_ALT,
                BG_SURFACE_PRESS,
                TEXT_PRIMARY,
                Some((226, 232, 240, 30)),
                4.0 * s,
                AppAction::ScrollLogsX(-12),
            );
        }

        // Word Wrap toggle button (only when viewing Logs)
        if !app.show_sensors && !app.show_report {
            cursor_x -= wrap_w + 8.0 * s;
            let wrap_lbl = if app.log_wrap {
                "Wrap: ON"
            } else {
                "Wrap: OFF"
            };
            self.draw_button(
                RectF::new(cursor_x, btn_y, wrap_w, btn_h),
                wrap_lbl,
                11.5 * s,
                if app.log_wrap {
                    (22, 54, 74)
                } else {
                    BG_SURFACE_ALT
                },
                BG_SURFACE_PRESS,
                if app.log_wrap { ACCENT } else { TEXT_SECONDARY },
                Some(if app.log_wrap {
                    (ACCENT.0, ACCENT.1, ACCENT.2, 130)
                } else {
                    (226, 232, 240, 30)
                }),
                4.0 * s,
                AppAction::ToggleLogWrap,
            );
        }

        // Report toggle button (available in FinalReport mode)
        if app.mode == AppMode::FinalReport || !app.report_lines.is_empty() {
            let rep_w = 82.0 * s;
            cursor_x -= rep_w + 8.0 * s;
            self.draw_button(
                RectF::new(cursor_x, btn_y, rep_w, btn_h),
                if app.show_report { "Logs" } else { "Report" },
                11.5 * s,
                if app.show_report {
                    (22, 54, 74)
                } else {
                    BG_SURFACE_ALT
                },
                BG_SURFACE_PRESS,
                if app.show_report { ACCENT } else { WARN },
                Some(if app.show_report {
                    (ACCENT.0, ACCENT.1, ACCENT.2, 130)
                } else {
                    (WARN.0, WARN.1, WARN.2, 110)
                }),
                4.0 * s,
                AppAction::ToggleReportView,
            );
        }

        // Sensors / Logs toggle button
        let sens_w = 82.0 * s;
        cursor_x -= sens_w + 8.0 * s;
        self.draw_button(
            RectF::new(cursor_x, btn_y, sens_w, btn_h),
            if app.show_sensors { "Logs" } else { "Sensors" },
            11.5 * s,
            if app.show_sensors {
                (22, 54, 74)
            } else {
                BG_SURFACE_ALT
            },
            BG_SURFACE_PRESS,
            if app.show_sensors { ACCENT } else { WARN },
            Some(if app.show_sensors {
                (ACCENT.0, ACCENT.1, ACCENT.2, 130)
            } else {
                (WARN.0, WARN.1, WARN.2, 85)
            }),
            4.0 * s,
            AppAction::ToggleSensorsView,
        );

        let title_w = (cursor_x - (area.x + 18.0 * s) - 10.0 * s).max(60.0);
        if app.show_report {
            let report_title = if let Some(ref rel) = app.run_dir_rel {
                format!("Burn-In Report (BURNLOG/{rel}/REPORT.txt)")
            } else {
                "Burn-In Report (REPORT.txt)".to_string()
            };
            self.draw_text(
                FontKind::SansBold,
                &report_title,
                area.x + 18.0 * s,
                log_top + (head_h - 14.5 * s) * 0.5,
                14.5 * s,
                TEXT_PRIMARY,
                title_w,
            );
            let well = RectF::new(
                area.x,
                log_top + head_h + 1.0,
                area.w,
                (area.y + area.h - (log_top + head_h + 1.0)).max(40.0),
            );
            self.log_area = Some(well);
            self.fill_rect(well, (BG_INPUT.0, BG_INPUT.1, BG_INPUT.2, 255));
            self.draw_report_well(app, well, s);
            return;
        }
        if app.show_sensors {
            self.draw_text(
                FontKind::SansBold,
                "Live Device Temperatures, Fans & I/O",
                area.x + 18.0 * s,
                log_top + (head_h - 14.5 * s) * 0.5,
                14.5 * s,
                TEXT_PRIMARY,
                title_w,
            );
            let well = RectF::new(
                area.x,
                log_top + head_h + 1.0,
                area.w,
                (area.y + area.h - (log_top + head_h + 1.0)).max(40.0),
            );
            self.fill_rect(well, (BG_INPUT.0, BG_INPUT.1, BG_INPUT.2, 255));
            self.draw_sensors_well(app, well, s);
            return;
        }
        if let Some(item) = app.items.get(app.selected_index) {
            let title = if item.detail.is_empty() {
                format!("{} Log", item.config.tool.display_name())
            } else {
                format!("{} Log ({})", item.config.tool.display_name(), item.detail)
            };
            self.draw_text(
                FontKind::SansBold,
                &title,
                area.x + 18.0 * s,
                log_top + (head_h - 14.5 * s) * 0.5,
                14.5 * s,
                TEXT_PRIMARY,
                title_w,
            );

            let well = RectF::new(
                area.x,
                log_top + head_h + 1.0,
                area.w,
                (area.y + area.h - (log_top + head_h + 1.0)).max(40.0),
            );
            self.log_area = Some(well);
            self.fill_rect(well, (BG_INPUT.0, BG_INPUT.1, BG_INPUT.2, 255));

            let font_sz = 13.0 * s;
            let line_h = 19.0 * s;
            let text_max_w = (well.w - 36.0 * s).max(40.0);
            let visible = ((well.h - 20.0 * s) / line_h).floor().max(1.0) as usize;

            if item.logs.is_empty() {
                self.draw_text(
                    FontKind::MonoReg,
                    "(No log output yet for this stage)",
                    well.x + 18.0 * s,
                    well.y + 14.0 * s,
                    font_sz,
                    TEXT_MUTED,
                    text_max_w,
                );
            } else if app.log_wrap {
                // Build wrapped visual lines preserving each original line's semantic colour.
                let mut visual_lines: Vec<(String, (u8, u8, u8))> = Vec::new();
                for line in &item.logs {
                    let col = log_line_color(line);
                    let wrapped = self.wrap_text(FontKind::MonoReg, line, font_sz, text_max_w);
                    if wrapped.is_empty() {
                        visual_lines.push((String::new(), col));
                    } else {
                        for wline in wrapped {
                            visual_lines.push((wline, col));
                        }
                    }
                }
                let total = visual_lines.len();
                let max_scroll = total.saturating_sub(visible);
                let scroll_from_bottom = (item.scroll_offset as usize).min(max_scroll);
                let start = max_scroll.saturating_sub(scroll_from_bottom);
                let end = (start + visible).min(total);
                for (row, (text, col)) in visual_lines[start..end].iter().enumerate() {
                    self.draw_text_raw(
                        FontKind::MonoReg,
                        text,
                        well.x + 18.0 * s,
                        well.y + 12.0 * s + row as f32 * line_h,
                        font_sz,
                        *col,
                    );
                }
            } else {
                let total = item.logs.len();
                let max_scroll = total.saturating_sub(visible);
                let scroll_from_bottom = (item.scroll_offset as usize).min(max_scroll);
                let start = max_scroll.saturating_sub(scroll_from_bottom);
                let end = (start + visible).min(total);
                for (row, line) in item.logs[start..end].iter().enumerate() {
                    let col = log_line_color(line);
                    let shifted: String = line.chars().skip(app.log_scroll_x).collect();
                    self.draw_text(
                        FontKind::MonoReg,
                        &shifted,
                        well.x + 18.0 * s,
                        well.y + 12.0 * s + row as f32 * line_h,
                        font_sz,
                        col,
                        text_max_w,
                    );
                }
            }
        }
    }

    fn draw_report_well(&mut self, app: &App, well: RectF, s: f32) {
        let font_sz = 13.0 * s;
        let line_h = 19.0 * s;
        let text_max_w = (well.w - 36.0 * s).max(40.0);
        let visible = ((well.h - 20.0 * s) / line_h).floor().max(1.0) as usize;

        if app.report_lines.is_empty() {
            self.draw_text(
                FontKind::MonoReg,
                "(Report not generated yet)",
                well.x + 18.0 * s,
                well.y + 14.0 * s,
                font_sz,
                TEXT_MUTED,
                text_max_w,
            );
            return;
        }

        let mut visual_lines: Vec<(String, (u8, u8, u8))> = Vec::new();
        for line in &app.report_lines {
            let col = if line.starts_with("===") {
                ACCENT
            } else {
                log_line_color(line)
            };
            let wrapped = self.wrap_text(FontKind::MonoReg, line, font_sz, text_max_w);
            if wrapped.is_empty() {
                visual_lines.push((String::new(), col));
            } else {
                for wline in wrapped {
                    visual_lines.push((wline, col));
                }
            }
        }
        let total = visual_lines.len();
        let max_scroll = total.saturating_sub(visible);
        let start = (app.report_scroll as usize).min(max_scroll);
        let end = (start + visible).min(total);
        for (row, (text, col)) in visual_lines[start..end].iter().enumerate() {
            self.draw_text_raw(
                FontKind::MonoReg,
                text,
                well.x + 18.0 * s,
                well.y + 12.0 * s + row as f32 * line_h,
                font_sz,
                *col,
            );
        }
    }

    fn draw_sensors_well(&mut self, app: &App, well: RectF, s: f32) {
        let rows = sensor_rows(app);
        let font_sz = 13.5 * s;
        let row_h = 26.0 * s;
        let visible = ((well.h - 20.0 * s) / row_h).floor().max(1.0) as usize;

        if rows.is_empty() {
            self.draw_text(
                FontKind::MonoReg,
                "(Waiting for first telemetry sample...)",
                well.x + 18.0 * s,
                well.y + 14.0 * s,
                font_sz,
                TEXT_MUTED,
                well.w - 36.0 * s,
            );
            return;
        }

        let shown = self.sensor_scroll.layout(rows.len(), visible, None);
        let row_w = self.show_list(ListKind::Sensors, well, row_h, visible, rows.len(), s);
        let val_w = 230.0 * s;
        let lbl_w = (row_w - val_w - 44.0 * s).max(120.0);
        for (i, (label, value, col)) in rows[shown].iter().enumerate() {
            let y = well.y + 10.0 * s + i as f32 * row_h;
            self.draw_text(
                FontKind::MonoReg,
                label,
                well.x + 18.0 * s,
                y,
                font_sz,
                TEXT_SECONDARY,
                lbl_w,
            );
            self.draw_text(
                FontKind::SansBold,
                value,
                well.x + row_w - val_w - 18.0 * s,
                y,
                font_sz,
                *col,
                val_w,
            );
            self.fill_rect(
                RectF::new(
                    well.x + 14.0 * s,
                    y + row_h - 4.0 * s,
                    row_w - 28.0 * s,
                    1.0,
                ),
                DIVIDER,
            );
        }
    }

    /// Register the list on screen for scrolling and draw its scrollbar when rows are hidden.
    /// Returns the width that is left for the rows.
    fn show_list(
        &mut self,
        kind: ListKind,
        rect: RectF,
        row_h: f32,
        visible: usize,
        total: usize,
        s: f32,
    ) -> f32 {
        self.list_area = Some(ListArea {
            kind,
            rect,
            row_h,
            visible,
            total,
        });
        if total <= visible {
            return rect.w;
        }
        let first = self.list_scroll(kind).first;
        let bar_w = 6.0 * s;
        let bar_x = rect.x + rect.w - bar_w - 2.0 * s;
        let thumb_h = (rect.h * visible as f32 / total as f32).max(24.0 * s);
        let progress = first as f32 / (total - visible) as f32;
        let thumb_y = rect.y + (rect.h - thumb_h) * progress;
        self.fill_rounded_rect(
            RectF::new(bar_x, rect.y, bar_w, rect.h),
            bar_w * 0.5,
            (226, 232, 240, 16),
        );
        self.fill_rounded_rect(
            RectF::new(bar_x, thumb_y, bar_w, thumb_h),
            bar_w * 0.5,
            (ACCENT.0, ACCENT.1, ACCENT.2, 170),
        );
        rect.w - bar_w - 8.0 * s
    }

    fn list_scroll(&mut self, kind: ListKind) -> &mut ListScroll {
        match kind {
            ListKind::Isos => &mut self.iso_scroll,
            ListKind::Sensors => &mut self.sensor_scroll,
        }
    }

    /// Scroll the list on screen. Positive `rows` move towards the start, like `ScrollLogs`.
    /// Returns false when no list is on screen.
    fn scroll_list(&mut self, rows: i32) -> bool {
        let Some(area) = self.list_area else {
            return false;
        };
        let max_first = area.total.saturating_sub(area.visible);
        let scroll = self.list_scroll(area.kind);
        let distance = rows.unsigned_abs() as usize;
        scroll.first = if rows >= 0 {
            scroll.first.saturating_sub(distance)
        } else {
            scroll.first.saturating_add(distance).min(max_first)
        };
        true
    }

    fn draw_footer(&mut self, app: &App, rect: RectF, s: f32) {
        self.fill_rect(rect, (BG_HEADER.0, BG_HEADER.1, BG_HEADER.2, 255));
        self.fill_rect(RectF::new(0.0, rect.y, rect.w, 1.0), DIVIDER);

        let pad = 18.0 * s;
        let btn_h = 50.0 * s;
        let btn_y = rect.y + 8.0 * s;
        let rad = 5.0 * s;

        match app.mode {
            AppMode::Setup | AppMode::EditingValue | AppMode::PowerMenu => {
                let start_w = 228.0 * s;
                let iso_w = 148.0 * s;
                let power_w = 172.0 * s;
                let shell_w = 104.0 * s;
                self.draw_button(
                    RectF::new(rect.w - pad - start_w, btn_y, start_w, btn_h),
                    "Start Burn-In Run",
                    15.5 * s,
                    ACCENT_SOLID,
                    ACCENT_PRESS,
                    BG_APP,
                    None,
                    rad,
                    AppAction::StartRun,
                );
                self.draw_button(
                    RectF::new(
                        rect.w - pad - start_w - 10.0 * s - iso_w,
                        btn_y,
                        iso_w,
                        btn_h,
                    ),
                    "Boot ISOs",
                    15.0 * s,
                    BG_SURFACE_ALT,
                    BG_SURFACE_PRESS,
                    ACCENT,
                    Some((ACCENT.0, ACCENT.1, ACCENT.2, 95)),
                    rad,
                    AppAction::OpenBootIsos,
                );
                self.draw_button(
                    RectF::new(pad, btn_y, power_w, btn_h),
                    "Power & Reboot",
                    14.5 * s,
                    BG_SURFACE_ALT,
                    BG_SURFACE_PRESS,
                    WARN,
                    Some((WARN.0, WARN.1, WARN.2, 75)),
                    rad,
                    AppAction::OpenPowerMenu,
                );
                self.draw_button(
                    RectF::new(pad + power_w + 10.0 * s, btn_y, shell_w, btn_h),
                    "Shell",
                    14.5 * s,
                    BG_SURFACE_ALT,
                    BG_SURFACE_PRESS,
                    TEXT_SECONDARY,
                    Some((226, 232, 240, 30)),
                    rad,
                    AppAction::ExitToShell,
                );
            }
            AppMode::BootIsos => {
                let back_w = 178.0 * s;
                let power_w = 172.0 * s;
                let boot_w = 236.0 * s;
                self.draw_button(
                    RectF::new(pad, btn_y, back_w, btn_h),
                    "Back to Burn-In",
                    14.5 * s,
                    BG_SURFACE_ALT,
                    BG_SURFACE_PRESS,
                    TEXT_PRIMARY,
                    Some((226, 232, 240, 34)),
                    rad,
                    AppAction::CloseBootIsos,
                );
                self.draw_button(
                    RectF::new(pad + back_w + 10.0 * s, btn_y, power_w, btn_h),
                    "Power & Reboot",
                    14.5 * s,
                    BG_SURFACE_ALT,
                    BG_SURFACE_PRESS,
                    WARN,
                    Some((WARN.0, WARN.1, WARN.2, 75)),
                    rad,
                    AppAction::OpenPowerMenu,
                );
                let has_iso = !app.iso_entries.is_empty();
                self.draw_button(
                    RectF::new(rect.w - pad - boot_w, btn_y, boot_w, btn_h),
                    "Boot Selected ISO",
                    15.5 * s,
                    if has_iso { ACCENT_SOLID } else { CONTROL_OFF },
                    if has_iso { ACCENT_PRESS } else { CONTROL_OFF },
                    if has_iso { BG_APP } else { TEXT_MUTED },
                    None,
                    rad,
                    AppAction::BootSelectedIso,
                );
            }
            AppMode::Running => {
                let nav_w = 152.0 * s;
                self.draw_button(
                    RectF::new(pad, btn_y, nav_w, btn_h),
                    "Prev Stage",
                    14.5 * s,
                    BG_SURFACE_ALT,
                    BG_SURFACE_PRESS,
                    TEXT_PRIMARY,
                    Some((226, 232, 240, 30)),
                    rad,
                    AppAction::MoveSelection(-1),
                );
                self.draw_button(
                    RectF::new(pad + nav_w + 10.0 * s, btn_y, nav_w, btn_h),
                    "Next Stage",
                    14.5 * s,
                    BG_SURFACE_ALT,
                    BG_SURFACE_PRESS,
                    TEXT_PRIMARY,
                    Some((226, 232, 240, 30)),
                    rad,
                    AppAction::MoveSelection(1),
                );
                let hint_x = pad + nav_w * 2.0 + 24.0 * s;
                self.draw_text(
                    FontKind::SansReg,
                    "Tests running automatically. Tap any stage or drag log to inspect.",
                    hint_x,
                    rect.y + (rect.h - 13.5 * s) * 0.5,
                    13.5 * s,
                    TEXT_SECONDARY,
                    (rect.w - hint_x - pad).max(40.0),
                );
            }
            AppMode::FinalReport => {
                let actions = [
                    (
                        "New Run",
                        ACCENT_SOLID,
                        ACCENT_PRESS,
                        BG_APP,
                        None,
                        AppAction::NewRun,
                    ),
                    (
                        "Shut Down",
                        (60, 26, 30),
                        (88, 34, 40),
                        DANGER,
                        Some((DANGER.0, DANGER.1, DANGER.2, 95)),
                        AppAction::ExecutePower(PowerAction::ShutDown),
                    ),
                    (
                        "BIOS / UEFI",
                        BG_SURFACE_ALT,
                        BG_SURFACE_PRESS,
                        TEXT_PRIMARY,
                        Some((226, 232, 240, 30)),
                        AppAction::ExecutePower(PowerAction::RebootToBios),
                    ),
                    (
                        "Ventoy",
                        BG_SURFACE_ALT,
                        BG_SURFACE_PRESS,
                        TEXT_PRIMARY,
                        Some((226, 232, 240, 30)),
                        AppAction::ExecutePower(PowerAction::RebootToVentoy),
                    ),
                    (
                        "Reboot",
                        BG_SURFACE_ALT,
                        BG_SURFACE_PRESS,
                        TEXT_PRIMARY,
                        Some((226, 232, 240, 30)),
                        AppAction::ExecutePower(PowerAction::RebootNormally),
                    ),
                    (
                        "Shell",
                        BG_SURFACE_ALT,
                        BG_SURFACE_PRESS,
                        TEXT_SECONDARY,
                        Some((226, 232, 240, 30)),
                        AppAction::ExitToShell,
                    ),
                ];
                let gap = 8.0 * s;
                let bw = (rect.w - pad * 2.0 - gap * (actions.len() as f32 - 1.0))
                    / actions.len() as f32;
                for (i, (lbl, bg, bg_p, fg, border, act)) in actions.into_iter().enumerate() {
                    self.draw_button(
                        RectF::new(pad + i as f32 * (bw + gap), btn_y, bw, btn_h),
                        lbl,
                        14.0 * s,
                        bg,
                        bg_p,
                        fg,
                        border,
                        rad,
                        act,
                    );
                }
            }
        }
    }

    fn draw_keypad_modal(&mut self, app: &App, w: f32, h: f32, s: f32) {
        self.fill_rect(RectF::new(0.0, 0.0, w, h), (8, 10, 14, 190));

        let mw = (400.0 * s).min(w - 32.0);
        let mh = (490.0 * s).min(h - 32.0);
        let modal = RectF::new((w - mw) * 0.5, (h - mh) * 0.5, mw, mh);
        self.fill_rounded_rect(modal, 6.0 * s, (BG_MODAL.0, BG_MODAL.1, BG_MODAL.2, 255));
        self.stroke_rounded_rect(modal, 6.0 * s, 1.0, (226, 232, 240, 42));

        let pad = 18.0 * s;
        let (title, unit) = app
            .items
            .get(app.selected_index)
            .map(|i| (i.config.tool.display_name(), i.config.tool.unit_label()))
            .unwrap_or(("Stage", ""));
        self.draw_text(
            FontKind::SansBold,
            &format!("Edit {title}"),
            modal.x + pad,
            modal.y + pad,
            18.0 * s,
            TEXT_PRIMARY,
            modal.w - pad * 2.0,
        );

        let disp = RectF::new(
            modal.x + pad,
            modal.y + pad + 32.0 * s,
            modal.w - pad * 2.0,
            52.0 * s,
        );
        self.fill_rounded_rect(disp, 4.0 * s, (BG_INPUT.0, BG_INPUT.1, BG_INPUT.2, 255));
        self.stroke_rounded_rect(disp, 4.0 * s, 1.0, (ACCENT.0, ACCENT.1, ACCENT.2, 120));
        let shown = if app.edit_buffer.is_empty() {
            format!("0 {unit}")
        } else {
            format!("{}_ {unit}", app.edit_buffer)
        };
        self.draw_text_centered(FontKind::SansBold, &shown, disp, 21.0 * s, WARN);

        let grid_y = disp.y + disp.h + 12.0 * s;
        let footer_h = 48.0 * s;
        let grid_h = (modal.y + modal.h - pad - footer_h - 12.0 * s - grid_y).max(160.0);
        let gap = 6.0 * s;
        let kw = (modal.w - pad * 2.0 - gap * 2.0) / 3.0;
        let kh = (grid_h - gap * 3.0) / 4.0;

        let keys: [(&str, AppAction); 12] = [
            ("1", AppAction::EditAppendDigit('1')),
            ("2", AppAction::EditAppendDigit('2')),
            ("3", AppAction::EditAppendDigit('3')),
            ("4", AppAction::EditAppendDigit('4')),
            ("5", AppAction::EditAppendDigit('5')),
            ("6", AppAction::EditAppendDigit('6')),
            ("7", AppAction::EditAppendDigit('7')),
            ("8", AppAction::EditAppendDigit('8')),
            ("9", AppAction::EditAppendDigit('9')),
            ("Clear", AppAction::EditClear),
            ("0", AppAction::EditAppendDigit('0')),
            ("Del", AppAction::EditBackspace),
        ];

        for (idx, (lbl, act)) in keys.into_iter().enumerate() {
            let row = idx / 3;
            let col = idx % 3;
            let kr = RectF::new(
                modal.x + pad + col as f32 * (kw + gap),
                grid_y + row as f32 * (kh + gap),
                kw,
                kh,
            );
            let fg = if lbl == "Clear" || lbl == "Del" {
                WARN
            } else {
                TEXT_PRIMARY
            };
            self.draw_button(
                kr,
                lbl,
                19.0 * s,
                BG_SURFACE_ALT,
                BG_SURFACE_PRESS,
                fg,
                Some((226, 232, 240, 26)),
                4.0 * s,
                act,
            );
        }

        let fy = modal.y + modal.h - pad - footer_h;
        let fw = (modal.w - pad * 2.0 - gap) * 0.5;
        self.draw_button(
            RectF::new(modal.x + pad, fy, fw, footer_h),
            "Cancel",
            15.0 * s,
            BG_SURFACE_ALT,
            BG_SURFACE_PRESS,
            TEXT_SECONDARY,
            Some((226, 232, 240, 28)),
            4.0 * s,
            AppAction::EditCancel,
        );
        self.draw_button(
            RectF::new(modal.x + pad + fw + gap, fy, fw, footer_h),
            "Apply",
            15.0 * s,
            ACCENT_SOLID,
            ACCENT_PRESS,
            BG_APP,
            None,
            4.0 * s,
            AppAction::EditConfirm,
        );
    }

    fn draw_power_modal(&mut self, w: f32, h: f32, s: f32) {
        self.fill_rect(RectF::new(0.0, 0.0, w, h), (8, 10, 14, 190));

        let mw = (440.0 * s).min(w - 32.0);
        let mh = (430.0 * s).min(h - 32.0);
        let modal = RectF::new((w - mw) * 0.5, (h - mh) * 0.5, mw, mh);
        self.fill_rounded_rect(modal, 6.0 * s, (BG_MODAL.0, BG_MODAL.1, BG_MODAL.2, 255));
        self.stroke_rounded_rect(modal, 6.0 * s, 1.0, (226, 232, 240, 42));

        let pad = 20.0 * s;
        self.draw_text(
            FontKind::SansBold,
            "Power & Reboot",
            modal.x + pad,
            modal.y + pad,
            19.0 * s,
            TEXT_PRIMARY,
            modal.w - pad * 2.0,
        );
        self.fill_rect(
            RectF::new(modal.x, modal.y + pad + 32.0 * s, modal.w, 1.0),
            DIVIDER,
        );

        let items = [
            (
                "Shut Down",
                (60, 26, 30),
                (88, 34, 40),
                DANGER,
                AppAction::ExecutePower(PowerAction::ShutDown),
            ),
            (
                "Reboot to BIOS / UEFI",
                BG_MODAL,
                BG_SURFACE_PRESS,
                TEXT_PRIMARY,
                AppAction::ExecutePower(PowerAction::RebootToBios),
            ),
            (
                "Reboot to Ventoy",
                BG_MODAL,
                BG_SURFACE_PRESS,
                TEXT_PRIMARY,
                AppAction::ExecutePower(PowerAction::RebootToVentoy),
            ),
            (
                "Reboot Normally",
                BG_MODAL,
                BG_SURFACE_PRESS,
                TEXT_PRIMARY,
                AppAction::ExecutePower(PowerAction::RebootNormally),
            ),
            (
                "Exit to Shell (/bin/sh)",
                BG_MODAL,
                BG_SURFACE_PRESS,
                TEXT_SECONDARY,
                AppAction::ExitToShell,
            ),
            (
                "Cancel",
                BG_HEADER,
                BG_SURFACE_PRESS,
                ACCENT,
                AppAction::ClosePowerMenu,
            ),
        ];

        let list_y = modal.y + pad + 33.0 * s;
        let bh = ((modal.y + modal.h - list_y) / items.len() as f32).clamp(44.0 * s, 62.0 * s);

        for (i, (lbl, bg, bg_p, fg, act)) in items.into_iter().enumerate() {
            let rr = RectF::new(modal.x + 1.0, list_y + i as f32 * bh, modal.w - 2.0, bh);
            self.draw_button(rr, lbl, 15.5 * s, bg, bg_p, fg, None, 0.0, act);
            if i + 1 < 6 {
                self.fill_rect(RectF::new(rr.x, rr.y + rr.h - 1.0, rr.w, 1.0), DIVIDER);
            }
        }
    }

    fn draw_mouse_cursor(&mut self, x: f32, y: f32, s: f32) {
        let mut pb = PathBuilder::new();
        pb.move_to(x, y);
        pb.line_to(x, y + 18.0 * s);
        pb.line_to(x + 5.0 * s, y + 14.0 * s);
        pb.line_to(x + 13.0 * s, y + 13.0 * s);
        pb.close();
        if let Some(path) = pb.finish() {
            let mut fill = Paint::default();
            fill.set_color_rgba8(248, 250, 252, 255);
            fill.anti_alias = true;
            self.pixmap
                .fill_path(&path, &fill, FillRule::Winding, Transform::identity(), None);
            let mut stroke = Paint::default();
            stroke.set_color_rgba8(18, 20, 26, 255);
            stroke.anti_alias = true;
            self.pixmap.stroke_path(
                &path,
                &stroke,
                &Stroke {
                    width: 1.5,
                    ..Stroke::default()
                },
                Transform::identity(),
                None,
            );
        }
    }

    fn hit_test(&self, px: f32, py: f32) -> Option<(u32, AppAction)> {
        for target in self.hit_targets.iter().rev() {
            if target.rect.contains(px, py) {
                return Some((target.id, target.action.clone()));
            }
        }
        // Touch slop fallback: snap taps within 14px of a button/row edge (helps near recessed bezels).
        if self.modal_backdrop_action.is_none() {
            let slop = 14.0_f32;
            let mut best: Option<(f32, u32, AppAction)> = None;
            for target in self.hit_targets.iter().rev() {
                let r = target.rect;
                let dx = if px < r.x {
                    r.x - px
                } else if px > r.x + r.w {
                    px - (r.x + r.w)
                } else {
                    0.0
                };
                let dy = if py < r.y {
                    r.y - py
                } else if py > r.y + r.h {
                    py - (r.y + r.h)
                } else {
                    0.0
                };
                let dist = (dx * dx + dy * dy).sqrt();
                if dist <= slop && best.as_ref().is_none_or(|(b, _, _)| dist < *b) {
                    best = Some((dist, target.id, target.action.clone()));
                }
            }
            if let Some((_, id, act)) = best {
                return Some((id, act));
            }
        }
        None
    }

    pub fn render_busy_overlay(&mut self, app: &App, message: &str) {
        self.render(app, None);
        let w = self.pixmap.width() as f32;
        let h = self.pixmap.height() as f32;
        let s = self.scale();
        self.fill_rect(RectF::new(0.0, 0.0, w, h), (8, 10, 14, 200));
        let bw = (520.0 * s).min(w - 48.0);
        let bh = 104.0 * s;
        let box_rect = RectF::new((w - bw) * 0.5, (h - bh) * 0.5, bw, bh);
        self.fill_rounded_rect(box_rect, 6.0 * s, (BG_MODAL.0, BG_MODAL.1, BG_MODAL.2, 255));
        self.stroke_rounded_rect(box_rect, 6.0 * s, 1.5, (ACCENT.0, ACCENT.1, ACCENT.2, 180));
        self.draw_text_centered(
            FontKind::SansBold,
            message,
            box_rect,
            19.0 * s,
            TEXT_PRIMARY,
        );
    }

    pub fn save_png(&self, path: &Path) -> io::Result<()> {
        let file = File::create(path)?;
        let w = BufWriter::new(file);
        let mut encoder = png::Encoder::new(w, self.pixmap.width(), self.pixmap.height());
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| io::Error::other(e.to_string()))?;
        writer
            .write_image_data(self.pixmap.data())
            .map_err(|e| io::Error::other(e.to_string()))
    }
}

fn rounded_rect_path(rect: RectF, radius: f32) -> Option<tiny_skia::Path> {
    let r = radius.min(rect.w * 0.5).min(rect.h * 0.5).max(0.0);
    let x0 = rect.x;
    let y0 = rect.y;
    let x1 = rect.x + rect.w;
    let y1 = rect.y + rect.h;
    let mut pb = PathBuilder::new();
    if r <= 0.1 {
        pb.move_to(x0, y0);
        pb.line_to(x1, y0);
        pb.line_to(x1, y1);
        pb.line_to(x0, y1);
        pb.close();
    } else {
        let k = r * 0.552_284_8;
        pb.move_to(x0 + r, y0);
        pb.line_to(x1 - r, y0);
        pb.cubic_to(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r);
        pb.line_to(x1, y1 - r);
        pb.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
        pb.line_to(x0 + r, y1);
        pb.cubic_to(x0 + r - k, y1, x0, y1 - r + k, x0, y1 - r);
        pb.line_to(x0, y0 + r);
        pb.cubic_to(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0);
        pb.close();
    }
    pb.finish()
}

fn log_line_color(line: &str) -> (u8, u8, u8) {
    let lower = line.to_ascii_lowercase();
    if lower.contains("hardware error")
        || lower.contains("report error")
        || lower.contains("miscompare")
        || lower.contains("fatal")
        || lower.contains("status: fail")
        || lower.contains("error:")
        || lower.contains("mce")
    {
        if lower.contains("0 miscompares") || lower.contains("0 hardware incidents") {
            SUCCESS
        } else {
            DANGER
        }
    } else if lower.contains("warn") {
        WARN
    } else if lower.contains("status: pass")
        || lower.contains("0 miscompares")
        || lower.contains("0 hardware incidents")
        || lower.contains("0 error(s)")
    {
        SUCCESS
    } else if lower.contains("log:")
        || lower.contains("stats:")
        || lower.contains("seconds remaining")
    {
        (168, 202, 232)
    } else {
        TEXT_PRIMARY
    }
}

/// Label and value of the CPU tile. A temperature from another part is named in the label.
fn cpu_tile(app: &App) -> (String, String) {
    let t = &app.telemetry;
    let fallback = t
        .fallback_temp
        .as_ref()
        .filter(|_| app.max_temp_c.is_none());
    let temp_c = app.max_temp_c.or(fallback.map(|f| f.temp_c));
    let value = match (t.cpu_usage_pct, temp_c) {
        (Some(pct), Some(c)) => format!("{pct}% · {c} C"),
        (Some(pct), None) => format!("{pct}%"),
        (None, Some(c)) => format!("{c} C"),
        (None, None) => "N/A".to_string(),
    };
    let label = match (fallback, t.cpu_freq_mhz, t.cpu_power_w) {
        (Some(f), _, _) => format!("CPU LOAD · {} TEMP", f.part_name()),
        (None, Some(mhz), Some(w)) => format!("CPU ({mhz} MHz · {w}W)"),
        (None, Some(mhz), None) => format!("CPU ({mhz} MHz)"),
        (None, None, Some(w)) => format!("CPU ({w}W)"),
        (None, None, None) => "CPU USAGE / TEMP".to_string(),
    };
    (label, value)
}

/// Rows of the sensors view: label, value and value colour.
fn sensor_rows(app: &App) -> Vec<(String, String, (u8, u8, u8))> {
    let t = &app.telemetry;
    let mut rows = Vec::new();
    if let Some(pct) = t.cpu_usage_pct {
        let mut detail = format!("{pct}%");
        if let Some(mhz) = t.cpu_freq_mhz {
            detail.push_str(&format!(" · {mhz} MHz"));
        }
        if let Some(w) = t.cpu_power_w {
            detail.push_str(&format!(" · {w} W"));
        }
        rows.push(("CPU Load & Power".to_string(), detail, ACCENT));
    }
    if t.ram_total_mb > 0 {
        rows.push((
            "Memory Usage".to_string(),
            format!(
                "{:.2} / {:.2} GiB ({}%)",
                t.ram_used_mb as f64 / 1024.0,
                t.ram_total_mb as f64 / 1024.0,
                t.ram_usage_pct
            ),
            ACCENT,
        ));
    }
    for sens in &t.temps {
        let col = if sens.temp_c >= 90 {
            DANGER
        } else if sens.temp_c >= 75 {
            WARN
        } else {
            SUCCESS
        };
        rows.push((
            format!("Temp · {} / {}", sens.device, sens.label),
            format!("{} C", sens.temp_c),
            col,
        ));
    }
    for fan in &t.fans {
        let (value, col) = if fan.rpm == 0 {
            ("0 RPM (stopped)".to_string(), WARN)
        } else {
            (format!("{} RPM", fan.rpm), TEXT_PRIMARY)
        };
        rows.push((format!("Fan · {} / {}", fan.device, fan.label), value, col));
    }
    for disk in &t.disks {
        rows.push((
            format!("Disk I/O · {}", disk.device),
            format!("R {} KB/s · W {} KB/s", disk.read_kbps, disk.write_kbps),
            TEXT_SECONDARY,
        ));
    }
    rows
}

fn format_stage_value(tool: TestTool, value: u64) -> String {
    match tool {
        TestTool::MemTest86Plus => {
            if value == 1 {
                "1 pass".to_string()
            } else {
                format!("{value} passes")
            }
        }
        _ => {
            if value >= 3600 && value.is_multiple_of(3600) {
                format!("{}h", value / 3600)
            } else if value >= 60 && value.is_multiple_of(60) {
                format!("{}m", value / 60)
            } else {
                format!("{value}s")
            }
        }
    }
}

/// Redraw rate for streaming log lines and telemetry. Rendering takes CPU time from the tests.
const STREAM_REDRAW_INTERVAL: Duration = Duration::from_millis(200);

/// Decides when a frame is due: at once for input and stage changes, rate-limited for streams.
struct RedrawGate {
    urgent: bool,
    streaming: bool,
    last_draw: Option<Instant>,
}

impl RedrawGate {
    fn new() -> Self {
        Self {
            urgent: true,
            streaming: false,
            last_draw: None,
        }
    }

    fn note_runner_event(&mut self, ev: &RunnerEvent) {
        if matches!(ev, RunnerEvent::LogLine { .. } | RunnerEvent::Telemetry(_)) {
            self.streaming = true;
        } else {
            self.urgent = true;
        }
    }

    /// Returns true when a frame is due, and then starts the next interval.
    fn take_due(&mut self, now: Instant) -> bool {
        let interval_over = self
            .last_draw
            .is_none_or(|last| now.duration_since(last) >= STREAM_REDRAW_INTERVAL);
        let due = self.urgent || (self.streaming && interval_over);
        if due {
            self.urgent = false;
            self.streaming = false;
            self.last_draw = Some(now);
        }
        due
    }
}

struct Press {
    id: u32,
    x: f32,
    y: f32,
    action: AppAction,
    /// The press started on a list that can scroll, so vertical movement becomes a drag.
    on_scroll_list: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Drag {
    None,
    Logs,
    List,
}

/// Turns pointer, wheel and key events into app actions and list scrolling.
struct GuiInput {
    press: Option<Press>,
    drag: Drag,
    last_x: f32,
    last_y: f32,
    accum_x: f32,
    accum_y: f32,
}

impl GuiInput {
    fn new() -> Self {
        Self {
            press: None,
            drag: Drag::None,
            last_x: 0.0,
            last_y: 0.0,
            accum_x: 0.0,
            accum_y: 0.0,
        }
    }

    fn start_drag(&mut self, drag: Drag, x: f32, y: f32) {
        self.press = None;
        self.drag = drag;
        self.last_x = x;
        self.last_y = y;
        self.accum_x = 0.0;
        self.accum_y = 0.0;
    }

    /// Handle one event. Returns the app command and whether the screen changed.
    fn handle(
        &mut self,
        ev: InputEvent,
        renderer: &mut GuiRenderer,
        app: &mut App,
    ) -> (AppCommand, bool) {
        let to_px = |x: f32, y: f32| (x * renderer.width() as f32, y * renderer.height() as f32);
        match ev {
            InputEvent::Key(key) => {
                let page = renderer
                    .list_area
                    .map_or(1, |l| l.visible.max(2) as i32 - 1);
                let scrolled = match key.code {
                    KeyCode::PageUp => renderer.scroll_list(page),
                    KeyCode::PageDown => renderer.scroll_list(-page),
                    _ => false,
                };
                if scrolled {
                    (AppCommand::None, true)
                } else {
                    (app.handle_key(key), true)
                }
            }
            InputEvent::ScrollWheel(delta) => {
                if renderer.scroll_list(delta * 2) {
                    (AppCommand::None, true)
                } else {
                    let action = AppAction::ScrollLogs((delta * 4) as i16);
                    (app.handle_action(action), true)
                }
            }
            InputEvent::PointerDown { x, y, .. } => {
                let (px, py) = to_px(x, y);
                let list = renderer.list_area.filter(|l| l.rect.contains(px, py));
                self.drag = Drag::None;
                if let Some((id, action)) = renderer.hit_test(px, py) {
                    renderer.pressed_id = Some(id);
                    self.press = Some(Press {
                        id,
                        x: px,
                        y: py,
                        action,
                        on_scroll_list: list.is_some_and(|l| l.total > l.visible),
                    });
                    (AppCommand::None, true)
                } else if renderer.log_area.is_some_and(|r| r.contains(px, py)) {
                    self.start_drag(Drag::Logs, px, py);
                    (AppCommand::None, false)
                } else if list.is_some() {
                    self.start_drag(Drag::List, px, py);
                    (AppCommand::None, false)
                } else if let Some(backdrop_act) = renderer.modal_backdrop_action.clone() {
                    self.press = None;
                    app.handle_action(backdrop_act);
                    (AppCommand::None, true)
                } else {
                    self.press = None;
                    (AppCommand::None, false)
                }
            }
            InputEvent::PointerMove { x, y, is_mouse } => {
                let (px, py) = to_px(x, y);
                let drag_origin = self.press.as_ref().and_then(|p| {
                    let far = (py - p.y).abs() >= renderer.scale() * LIST_DRAG_THRESHOLD;
                    (p.on_scroll_list && far).then_some((p.x, p.y))
                });
                let mut changed = is_mouse;
                if let Some((ox, oy)) = drag_origin {
                    renderer.pressed_id = None;
                    self.start_drag(Drag::List, ox, oy);
                    changed = true;
                }
                if self.drag != Drag::None {
                    self.accum_x += px - self.last_x;
                    self.accum_y += py - self.last_y;
                    self.last_x = px;
                    self.last_y = py;
                    changed |= self.apply_drag(renderer, app);
                }
                (AppCommand::None, changed)
            }
            InputEvent::PointerUp { x, y, .. } => {
                let (px, py) = to_px(x, y);
                renderer.pressed_id = None;
                self.drag = Drag::None;
                let Some(press) = self.press.take() else {
                    return (AppCommand::None, true);
                };
                let moved = ((px - press.x).powi(2) + (py - press.y).powi(2)).sqrt();
                let same_target = renderer
                    .hit_test(px, py)
                    .is_some_and(|(up_id, _)| up_id == press.id);
                // Fire if still on target OR if touch lift jitter stayed within 48px.
                if same_target || moved <= 48.0 {
                    (dispatch_action(press.action, renderer, app), true)
                } else {
                    (AppCommand::None, true)
                }
            }
        }
    }

    fn apply_drag(&mut self, renderer: &mut GuiRenderer, app: &mut App) -> bool {
        let mut changed = false;
        if self.drag == Drag::List {
            let step = renderer.list_area.map_or(18.0, |l| l.row_h.max(1.0));
            let rows = (self.accum_y / step) as i32;
            if rows != 0 {
                self.accum_y -= rows as f32 * step;
                changed = renderer.scroll_list(rows);
            }
            return changed;
        }

        let step_y = 18.0;
        let step_x = 12.0;
        if self.accum_y.abs() >= step_y {
            let lines = (self.accum_y / step_y) as i16;
            self.accum_y -= lines as f32 * step_y;
            app.handle_action(AppAction::ScrollLogs(lines));
            changed = true;
        }
        if !app.log_wrap && self.accum_x.abs() >= step_x {
            // Dragging finger left (dx < 0) scrolls right into the line.
            let cols = (-self.accum_x / step_x) as i16 * 2;
            self.accum_x += (cols as f32 / 2.0) * step_x;
            app.handle_action(AppAction::ScrollLogsX(cols));
            changed = true;
        }
        changed
    }
}

/// Run a button action. While a list is on screen, the log scroll buttons scroll that list.
fn dispatch_action(action: AppAction, renderer: &mut GuiRenderer, app: &mut App) -> AppCommand {
    let scrolled = match action {
        AppAction::ScrollLogs(rows) => renderer.scroll_list(i32::from(rows)),
        AppAction::ScrollLogsToBottom => renderer.scroll_list(i32::MAX),
        _ => false,
    };
    if scrolled {
        AppCommand::None
    } else {
        app.handle_action(action)
    }
}

pub fn run_framebuffer_gui(
    app: &mut App,
    should_auto_resume: bool,
    rotation: DisplayRotation,
) -> io::Result<Option<PowerAction>> {
    let mut fb = Framebuffer::open("/dev/fb0", rotation)?;
    let (lw, lh) = fb.logical_size();
    let mut renderer = GuiRenderer::new(lw, lh);
    let mut evdev = EvdevReader::new(rotation, true, lw, lh);

    let (tx, rx) = mpsc::channel::<RunnerEvent>();
    if should_auto_resume {
        let req = app.build_run_request();
        let tx_clone = tx.clone();
        thread::spawn(move || {
            run_linux_suite(req, Some(tx_clone));
        });
    }

    let mut redraw = RedrawGate::new();
    let mut last_tick = Instant::now();
    let mut input = GuiInput::new();
    let mut pending_power: Option<PowerAction> = None;

    loop {
        while let Ok(ev) = rx.try_recv() {
            redraw.note_runner_event(&ev);
            app.apply_runner_event(ev);
        }

        if app.mode == AppMode::Running && last_tick.elapsed() >= Duration::from_secs(1) {
            redraw.urgent = true;
            last_tick = Instant::now();
        }

        if redraw.take_due(Instant::now()) {
            renderer.render(app, evdev.mouse_cursor());
            fb.present_rgba(renderer.data());
        }

        let events = evdev.poll();
        if events.is_empty() {
            thread::sleep(Duration::from_millis(16));
            continue;
        }

        let mut exit_loop = false;
        for ev in events {
            let (cmd, changed) = input.handle(ev, &mut renderer, app);
            redraw.urgent |= changed;

            match cmd {
                AppCommand::None => {}
                AppCommand::StartLinuxSuite => {
                    renderer.render(app, evdev.mouse_cursor());
                    fb.present_rgba(renderer.data());
                    let req = app.build_run_request();
                    let tx_clone = tx.clone();
                    thread::spawn(move || {
                        run_linux_suite(req, Some(tx_clone));
                    });
                    redraw.urgent = true;
                }
                AppCommand::ExecutePower(action) => {
                    let msg = match action {
                        PowerAction::RebootToMemtest => "Arming MemTest86+ and rebooting...",
                        PowerAction::RebootToVentoy => "Arming Ventoy ISO boot and rebooting...",
                        PowerAction::RebootToBios => "Rebooting into BIOS / UEFI...",
                        PowerAction::RebootNormally => "Rebooting system...",
                        PowerAction::ShutDown => "Syncing BURNLOG and shutting down...",
                    };
                    renderer.render_busy_overlay(app, msg);
                    fb.present_rgba(renderer.data());
                    pending_power = Some(action);
                    exit_loop = true;
                    break;
                }
                AppCommand::ExitToShell => {
                    exit_loop = true;
                    break;
                }
            }
        }

        if exit_loop {
            break;
        }
    }

    Ok(pending_power)
}

/// Render sample PNG screenshots of every GUI state for offline visual verification.
pub fn render_demo_screenshots(out_dir: &Path, width: u32, height: u32) -> io::Result<()> {
    use crate::config::BurnstickConfig;
    use crate::hardware::{ComponentInventory, FanReading, HardwareInfo, TempSensorReading};
    use crate::iso_boot::BootImageEntry;
    use crate::runner::RunSummary;

    std::fs::create_dir_all(out_dir)?;
    let hw = HardwareInfo {
        machine_hash: "a7c9e241b08f".to_string(),
        cpu_model: "AMD Ryzen 9 9950X 16-Core".to_string(),
        cpu_cores: 16,
        ram_total_mb: 65536,
        board_name: "ROG STRIX X670E-E".to_string(),
        ..HardwareInfo::default()
    };
    let cfg = BurnstickConfig::default();
    let mut app = App::new(hw, &cfg, out_dir.to_path_buf(), out_dir.join("efivars"));
    let mut renderer = GuiRenderer::new(width, height);

    renderer.render(&app, None);
    renderer.save_png(&out_dir.join("01-setup.png"))?;

    app.handle_action(AppAction::SelectStage(1));
    app.handle_action(AppAction::StartEditSelected);
    renderer.render(&app, None);
    renderer.save_png(&out_dir.join("02-keypad.png"))?;
    app.handle_action(AppAction::EditCancel);

    app.handle_action(AppAction::OpenPowerMenu);
    renderer.render(&app, None);
    renderer.save_png(&out_dir.join("03-power-menu.png"))?;
    app.handle_action(AppAction::ClosePowerMenu);

    app.mode = AppMode::Running;
    app.items[0].status = ToolStatus::Pass;
    app.items[0].detail = "4 passes, 0 errors".to_string();
    app.items[1].status = ToolStatus::Running;
    app.items[1].detail = "30m stressapptest".to_string();
    app.selected_index = 1;
    app.max_temp_c = Some(74);
    app.stage_started_at = Some(Instant::now() - Duration::from_secs(412));
    app.stage_target_secs = 1800;
    app.status_message = "Running stressapptest...".to_string();
    for line in [
        "Log: Commandline - stressapptest -s 1800 -M 58982 -W",
        "Stats: Starting SAT, 58982M, 1800 seconds",
        "Log: 32 nodes, 32 cpus, 58982MB RAM allocated",
        "Stats: Memory Copy: 48210.45 MB/s (0 miscompares)",
        "Stats: File Copy: 0.00 MB/s | Invert Copy: 44102.18 MB/s",
        "Stats: Found 0 hardware incidents so far (EDAC CE=0, UE=0)",
    ] {
        app.items[1].push_log(line.to_string());
    }
    renderer.render(&app, None);
    renderer.save_png(&out_dir.join("04-running.png"))?;

    for item in &mut app.items {
        item.status = ToolStatus::Pass;
        item.detail = "0 errors".to_string();
    }
    app.apply_runner_event(RunnerEvent::RunFinished {
        summary: Box::new(RunSummary {
            run_id: "20261215T120000Z".to_string(),
            machine_hash: "a7c9e241b08f".to_string(),
            status: "PASS".to_string(),
            profile: "standard".to_string(),
            after_memtest: true,
            stages: vec![],
            failed_cores: vec![],
            edac_ce_count: 0,
            edac_ue_count: 0,
            mce_errors: 0,
            kernel_hw_errors: 0,
            memtest86plus: None,
            components: ComponentInventory::default(),
        }),
        fault_domain: "NONE (Hardware Healthy)".to_string(),
        run_dir_rel: "machines/a7c9e241b08f/runs/20261215T120000Z".to_string(),
    });
    renderer.render(&app, None);
    renderer.save_png(&out_dir.join("05-final-report.png"))?;

    app.telemetry.cpu_usage_pct = Some(99);
    app.telemetry.fans = vec![FanReading {
        device: "nct6775".to_string(),
        label: "fan1".to_string(),
        rpm: 0,
    }];
    app.telemetry.temps = (1..=30)
        .map(|i| TempSensorReading {
            device: "nvme".to_string(),
            label: format!("Sensor {i}"),
            temp_c: 40 + i,
        })
        .collect();
    app.telemetry.fallback_temp = app.telemetry.temps.last().cloned();
    app.max_temp_c = None;
    app.show_sensors = true;
    renderer.render(&app, None);
    renderer.scroll_list(-30);
    renderer.render(&app, None);
    renderer.save_png(&out_dir.join("06-sensors.png"))?;

    app.mode = AppMode::BootIsos;
    app.iso_entries = (1..=30)
        .map(|i| BootImageEntry {
            name: format!("image-{i:02}.iso"),
            rel_path: format!("/isos/image-{i:02}.iso"),
            size_bytes: 3 << 30,
        })
        .collect();
    app.selected_iso = 12;
    app.status_message = "Found 30 bootable image(s).".to_string();
    renderer.render(&app, None);
    renderer.save_png(&out_dir.join("07-boot-isos.png"))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BurnstickConfig;
    use crate::hardware::{FanReading, HardwareInfo, TempSensorReading};
    use crate::iso_boot::BootImageEntry;

    fn app_in(mode: AppMode) -> App {
        let dir = std::env::temp_dir();
        let cfg = BurnstickConfig::default();
        let mut app = App::new(HardwareInfo::default(), &cfg, dir.clone(), dir);
        app.mode = mode;
        app
    }

    fn app_with_isos(count: usize) -> App {
        let mut app = app_in(AppMode::BootIsos);
        app.iso_entries = (0..count)
            .map(|i| BootImageEntry {
                name: format!("image-{i:02}.iso"),
                rel_path: format!("/image-{i:02}.iso"),
                size_bytes: 1 << 30,
            })
            .collect();
        app
    }

    fn temp(device: &str, temp_c: i32) -> TempSensorReading {
        TempSensorReading {
            device: device.to_string(),
            label: "temp1".to_string(),
            temp_c,
        }
    }

    /// Rows of the ISO list on screen: ISO index and centre point.
    fn visible_isos(r: &GuiRenderer) -> Vec<(usize, f32, f32)> {
        r.hit_targets
            .iter()
            .filter_map(|t| match t.action {
                AppAction::SelectIso(idx) => {
                    Some((idx, t.rect.x + t.rect.w * 0.5, t.rect.y + t.rect.h * 0.5))
                }
                _ => None,
            })
            .collect()
    }

    /// Press at the first point, move through the others and release at the last one.
    fn touch(r: &mut GuiRenderer, app: &mut App, points: &[(f32, f32)]) {
        let mut input = GuiInput::new();
        let norm = |p: (f32, f32)| (p.0 / r.width() as f32, p.1 / r.height() as f32);
        let points: Vec<(f32, f32)> = points.iter().map(|&p| norm(p)).collect();
        let is_mouse = false;
        let (x, y) = points[0];
        input.handle(InputEvent::PointerDown { x, y, is_mouse }, r, app);
        for &(x, y) in &points[1..] {
            input.handle(InputEvent::PointerMove { x, y, is_mouse }, r, app);
        }
        let (x, y) = points[points.len() - 1];
        input.handle(InputEvent::PointerUp { x, y, is_mouse }, r, app);
        r.render(app, None);
    }

    #[test]
    fn dragging_reaches_every_iso_and_does_not_select() {
        let mut app = app_with_isos(30);
        let mut r = GuiRenderer::new(640, 400);
        r.render(&app, None);
        let rows = visible_isos(&r);
        assert!(rows.len() < 30);
        let (top, bottom) = (rows[0], rows[rows.len() - 1]);

        for _ in 0..10 {
            let mid = (bottom.1, (top.2 + bottom.2) * 0.5);
            touch(
                &mut r,
                &mut app,
                &[(bottom.1, bottom.2), mid, (top.1, top.2)],
            );
        }
        assert_eq!(app.selected_iso, 0, "a drag must not select a row");
        let last = *visible_isos(&r).last().unwrap();
        assert_eq!(last.0, 29);

        touch(&mut r, &mut app, &[(last.1, last.2)]);
        assert_eq!(app.selected_iso, 29);
    }

    #[test]
    fn tapping_the_first_visible_iso_selects_it_and_keeps_the_scroll() {
        let mut app = app_with_isos(30);
        app.selected_iso = 29;
        let mut r = GuiRenderer::new(640, 400);
        r.render(&app, None);
        let first = visible_isos(&r)[0];
        assert!(first.0 > 0);
        // Finger jitter below the drag threshold is still a tap.
        touch(
            &mut r,
            &mut app,
            &[(first.1, first.2), (first.1, first.2 + 6.0)],
        );
        assert_eq!(app.selected_iso, first.0);
        assert_eq!(visible_isos(&r)[0].0, first.0);
    }

    #[test]
    fn selection_scrolls_into_view_only_when_it_changes() {
        let mut scroll = ListScroll::default();
        assert_eq!(scroll.layout(30, 8, Some(0)), 0..8);
        assert_eq!(scroll.layout(30, 8, Some(8)), 1..9);
        scroll.first = 20;
        assert_eq!(scroll.layout(30, 8, Some(8)), 20..28);
        assert_eq!(scroll.layout(30, 8, Some(7)), 7..15);
        assert_eq!(scroll.layout(3, 8, Some(2)), 0..3);
        assert_eq!(scroll.layout(0, 8, None), 0..0);
    }

    #[test]
    fn long_sensor_list_scrolls_by_drag_button_and_key() {
        let mut app = app_in(AppMode::Running);
        app.show_sensors = true;
        app.telemetry.temps = (0..60).map(|i| temp("jc42", 30 + i % 20)).collect();
        let mut r = GuiRenderer::new(640, 400);
        r.render(&app, None);
        let area = r.list_area.expect("the sensor list is scrollable");
        assert!(area.total == 60 && area.visible < 60);

        let x = area.rect.x + 40.0;
        let y = area.rect.y + area.rect.h - 10.0;
        touch(&mut r, &mut app, &[(x, y), (x, y - area.row_h * 3.0 - 1.0)]);
        assert_eq!(r.sensor_scroll.first, 3);

        dispatch_action(AppAction::ScrollLogs(-8), &mut r, &mut app);
        assert_eq!(r.sensor_scroll.first, 11);
        assert_eq!(app.items[app.selected_index].scroll_offset, 0);

        for _ in 0..20 {
            let key = InputEvent::Key(KeyCode::PageDown.into());
            GuiInput::new().handle(key, &mut r, &mut app);
        }
        assert_eq!(r.sensor_scroll.first, 60 - area.visible);
        dispatch_action(AppAction::ScrollLogsToBottom, &mut r, &mut app);
        assert_eq!(r.sensor_scroll.first, 0);

        // Back in the log view, the same actions scroll the log.
        app.show_sensors = false;
        r.render(&app, None);
        dispatch_action(AppAction::ScrollLogs(5), &mut r, &mut app);
        assert_eq!(app.items[app.selected_index].scroll_offset, 5);
    }

    #[test]
    fn fallback_temperature_and_stopped_fan_are_labelled() {
        let mut app = app_in(AppMode::Running);
        app.telemetry.cpu_usage_pct = Some(99);
        app.telemetry.cpu_freq_mhz = Some(4500);
        app.telemetry.fallback_temp = Some(temp("nvme", 48));
        let (label, value) = cpu_tile(&app);
        assert_eq!(label, "CPU LOAD · NVMe TEMP");
        assert_eq!(value, "99% · 48 C");

        app.max_temp_c = Some(70);
        app.telemetry.fallback_temp = None;
        let (label, value) = cpu_tile(&app);
        assert_eq!(label, "CPU (4500 MHz)");
        assert_eq!(value, "99% · 70 C");

        app.telemetry.fans = vec![FanReading {
            device: "nct6775".to_string(),
            label: "fan1".to_string(),
            rpm: 0,
        }];
        let fan = sensor_rows(&app).pop().unwrap();
        assert_eq!(fan.1, "0 RPM (stopped)");
        assert_eq!(fan.2, WARN);
    }

    #[test]
    fn streaming_logs_redraw_five_times_a_second_and_input_at_once() {
        let line = RunnerEvent::LogLine {
            tool: TestTool::MemTest86Plus,
            line: "Stats: ok".to_string(),
        };
        let start = Instant::now();
        let mut gate = RedrawGate::new();
        assert!(gate.take_due(start));
        // 100 log lines in one second.
        let frames = (1..=100)
            .filter(|i| {
                gate.note_runner_event(&line);
                gate.take_due(start + Duration::from_millis(i * 10))
            })
            .count();
        assert_eq!(frames, 5);

        let now = start + Duration::from_millis(1001);
        gate.note_runner_event(&line);
        assert!(!gate.take_due(now));
        gate.urgent = true;
        assert!(gate.take_due(now));
        assert!(!gate.take_due(now + Duration::from_secs(5)));
    }
}
