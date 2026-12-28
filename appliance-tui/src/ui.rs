use crate::app::{App, AppAction, AppMode, ToolStatus};
use crate::uefi::PowerAction;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;

pub struct TuiHitTarget {
    pub rect: Rect,
    pub action: AppAction,
}

#[derive(Default)]
pub struct TuiHitMap {
    pub targets: Vec<TuiHitTarget>,
    pub log_area: Option<Rect>,
    pub modal_backdrop: Option<AppAction>,
}

impl TuiHitMap {
    fn push(&mut self, rect: Rect, action: AppAction) {
        if rect.width > 0 && rect.height > 0 {
            self.targets.push(TuiHitTarget { rect, action });
        }
    }

    pub fn hit_test(&self, col: u16, row: u16) -> Option<AppAction> {
        for target in self.targets.iter().rev() {
            if col >= target.rect.x
                && col < target.rect.x.saturating_add(target.rect.width)
                && row >= target.rect.y
                && row < target.rect.y.saturating_add(target.rect.height)
            {
                return Some(target.action.clone());
            }
        }
        None
    }

    pub fn in_log_area(&self, col: u16, row: u16) -> bool {
        let Some(r) = self.log_area else {
            return false;
        };
        col >= r.x
            && col < r.x.saturating_add(r.width)
            && row >= r.y
            && row < r.y.saturating_add(r.height)
    }
}

pub fn draw(frame: &mut Frame, app: &App) -> TuiHitMap {
    let mut hits = TuiHitMap::default();
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(10),
            Constraint::Length(3),
        ])
        .split(frame.area());

    draw_top_bar(frame, app, root[0]);
    draw_main_panes(frame, app, root[1], &mut hits);
    draw_bottom_bar(frame, app, root[2], &mut hits);

    if app.mode == AppMode::PowerMenu {
        hits.targets.clear();
        hits.modal_backdrop = Some(AppAction::ClosePowerMenu);
        draw_power_menu_popup(frame, frame.area(), &mut hits);
    }

    hits
}

