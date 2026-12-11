use crate::app::{App, AppMode, ToolStatus};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;

pub fn draw(frame: &mut Frame, app: &App) {
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(10),
            Constraint::Length(3),
        ])
        .split(frame.area());

    draw_top_bar(frame, app, root[0]);
    draw_main_panes(frame, app, root[1]);
    draw_bottom_bar(frame, app, root[2]);

    if app.mode == AppMode::PowerMenu {
        draw_power_menu_popup(frame, frame.area());
    }
}

fn draw_top_bar(frame: &mut Frame, app: &App, area: Rect) {
    let mode_label = match app.mode {
        AppMode::Setup | AppMode::EditingValue => "SETUP",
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

fn draw_main_panes(frame: &mut Frame, app: &App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(34), Constraint::Percentage(66)])
        .split(area);

    draw_sidebar(frame, app, chunks[0]);
    draw_right_pane(frame, app, chunks[1]);
}

fn draw_sidebar(frame: &mut Frame, app: &App, area: Rect) {
    let items: Vec<ListItem> = app
        .items
        .iter()
        .map(|item| {
            let prefix = match app.mode {
                AppMode::Setup | AppMode::EditingValue | AppMode::PowerMenu => {
                    let check = if item.config.enabled { "[x]" } else { "[ ]" };
                    Span::styled(
                        format!("{check} "),
                        Style::default().fg(if item.config.enabled {
                            Color::Green
                        } else {
                            Color::DarkGray
                        }),
                    )
                }
                AppMode::Running | AppMode::FinalReport => {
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
                }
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
                .title(" Test Stages ")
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
}

fn draw_right_pane(frame: &mut Frame, app: &App, area: Rect) {
    match app.mode {
        AppMode::Setup | AppMode::EditingValue | AppMode::PowerMenu => {
            draw_setup_detail(frame, app, area);
        }
        AppMode::Running | AppMode::FinalReport => {
            draw_run_or_report_detail(frame, app, area);
        }
    }
}

fn draw_setup_detail(frame: &mut Frame, app: &App, area: Rect) {
    let Some(item) = app.items.get(app.selected_index) else {
        return;
    };

    let value_display = if app.mode == AppMode::EditingValue {
        format!("{}_", app.edit_buffer)
    } else {
        item.config.value.to_string()
    };

    let mut lines = vec![
        Line::from(Span::styled(
            item.config.tool.display_name(),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(item.config.tool.description()),
        Line::from(""),
        Line::from(vec![
            Span::styled("Enabled:  ", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(
                if item.config.enabled { "YES" } else { "NO" },
                Style::default().fg(if item.config.enabled {
                    Color::Green
                } else {
                    Color::Red
                }),
            ),
        ]),
        Line::from(vec![
            Span::styled("Setting:  ", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(
                format!("{value_display} {}", item.config.tool.unit_label()),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "  ([+/-] adjust, [E] type number)",
                Style::default().fg(Color::DarkGray),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "Presets:",
            Style::default().add_modifier(Modifier::BOLD),
        )),
        Line::from("  [1] Quick    - 1 MemTest86+ pass, 60s stages, 15s per-core"),
        Line::from("  [2] Standard - 4 MemTest86+ passes, 30m RAM / 20m CPU, 60s per-core"),
        Line::from("  [3] Thorough - 8 MemTest86+ passes, 2h RAM / 1h CPU, 3m per-core"),
        Line::from(""),
        Line::from(Span::styled(
            "Run Order: MemTest86+ runs first (if enabled), then auto-resumes into Linux.",
            Style::default().fg(Color::DarkGray),
        )),
        Line::from(Span::styled(
            &app.status_message,
            Style::default().fg(Color::Yellow),
        )),
    ];

    if app.mode == AppMode::EditingValue {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Editing value: type digits, [Enter] to save, [Esc] to cancel.",
            Style::default().fg(Color::Green),
        )));
    }

    let panel = Paragraph::new(lines)
        .block(
            Block::default()
                .title(" Stage Configuration ")
                .borders(Borders::ALL),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(panel, area);
}

fn draw_run_or_report_detail(frame: &mut Frame, app: &App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(5), Constraint::Min(5)])
        .split(area);

    // Telemetry + verdict header
    let temp_str = app
        .max_temp_c
        .map_or_else(|| "N/A".to_string(), |c| format!("{c}C"));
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
                .title(" Live Telemetry & Status ")
                .borders(Borders::ALL),
        )
        .wrap(Wrap { trim: true });
    frame.render_widget(telemetry, chunks[0]);

    // Log pane for selected tool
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
    let total_lines = item.logs.len();
    let max_scroll = total_lines.saturating_sub(visible_height);
    let scroll_from_bottom = (item.scroll_offset as usize).min(max_scroll);
    let start_line = max_scroll.saturating_sub(scroll_from_bottom);

    let log_lines: Vec<Line> = if item.logs.is_empty() {
        vec![Line::from(Span::styled(
            "(No log output yet for this stage)",
            Style::default().fg(Color::DarkGray),
        ))]
    } else {
        item.logs[start_line..]
            .iter()
            .map(|l| Line::from(l.as_str()))
            .collect()
    };

    let logs_widget = Paragraph::new(log_lines)
        .block(Block::default().title(title).borders(Borders::ALL))
        .wrap(Wrap { trim: false });
    frame.render_widget(logs_widget, chunks[1]);
}

fn draw_bottom_bar(frame: &mut Frame, app: &App, area: Rect) {
    let text = match app.mode {
        AppMode::Setup => {
            "[Space] Toggle  [+/-] Duration/Passes  [E] Edit  [1/2/3] Preset  [Enter/S] Start Run  [P] Power Menu"
        }
        AppMode::EditingValue => "[0-9] Type Value  [Backspace] Delete  [Enter] Confirm  [Esc] Cancel",
        AppMode::PowerMenu => {
            "[S] Shut Down  [B] Reboot to BIOS/UEFI  [V] Reboot to Ventoy  [R] Reboot Normally  [X] Shell  [Esc] Back"
        }
        AppMode::Running => {
            "[Up/Down] Inspect Stage Log  [PgUp/PgDn] Scroll Log  (Tests running automatically...)"
        }
        AppMode::FinalReport => {
            "[S] Shut Down  [B] Reboot to BIOS/UEFI  [V] Reboot to Ventoy  [R] Reboot Normally  [N] New Run  [X] Shell"
        }
    };

    let bar = Paragraph::new(Line::from(Span::styled(
        text,
        Style::default().fg(Color::White),
    )))
    .block(Block::default().borders(Borders::ALL))
    .wrap(Wrap { trim: true });
    frame.render_widget(bar, area);
}

fn draw_power_menu_popup(frame: &mut Frame, area: Rect) {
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
            .title(" Power & Reboot Menu ")
            .borders(Borders::ALL)
            .style(Style::default().fg(Color::Yellow)),
    );
    frame.render_widget(widget, popup);
}