fn draw_top_bar(frame: &mut Frame, app: &App, area: Rect) {
    let mode_label = match app.mode {
        AppMode::Setup | AppMode::EditingValue => "SETUP",
        AppMode::BootIsos => "BOOT ISOS",
        AppMode::PowerMenu => "POWER MENU",
        AppMode::Running => "RUNNING",
        AppMode::FinalReport => match app.overall_status.as_deref() {
            Some("PASS") => "REPORT: PASS",
            Some("FAIL") => "REPORT: FAIL",
            _ => "FINAL REPORT",
        },
    };
    let mode_color = match app.mode {
        AppMode::FinalReport => match app.overall_status.as_deref() {
            Some("PASS") => Color::Green,
            Some("FAIL") => Color::Red,
            _ => Color::Yellow,
        },
        AppMode::Running => Color::Yellow,
        _ => Color::Cyan,
    };

    let line = Line::from(vec![
        Span::styled(
            " BURNSTICK ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  ID: "),
        Span::styled(
            &app.hw.machine_hash,
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  |  "),
        Span::raw(app.hw.summary_line()),
        Span::raw("  |  Profile: "),
        Span::styled(
            &app.profile_name,
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(
            format!("[{mode_label}]"),
            Style::default().fg(mode_color).add_modifier(Modifier::BOLD),
        ),
    ]);

    let bar = Paragraph::new(line)
        .block(Block::default().borders(Borders::ALL))
        .wrap(Wrap { trim: true });
    frame.render_widget(bar, area);
}

fn draw_main_panes(frame: &mut Frame, app: &App, area: Rect, hits: &mut TuiHitMap) {
    if app.mode == AppMode::BootIsos {
        draw_boot_isos_tui(frame, app, area, hits);
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(34), Constraint::Percentage(66)])
        .split(area);

    draw_sidebar(frame, app, chunks[0], hits);
    draw_right_pane(frame, app, chunks[1], hits);
}

fn draw_boot_isos_tui(frame: &mut Frame, app: &App, area: Rect, hits: &mut TuiHitMap) {
    let items: Vec<ListItem> = if app.iso_entries.is_empty() {
        vec![ListItem::new(Line::from(Span::styled(
            "No bootable ISO/IMG/WIM/EFI files found on the Ventoy partition.",
            Style::default().fg(Color::DarkGray),
        )))]
    } else {
        app.iso_entries
            .iter()
            .map(|e| {
                ListItem::new(Line::from(vec![
                    Span::raw(e.rel_path.as_str()),
                    Span::styled(
                        format!("  ({})", e.size_label()),
                        Style::default().fg(Color::DarkGray),
                    ),
                ]))
            })
            .collect()
    };

    let mut state = ListState::default();
    if !app.iso_entries.is_empty() {
        state.select(Some(app.selected_iso));
    }

    let list = List::new(items)
        .block(
            Block::default()
                .title(" Bootable ISOs on Ventoy (Tap) ")
                .borders(Borders::ALL),
        )
        .highlight_style(
            Style::default()
                .bg(Color::Blue)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("> ");
    frame.render_stateful_widget(list, area, &mut state);

    let inner_x = area.x.saturating_add(1);
    let inner_y = area.y.saturating_add(1);
    let inner_w = area.width.saturating_sub(2);
    let inner_h = area.height.saturating_sub(2);
    // The list scrolls to keep the selection visible, so row 0 shows the item at the offset.
    let visible = (state.offset()..app.iso_entries.len()).take(usize::from(inner_h));
    for (row, idx) in visible.enumerate() {
        let row_y = inner_y.saturating_add(row as u16);
        hits.push(
            Rect::new(inner_x, row_y, inner_w, 1),
            AppAction::SelectIso(idx),
        );
    }
}

fn draw_sidebar(frame: &mut Frame, app: &App, area: Rect, hits: &mut TuiHitMap) {
    let is_setup = matches!(
        app.mode,
        AppMode::Setup | AppMode::EditingValue | AppMode::PowerMenu
    );
    let items: Vec<ListItem> = app
        .items
        .iter()
        .map(|item| {
            let prefix = if is_setup {
                let check = if item.config.enabled { "[x]" } else { "[ ]" };
                Span::styled(
                    format!("{check} "),
                    Style::default().fg(if item.config.enabled {
                        Color::Green
                    } else {
                        Color::DarkGray
                    }),
                )
            } else {
                let color = match item.status {
                    ToolStatus::Pending => Color::DarkGray,
                    ToolStatus::Running => Color::Yellow,
                    ToolStatus::Pass => Color::Green,
                    ToolStatus::Fail => Color::Red,
                    ToolStatus::Skipped => Color::Cyan,
                };
                Span::styled(
                    format!("[{:7}] ", item.status.badge()),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                )
            };

            let val_hint = if item.config.enabled {
                if item.config.tool == crate::config::TestTool::MemTest86Plus {
                    format!(" ({}p)", item.config.value)
                } else {
                    format!(" ({}s)", item.config.value)
                }
            } else {
                " (off)".to_string()
            };

            ListItem::new(Line::from(vec![
                prefix,
                Span::raw(item.config.tool.display_name()),
                Span::styled(val_hint, Style::default().fg(Color::DarkGray)),
            ]))
        })
        .collect();

    let mut state = ListState::default();
    state.select(Some(app.selected_index));

    let list = List::new(items)
        .block(
            Block::default()
                .title(" Test Stages (Tap) ")
                .borders(Borders::ALL),
        )
        .highlight_style(
            Style::default()
                .bg(Color::Blue)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("> ");

    frame.render_stateful_widget(list, area, &mut state);

    // A tap on another stage during an edit would save the value to that stage.
    if app.mode == AppMode::EditingValue {
        return;
    }

    // Record clickable row hitboxes inside the sidebar border.
    let inner_x = area.x.saturating_add(1);
    let inner_y = area.y.saturating_add(1);
    let inner_w = area.width.saturating_sub(2);
    let inner_h = area.height.saturating_sub(2);
    let visible = (state.offset()..app.items.len()).take(usize::from(inner_h));
    for (row, idx) in visible.enumerate() {
        let row_y = inner_y.saturating_add(row as u16);
        hits.push(
            Rect::new(inner_x, row_y, inner_w, 1),
            AppAction::SelectStage(idx),
        );
        if is_setup {
            let toggle_w = 6u16.min(inner_w);
            hits.push(
                Rect::new(inner_x, row_y, toggle_w, 1),
                AppAction::ToggleStage(idx),
            );
        }
    }
}

fn draw_right_pane(frame: &mut Frame, app: &App, area: Rect, hits: &mut TuiHitMap) {
    match app.mode {
        AppMode::Setup | AppMode::EditingValue | AppMode::PowerMenu | AppMode::BootIsos => {
            draw_setup_detail(frame, app, area, hits);
        }
        AppMode::Running | AppMode::FinalReport => {
            draw_run_or_report_detail(frame, app, area, hits);
        }
    }
}

fn draw_button_row(
    frame: &mut Frame,
    area: Rect,
    buttons: &[(&str, Color, Color, AppAction)],
    hits: &mut TuiHitMap,
) {
    if buttons.is_empty() || area.width == 0 || area.height == 0 {
        return;
    }
    let mut x = area.x;
    let mut spans = Vec::new();
    for (idx, (label, fg, bg, action)) in buttons.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::raw(" "));
            x = x.saturating_add(1);
        }
        let text = format!(" {label} ");
        let w = text.len() as u16;
        if x.saturating_add(w) > area.x.saturating_add(area.width) {
            break;
        }
        spans.push(Span::styled(
            text,
            Style::default()
                .fg(*fg)
                .bg(*bg)
                .add_modifier(Modifier::BOLD),
        ));
        hits.push(Rect::new(x, area.y, w, 1), action.clone());
        x = x.saturating_add(w);
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_setup_detail(frame: &mut Frame, app: &App, area: Rect, hits: &mut TuiHitMap) {
    let Some(item) = app.items.get(app.selected_index) else {
        return;
    };

    let block = Block::default()
        .title(" Stage Configuration ")
        .borders(Borders::ALL);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(5), // title + wrapped description
            Constraint::Length(2), // enabled + setting readout
            Constraint::Length(2), // touch control buttons
            Constraint::Length(2), // preset touch buttons
            Constraint::Min(2),    // keypad or status note
        ])
        .split(inner);

    let header_lines = vec![
        Line::from(Span::styled(
            item.config.tool.display_name(),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(item.config.tool.description()),
    ];
    frame.render_widget(
        Paragraph::new(header_lines).wrap(Wrap { trim: false }),
        sections[0],
    );

    let value_display = if app.mode == AppMode::EditingValue {
        format!("{}_", app.edit_buffer)
    } else {
        item.config.value.to_string()
    };
    let status_lines = vec![Line::from(vec![
        Span::styled("Enabled: ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(
            if item.config.enabled { "YES" } else { "NO " },
            Style::default().fg(if item.config.enabled {
                Color::Green
            } else {
                Color::Red
            }),
        ),
        Span::raw("   |   "),
        Span::styled("Setting: ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(
            format!("{value_display} {}", item.config.tool.unit_label()),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
    ])];
    frame.render_widget(Paragraph::new(status_lines), sections[1]);

    // Touch controls row
    draw_button_row(
        frame,
        sections[2],
        &[
            (
                if item.config.enabled {
                    "Toggle: ON"
                } else {
                    "Toggle: OFF"
                },
                Color::Black,
                if item.config.enabled {
                    Color::Green
                } else {
                    Color::DarkGray
                },
                AppAction::ToggleSelected,
            ),
            (
                "  -  ",
                Color::White,
                Color::DarkGray,
                AppAction::StepDownSelected,
            ),
            (
                "  +  ",
                Color::White,
                Color::DarkGray,
                AppAction::StepUpSelected,
            ),
            (
                "Edit Value",
                Color::Black,
                Color::Cyan,
                AppAction::StartEditSelected,
            ),
            (
                "[O] Only This",
                Color::Black,
                Color::Yellow,
                AppAction::SoloSelected,
            ),
        ],
        hits,
    );

    // Presets touch row
    draw_button_row(
        frame,
        sections[3],
        &[
            (
                "[1] Quick",
                Color::White,
                if app.profile_name == "quick" {
                    Color::Blue
                } else {
                    Color::DarkGray
                },
                AppAction::ApplyPreset("quick"),
            ),
            (
                "[2] Standard",
                Color::White,
                if app.profile_name == "standard" {
                    Color::Blue
                } else {
                    Color::DarkGray
                },
                AppAction::ApplyPreset("standard"),
            ),
            (
                "[3] Thorough",
                Color::White,
                if app.profile_name == "thorough" {
                    Color::Blue
                } else {
                    Color::DarkGray
                },
                AppAction::ApplyPreset("thorough"),
            ),
            (
                "[4] MemTest Only",
                Color::White,
                if app.profile_name == "memtest" {
                    Color::Blue
                } else {
                    Color::DarkGray
                },
                AppAction::ApplyPreset("memtest"),
            ),
        ],
        hits,
    );

    if app.mode == AppMode::EditingValue {
        let kp_rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(2),
                Constraint::Length(2),
                Constraint::Min(1),
            ])
            .split(sections[4]);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Tap digits or type on keyboard:",
                Style::default().fg(Color::Green),
            ))),
            kp_rows[0],
        );
        draw_button_row(
            frame,
            kp_rows[1],
            &[
                (
                    "1",
                    Color::White,
                    Color::DarkGray,
                    AppAction::EditAppendDigit('1'),
                ),
                (
                    "2",
                    Color::White,
                    Color::DarkGray,
                    AppAction::EditAppendDigit('2'),
                ),
                (
                    "3",
                    Color::White,
                    Color::DarkGray,
                    AppAction::EditAppendDigit('3'),
                ),
                (
                    "4",
                    Color::White,
                    Color::DarkGray,
                    AppAction::EditAppendDigit('4'),
                ),
                (
                    "5",
                    Color::White,
                    Color::DarkGray,
                    AppAction::EditAppendDigit('5'),
                ),
                (
                    "6",
                    Color::White,
                    Color::DarkGray,
                    AppAction::EditAppendDigit('6'),
                ),
                (
                    "7",
                    Color::White,
                    Color::DarkGray,
                    AppAction::EditAppendDigit('7'),
                ),
                (
                    "8",
                    Color::White,
                    Color::DarkGray,
                    AppAction::EditAppendDigit('8'),
                ),
                (
                    "9",
                    Color::White,
                    Color::DarkGray,
                    AppAction::EditAppendDigit('9'),
                ),
                (
                    "0",
                    Color::White,
                    Color::DarkGray,
                    AppAction::EditAppendDigit('0'),
                ),
            ],
            hits,
        );
        draw_button_row(
            frame,
            kp_rows[2],
            &[
                ("Del", Color::Black, Color::Yellow, AppAction::EditBackspace),
                ("Clear", Color::Black, Color::Yellow, AppAction::EditClear),
                ("Apply", Color::Black, Color::Green, AppAction::EditConfirm),
                (
                    "Cancel",
                    Color::White,
                    Color::DarkGray,
                    AppAction::EditCancel,
                ),
            ],
            hits,
        );
    } else {
        let note_lines = vec![
            Line::from(Span::styled(
                "Run Order: MemTest86+ runs first (if enabled), then auto-resumes into Linux.",
                Style::default().fg(Color::DarkGray),
            )),
            Line::from(Span::styled(
                &app.status_message,
                Style::default().fg(Color::Yellow),
            )),
        ];
        frame.render_widget(
            Paragraph::new(note_lines).wrap(Wrap { trim: false }),
            sections[4],
        );
    }
}

fn draw_run_or_report_detail(frame: &mut Frame, app: &App, area: Rect, hits: &mut TuiHitMap) {
    let header_h = if app.banner_expanded { 8 } else { 5 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(header_h), Constraint::Min(5)])
        .split(area);

    let temp_str = match (app.max_temp_c, &app.telemetry.fallback_temp) {
        (Some(c), _) => format!("{c}C"),
        (None, Some(t)) => format!("{}C ({}, not CPU)", t.temp_c, t.part_name()),
        (None, None) => "N/A".to_string(),
    };
    let timer_str = if let Some(started) = app.stage_started_at {
        let elapsed = started.elapsed().as_secs();
        let rem = app.stage_target_secs.saturating_sub(elapsed);
        format!("Elapsed: {elapsed}s / Remaining: ~{rem}s")
    } else if let Some(ref rel) = app.run_dir_rel {
        format!("Saved: BURNLOG/{rel}")
    } else {
        "Idle".to_string()
    };

    let mut header_lines = vec![
        Line::from(vec![
            Span::styled("Temp: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(temp_str, Style::default().fg(Color::Yellow)),
            Span::raw("  |  "),
            Span::styled(
                "EDAC CE/UE: ",
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{}/{}", app.edac_ce, app.edac_ue),
                Style::default().fg(if app.edac_ue > 0 {
                    Color::Red
                } else {
                    Color::Green
                }),
            ),
            Span::raw("  |  "),
            Span::styled("MCE/HW: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(
                format!("{}/{}", app.mce_errors, app.kernel_hw_errors),
                Style::default().fg(if app.mce_errors > 0 || app.kernel_hw_errors > 0 {
                    Color::Red
                } else {
                    Color::Green
                }),
            ),
        ]),
        Line::from(timer_str),
    ];

    if let (Some(status), Some(fault)) = (&app.overall_status, &app.fault_domain) {
        let color = if status == "PASS" {
            Color::Green
        } else {
            Color::Red
        };
        header_lines.push(Line::from(vec![
            Span::styled("Verdict: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(
                status,
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ),
            Span::raw("  |  Fault Isolation: "),
            Span::styled(fault, Style::default().fg(color)),
        ]));
    } else {
        header_lines.push(Line::from(Span::styled(
            &app.status_message,
            Style::default().fg(Color::Cyan),
        )));
    }

    let telemetry = Paragraph::new(header_lines)
        .block(
            Block::default()
                .title(if app.banner_expanded {
                    " Live Telemetry & Status ([E] Collapse) "
                } else {
                    " Live Telemetry & Status ([E] Expand) "
                })
                .borders(Borders::ALL),
        )
        .wrap(Wrap { trim: true });
    frame.render_widget(telemetry, chunks[0]);
    hits.push(chunks[0], AppAction::ToggleBannerExpand);

    hits.log_area = Some(chunks[1]);

    if app.show_report {
        let visible_height = chunks[1].height.saturating_sub(2) as usize;
        let text_width = chunks[1].width.saturating_sub(2) as usize;
        let rows: Vec<&str> = app
            .report_lines
            .iter()
            .flat_map(|line| wrap_log_line(line, text_width))
            .collect();
        let max_scroll = rows.len().saturating_sub(visible_height);
        let start_row = (app.report_scroll as usize).min(max_scroll);
        let report_lines: Vec<Line> = if app.report_lines.is_empty() {
            vec![Line::from(Span::styled(
                "(Report not generated yet)",
                Style::default().fg(Color::DarkGray),
            ))]
        } else {
            rows[start_row..]
                .iter()
                .take(visible_height)
                .map(|row| Line::from(*row))
                .collect()
        };
        let title = if let Some(ref rel) = app.run_dir_rel {
            format!(" Burn-In Report (BURNLOG/{rel}/REPORT.txt) ")
        } else {
            " Burn-In Report (REPORT.txt) ".to_string()
        };
        let report_widget =
            Paragraph::new(report_lines).block(Block::default().title(title).borders(Borders::ALL));
        frame.render_widget(report_widget, chunks[1]);
        return;
    }

    let Some(item) = app.items.get(app.selected_index) else {
        return;
    };
    let title = if item.detail.is_empty() {
        format!(" {} Log ", item.config.tool.display_name())
    } else {
        format!(
            " {} Log ({}) ",
            item.config.tool.display_name(),
            item.detail
        )
    };

    let visible_height = chunks[1].height.saturating_sub(2) as usize;
    let text_width = chunks[1].width.saturating_sub(2) as usize;
    // Scroll by wrapped rows: a long line fills several rows and must not push out newer ones.
    let rows: Vec<&str> = item
        .logs
        .iter()
        .flat_map(|line| wrap_log_line(line, text_width))
        .collect();
    let max_scroll = rows.len().saturating_sub(visible_height);
    let scroll_from_bottom = (item.scroll_offset as usize).min(max_scroll);
    let start_row = max_scroll.saturating_sub(scroll_from_bottom);

    let log_lines: Vec<Line> = if item.logs.is_empty() {
        vec![Line::from(Span::styled(
            "(No log output yet for this stage)",
            Style::default().fg(Color::DarkGray),
        ))]
    } else {
        rows[start_row..]
            .iter()
            .take(visible_height)
            .map(|row| Line::from(*row))
            .collect()
    };

    let logs_widget =
        Paragraph::new(log_lines).block(Block::default().title(title).borders(Borders::ALL));
    frame.render_widget(logs_widget, chunks[1]);
}

/// Split a log line into rows of at most `width` columns, at spaces where possible.
fn wrap_log_line(line: &str, width: usize) -> Vec<&str> {
    let mut rows = Vec::new();
    let mut rest = line;
    while let Some(end) = overflow_index(rest, width) {
        let (row, next) = if rest[end..].starts_with(' ') {
            (&rest[..end], &rest[end + 1..])
        } else {
            match rest[..end].rfind(' ') {
                Some(space) if !rest[..space].trim().is_empty() => {
                    (&rest[..space], &rest[space + 1..])
                }
                _ => rest.split_at(end),
            }
        };
        rows.push(row);
        rest = next;
    }
    rows.push(rest);
    rows
}

/// Byte index of the first character that does not fit in `width` columns. Never 0, so that
/// wrapping always advances.
fn overflow_index(text: &str, width: usize) -> Option<usize> {
    let mut used = 0;
    for (idx, ch) in text.char_indices() {
        used += if ch.is_ascii() {
            1
        } else {
            Span::raw(&text[idx..idx + ch.len_utf8()]).width()
        };
        if used > width && idx > 0 {
            return Some(idx);
        }
    }
    None
}

fn draw_bottom_bar(frame: &mut Frame, app: &App, area: Rect, hits: &mut TuiHitMap) {
    let block = Block::default().borders(Borders::ALL);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    match app.mode {
        AppMode::Setup => draw_button_row(
            frame,
            inner,
            &[
                (
                    "[S] Start Run",
                    Color::Black,
                    Color::Cyan,
                    AppAction::StartRun,
                ),
                (
                    "[I] Boot ISOs",
                    Color::White,
                    Color::Blue,
                    AppAction::OpenBootIsos,
                ),
                (
                    "[P] Power Menu",
                    Color::Black,
                    Color::Yellow,
                    AppAction::OpenPowerMenu,
                ),
                (
                    "[X] Shell",
                    Color::White,
                    Color::DarkGray,
                    AppAction::ExitToShell,
                ),
            ],
            hits,
        ),
        AppMode::BootIsos => draw_button_row(
            frame,
            inner,
            &[
                (
                    "[Enter] Boot ISO",
                    Color::Black,
                    Color::Cyan,
                    AppAction::BootSelectedIso,
                ),
                (
                    "[R] Refresh",
                    Color::White,
                    Color::DarkGray,
                    AppAction::RefreshIsos,
                ),
                (
                    "[Esc] Back",
                    Color::White,
                    Color::DarkGray,
                    AppAction::CloseBootIsos,
                ),
            ],
            hits,
        ),
        AppMode::EditingValue => draw_button_row(
            frame,
            inner,
            &[
                (
                    "[Enter] Apply",
                    Color::Black,
                    Color::Green,
                    AppAction::EditConfirm,
                ),
                (
                    "[Esc] Cancel",
                    Color::White,
                    Color::DarkGray,
                    AppAction::EditCancel,
                ),
            ],
            hits,
        ),
        AppMode::PowerMenu => draw_button_row(
            frame,
            inner,
            &[(
                "[Esc] Back",
                Color::White,
                Color::DarkGray,
                AppAction::ClosePowerMenu,
            )],
            hits,
        ),
        AppMode::Running => draw_button_row(
            frame,
            inner,
            &[
                (
                    "Prev Stage",
                    Color::White,
                    Color::DarkGray,
                    AppAction::MoveSelection(-1),
                ),
                (
                    "Next Stage",
                    Color::White,
                    Color::DarkGray,
                    AppAction::MoveSelection(1),
                ),
                (
                    "Log Up",
                    Color::White,
                    Color::DarkGray,
                    AppAction::ScrollLogs(10),
                ),
                (
                    "Log Down",
                    Color::White,
                    Color::DarkGray,
                    AppAction::ScrollLogs(-10),
                ),
                (
                    "Live",
                    Color::Black,
                    Color::Cyan,
                    AppAction::ScrollLogsToBottom,
                ),
            ],
            hits,
        ),
        AppMode::FinalReport => draw_button_row(
            frame,
            inner,
            &[
                (
                    if app.show_report {
                        "[F] Logs"
                    } else {
                        "[F] Report"
                    },
                    Color::Black,
                    Color::Yellow,
                    AppAction::ToggleReportView,
                ),
                ("[N] New Run", Color::Black, Color::Cyan, AppAction::NewRun),
                (
                    "[S] Shut Down",
                    Color::White,
                    Color::Red,
                    AppAction::ExecutePower(PowerAction::ShutDown),
                ),
                (
                    "[B] BIOS",
                    Color::White,
                    Color::DarkGray,
                    AppAction::ExecutePower(PowerAction::RebootToBios),
                ),
                (
                    "[V] Ventoy",
                    Color::White,
                    Color::DarkGray,
                    AppAction::ExecutePower(PowerAction::RebootToVentoy),
                ),
                (
                    "[R] Reboot",
                    Color::White,
                    Color::DarkGray,
                    AppAction::ExecutePower(PowerAction::RebootNormally),
                ),
                (
                    "[X] Shell",
                    Color::White,
                    Color::DarkGray,
                    AppAction::ExitToShell,
                ),
            ],
            hits,
        ),
    }
}

fn draw_power_menu_popup(frame: &mut Frame, area: Rect, hits: &mut TuiHitMap) {
    let popup_w = 56u16.min(area.width.saturating_sub(4));
    let popup_h = 11u16.min(area.height.saturating_sub(4));
    let popup = Rect::new(
        area.x + (area.width.saturating_sub(popup_w)) / 2,
        area.y + (area.height.saturating_sub(popup_h)) / 2,
        popup_w,
        popup_h,
    );

    frame.render_widget(Clear, popup);
    let lines = vec![
        Line::from(""),
        Line::from("  [S] Shut Down"),
        Line::from("  [B] Reboot to BIOS/UEFI"),
        Line::from("  [V] Reboot to Ventoy"),
        Line::from("  [R] Reboot Normally"),
        Line::from("  [X] Exit to Shell (/bin/sh)"),
        Line::from(""),
        Line::from("  [Esc] Cancel"),
    ];
    let widget = Paragraph::new(lines).block(
        Block::default()
            .title(" Power & Reboot Menu (Tap) ")
            .borders(Borders::ALL)
            .style(Style::default().fg(Color::Yellow)),
    );
    frame.render_widget(widget, popup);

    let inner_x = popup.x.saturating_add(1);
    let inner_w = popup.width.saturating_sub(2);
    let row_actions = [
        (2u16, AppAction::ExecutePower(PowerAction::ShutDown)),
        (3u16, AppAction::ExecutePower(PowerAction::RebootToBios)),
        (4u16, AppAction::ExecutePower(PowerAction::RebootToVentoy)),
        (5u16, AppAction::ExecutePower(PowerAction::RebootNormally)),
        (6u16, AppAction::ExitToShell),
        (8u16, AppAction::ClosePowerMenu),
    ];
    for (dy, act) in row_actions {
        let y = popup.y.saturating_add(dy);
        if y < popup.y.saturating_add(popup.height.saturating_sub(1)) {
            hits.push(Rect::new(inner_x, y, inner_w, 1), act);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BurnstickConfig;
    use crate::hardware::{HardwareInfo, TempSensorReading};
    use crate::iso_boot::BootImageEntry;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn app_in(mode: AppMode) -> App {
        let dir = std::env::temp_dir();
        let cfg = BurnstickConfig::default();
        let mut app = App::new(HardwareInfo::default(), &cfg, dir.clone(), dir);
        app.mode = mode;
        app
    }

    /// Draw at 80x25 and return the hit map and the screen rows.
    fn draw_screen(app: &App) -> (TuiHitMap, Vec<String>) {
        let mut terminal = Terminal::new(TestBackend::new(80, 25)).unwrap();
        let mut hits = TuiHitMap::default();
        terminal.draw(|frame| hits = draw(frame, app)).unwrap();
        let rows = terminal
            .backend()
            .buffer()
            .content()
            .chunks(80)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect();
        (hits, rows)
    }

    #[test]
    fn tapping_a_scrolled_iso_list_selects_the_iso_on_that_row() {
        let mut app = app_in(AppMode::BootIsos);
        app.iso_entries = (0..30)
            .map(|i| BootImageEntry {
                name: format!("image-{i:02}.iso"),
                rel_path: format!("/image-{i:02}.iso"),
                size_bytes: 1 << 30,
            })
            .collect();
        app.selected_iso = 29;
        let (hits, rows) = draw_screen(&app);

        let mut checked = 0;
        for (y, text) in rows.iter().enumerate() {
            let Some(pos) = text.find("/image-") else {
                continue;
            };
            let idx: usize = text[pos + 7..pos + 9].parse().unwrap();
            assert_eq!(
                hits.hit_test(10, y as u16),
                Some(AppAction::SelectIso(idx)),
                "row {y}: {text}"
            );
            checked += 1;
        }
        assert!(checked > 5 && checked < 30);
        assert!(!rows.iter().any(|r| r.contains("/image-00.iso")));
    }

    #[test]
    fn stage_rows_ignore_taps_during_an_edit() {
        let is_stage = |t: &TuiHitTarget| {
            matches!(
                t.action,
                AppAction::SelectStage(_) | AppAction::ToggleStage(_)
            )
        };
        let (setup, _) = draw_screen(&app_in(AppMode::Setup));
        assert!(setup.targets.iter().any(is_stage));
        let (editing, _) = draw_screen(&app_in(AppMode::EditingValue));
        assert!(!editing.targets.iter().any(is_stage));
    }

    #[test]
    fn newest_wrapped_log_line_stays_visible() {
        let mut app = app_in(AppMode::Running);
        for i in 0..50 {
            let unbroken = i % 2 == 0;
            let filler = if unbroken {
                "x".repeat(190)
            } else {
                "word ".repeat(38)
            };
            app.items[0].push_log(format!("{filler} END-{i:02}"));
        }
        let (_, rows) = draw_screen(&app);
        assert!(rows.iter().any(|r| r.contains("END-49")), "{rows:#?}");

        // Scrolling to the top shows the start of the oldest line.
        app.items[0].logs[0].insert_str(0, "OLDEST ");
        app.items[0].scroll_offset = u16::MAX;
        let (_, rows) = draw_screen(&app);
        assert!(rows.iter().any(|r| r.contains("OLDEST")));
    }

    #[test]
    fn log_lines_wrap_at_spaces_and_keep_all_text() {
        assert_eq!(wrap_log_line("", 10), [""]);
        assert_eq!(wrap_log_line("short", 10), ["short"]);
        assert_eq!(
            wrap_log_line("alpha beta gamma", 10),
            ["alpha beta", "gamma"]
        );
        assert_eq!(wrap_log_line("alpha betagamma", 10), ["alpha", "betagamma"]);
        assert_eq!(wrap_log_line("abcdefghijkl", 5), ["abcde", "fghij", "kl"]);
        assert_eq!(wrap_log_line("  indented-text", 8), ["  indent", "ed-text"]);
        // Wide characters use two columns.
        assert_eq!(wrap_log_line("日本語", 4), ["日本", "語"]);
        assert_eq!(wrap_log_line("日本", 1), ["日", "本"]);
        assert_eq!(wrap_log_line("ab", 0), ["a", "b"]);
    }

    #[test]
    fn fallback_temperature_is_not_shown_as_cpu() {
        let mut app = app_in(AppMode::Running);
        app.telemetry.fallback_temp = Some(TempSensorReading {
            device: "nvme".to_string(),
            label: "Composite".to_string(),
            temp_c: 48,
        });
        let (_, rows) = draw_screen(&app);
        assert!(rows.iter().any(|r| r.contains("48C (NVMe, not CPU)")));
    }
}
