use crate::state::{AppState, LogSelection, SelectedDrive};
use crate::theme::{
    accent, accent_solid, bg_app, bg_input, bg_selected, bg_surface_alt, border_strong,
    border_subtle, danger, danger_bg, h_divider, kv_item, mono, mono_med, mono_semi, pill, purple,
    sans, sans_med, sans_semi, secondary_button, section_title, status_badge, success, success_bg,
    text_muted, text_primary, text_secondary, v_divider, warn, warn_bg,
};
use burnstick::logs::{
    analyse_run_with_memtest, build_component_history, ComponentHistory, DimmInfo, HeartbeatSample,
    MachineReport, RunReport,
};
use rune::{canvas, col, row, text, El, LineCap, ScrollSpec, Shape};
use std::collections::BTreeSet;

/// Machines & Reports view scoped exclusively to `drive` (no separate BURNLOG path box).
pub fn view(s: &AppState, drive: &SelectedDrive) -> El {
    let body = if s.reports.is_empty() {
        empty_state(s, drive)
    } else {
        row()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .min_w(0.0)
            .child(left_sidebar(s))
            .child(v_divider())
            .child(detail_pane(s))
    };

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(drive_reports_bar(s, drive))
        .child(h_divider())
        .child(body)
}

fn drive_reports_bar(s: &AppState, drive: &SelectedDrive) -> El {
    let count_text = if s.reports_loading {
        "Scanning BURNLOG...".to_string()
    } else if s.reports.is_empty() {
        "No recorded runs".to_string()
    } else {
        let total_runs: usize = s.reports.iter().map(|r| r.runs.len()).sum();
        format!(
            "{} machine{}, {} run{}",
            s.reports.len(),
            if s.reports.len() == 1 { "" } else { "s" },
            total_runs,
            if total_runs == 1 { "" } else { "s" }
        )
    };

    row()
        .w_full()
        .min_w(0.0)
        .px(20.0)
        .py(10.0)
        .justify_between()
        .center_y()
        .gap(12.0)
        .child(
            row()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .clip_x()
                .center_y()
                .gap(8.0)
                .child(
                    text(format!("BURNLOG on {}", drive.model))
                        .font(sans_semi(12.5))
                        .color(text_primary())
                        .truncate(),
                )
                .child(
                    text(format!("({})", drive.path))
                        .font(mono(11.5))
                        .color(text_secondary())
                        .truncate(),
                )
                .child(
                    text(format!("· {count_text}"))
                        .font(sans(11.5))
                        .color(text_muted())
                        .truncate(),
                ),
        )
        .child(secondary_button(
            "reports-refresh-btn",
            if s.reports_loading {
                "Scanning..."
            } else {
                "Refresh"
            },
            s.reports_loading,
            |s: &mut AppState| s.start_load_reports_for_selected_drive(),
        ))
}

fn empty_state(s: &AppState, drive: &SelectedDrive) -> El {
    let headline = if s.reports_loading {
        format!("Scanning {} for BURNLOG reports...", drive.path)
    } else {
        format!("No BURNLOG reports on {}", drive.model)
    };

    let detail = if s.reports_loading {
        "Reading machine hardware inventory and burn-in runs from the selected USB drive."
            .to_string()
    } else if let Some(note) = &s.reports_notice {
        format!(
            "{note} Flash this drive first or boot it on a test machine to record burn-in runs."
        )
    } else {
        format!(
            "No recorded burn-in runs were found on {}. Boot this USB drive on a machine to populate BURNLOG.",
            drive.path
        )
    };

    col()
        .key("reports-empty-state")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .center()
        .padding(32.0)
        .child(
            col()
                .max_w(460.0)
                .min_w(0.0)
                .gap(10.0)
                .center()
                .child(text(headline).font(sans_semi(15.0)).color(text_primary()))
                .child(text(detail).font(sans(12.5)).color(text_secondary())),
        )
}

fn left_sidebar(s: &AppState) -> El {
    col()
        .w(240.0)
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .clip_x()
        .child(machine_sidebar(s))
        .child(h_divider())
        .child(component_serials_section(s))
}

fn machine_sidebar(s: &AppState) -> El {
    let mut list = col().w_full().min_w(0.0);
    for (idx, report) in s.reports.iter().enumerate() {
        if idx > 0 {
            list = list.child(h_divider());
        }
        let selected = idx == s.selected_machine;
        let latest_status = report
            .runs
            .first()
            .map(|r| r.summary.status.as_str())
            .unwrap_or("INCOMPLETE");
        let board_summary = format_board(report);
        let cpu_summary = if report.machine.cpu_model.is_empty() {
            "Unknown CPU".to_string()
        } else {
            report.machine.cpu_model.clone()
        };

        let item = col()
            .key(format!("machine-item-{idx}"))
            .w_full()
            .min_w(0.0)
            .clip_x()
            .px(14.0)
            .py(10.0)
            .gap(3.0)
            .fill(if selected { bg_selected() } else { bg_app() })
            .on_press(move |s: &mut AppState| {
                s.selected_machine = idx;
                s.selected_run = 0;
                s.log_selection = LogSelection::ReportTxt;
            })
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .justify_between()
                    .center_y()
                    .gap(6.0)
                    .child(
                        text(report.machine.machine_hash.clone())
                            .font(mono_semi(12.0))
                            .color(accent())
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(status_badge(latest_status)),
            )
            .child(
                text(board_summary)
                    .font(sans_med(11.5))
                    .color(text_primary())
                    .w_full()
                    .truncate(),
            )
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .justify_between()
                    .center_y()
                    .gap(6.0)
                    .child(
                        text(cpu_summary)
                            .font(sans(10.5))
                            .color(text_secondary())
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(
                        text(format!(
                            "{} run{}",
                            report.runs.len(),
                            if report.runs.len() == 1 { "" } else { "s" }
                        ))
                        .font(sans(10.0))
                        .color(text_muted()),
                    ),
            );
        list = list.child(item);
    }

    col()
        .w_full()
        .h(210.0)
        .min_w(0.0)
        .clip_x()
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .px(14.0)
                .py(10.0)
                .justify_between()
                .center_y()
                .child(
                    text("TESTED MACHINES")
                        .font(sans_semi(10.5))
                        .color(text_muted()),
                )
                .child(
                    text(format!("{}", s.reports.len()))
                        .font(mono_med(11.0))
                        .color(accent()),
                ),
        )
        .child(h_divider())
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .min_w(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        )
}

fn component_serials_section(s: &AppState) -> El {
    let mut history = build_component_history(&s.reports);
    history.sort_by(|a, b| {
        let a_fail = a.fails > 0;
        let b_fail = b.fails > 0;
        b_fail
            .cmp(&a_fail)
            .then_with(|| component_kind_rank(&a.kind).cmp(&component_kind_rank(&b.kind)))
            .then_with(|| a.serial.cmp(&b.serial))
    });

    let mut list = col().w_full().min_w(0.0);
    if history.is_empty() {
        list = list.child(
            col().w_full().px(14.0).py(12.0).child(
                text("No component serials recorded yet.")
                    .font(sans(11.5))
                    .color(text_secondary()),
            ),
        );
    } else {
        for (idx, item) in history.iter().enumerate() {
            if idx > 0 {
                list = list.child(h_divider());
            }
            list = list.child(component_history_row(idx, item));
        }
    }

    col()
        .key("component-serials-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .clip_x()
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .px(14.0)
                .py(10.0)
                .justify_between()
                .center_y()
                .child(
                    text("COMPONENT SERIALS")
                        .font(sans_semi(10.5))
                        .color(text_muted()),
                )
                .child(
                    text(format!("{}", history.len()))
                        .font(mono_med(11.0))
                        .color(purple()),
                ),
        )
        .child(h_divider())
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .min_w(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        )
}

fn component_kind_rank(kind: &str) -> u8 {
    if kind.eq_ignore_ascii_case("RAM DIMM") {
        0
    } else if kind.eq_ignore_ascii_case("CPU") {
        1
    } else {
        2
    }
}

fn component_kind_short(kind: &str) -> &'static str {
    if kind.eq_ignore_ascii_case("RAM DIMM") {
        "DIMM"
    } else if kind.eq_ignore_ascii_case("CPU") {
        "CPU"
    } else if kind.eq_ignore_ascii_case("Motherboard") {
        "BOARD"
    } else {
        "PART"
    }
}

fn component_history_row(idx: usize, item: &ComponentHistory) -> El {
    let unique_machines: BTreeSet<&str> =
        item.runs.iter().map(|r| r.machine_hash.as_str()).collect();
    let machine_note = if unique_machines.len() > 1 {
        format!("{} hosts", unique_machines.len())
    } else {
        format!(
            "{} run{}",
            item.runs.len(),
            if item.runs.len() == 1 { "" } else { "s" }
        )
    };

    let mut counts = row().gap(4.0).center_y();
    if item.passes > 0 {
        counts = counts.child(pill(format!("{}P", item.passes), success(), success_bg()));
    }
    if item.fails > 0 {
        counts = counts.child(pill(format!("{}F", item.fails), danger(), danger_bg()));
    }

    col()
        .key(format!("component-serial-{idx}"))
        .w_full()
        .min_w(0.0)
        .clip_x()
        .px(14.0)
        .py(8.0)
        .gap(3.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .justify_between()
                .center_y()
                .gap(6.0)
                .child(
                    row()
                        .gap(5.0)
                        .center_y()
                        .grow(1.0)
                        .min_w(0.0)
                        .clip_x()
                        .child(
                            text(component_kind_short(&item.kind))
                                .font(sans_semi(9.5))
                                .color(text_muted()),
                        )
                        .child(
                            text(item.serial.clone())
                                .font(mono_semi(11.0))
                                .color(if item.fails > 0 { danger() } else { accent() })
                                .grow(1.0)
                                .min_w(0.0)
                                .truncate(),
                        ),
                )
                .child(counts),
        )
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .justify_between()
                .center_y()
                .gap(6.0)
                .child(
                    text(item.label.clone())
                        .font(sans(10.5))
                        .color(text_secondary())
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(text(machine_note).font(sans(10.0)).color(text_muted())),
        )
}

fn detail_pane(s: &AppState) -> El {
    let Some(machine_report) = s.reports.get(s.selected_machine) else {
        return col()
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .center()
            .padding(24.0)
            .child(
                text("Select a machine on the left to inspect hardware inventory, telemetry charts, and stage logs.")
                    .font(sans(13.0))
                    .color(text_secondary()),
            );
    };

    let active_run = machine_report.runs.get(s.selected_run);

    let mut content = col()
        .w_full()
        .min_w(0.0)
        .padding(22.0)
        .gap(18.0)
        .child(hardware_section(machine_report, active_run))
        .child(h_divider())
        .child(run_selector_bar(machine_report, s.selected_run));

    if let Some(run) = active_run {
        content = content
            .child(verdict_and_memtest_section(run))
            .child(h_divider())
            .child(telemetry_chart_section(&run.heartbeat))
            .child(h_divider())
            .child(stages_table_section(run))
            .child(h_divider())
            .child(logs_viewer_section(run, s.log_expanded, s.log_selection));
    }

    col()
        .grow(1.0)
        .min_w(0.0)
        .clip_x()
        .h_full()
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(content)
}

fn hardware_section(report: &MachineReport, run: Option<&RunReport>) -> El {
    let m = &report.machine;
    let rc = run.map(|r| &r.summary.components);
    let mc = &m.components;

    let ram_label = if m.ram_total_mb >= 1024 {
        format!(
            "{:.0} GiB ({} DIMMs)",
            m.ram_total_mb as f64 / 1024.0,
            m.dimm_count
        )
    } else {
        format!("{} MiB ({} DIMMs)", m.ram_total_mb, m.dimm_count)
    };
    let gpu = if m.pci_gpus.is_empty() {
        "Integrated / None".to_string()
    } else {
        m.pci_gpus.join(", ")
    };

    let board_serial = rc
        .map(|c| c.board.serial.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| (!mc.board.serial.is_empty()).then_some(mc.board.serial.as_str()))
        .or_else(|| (!m.board_serial.is_empty()).then_some(m.board_serial.as_str()))
        .unwrap_or("n/a");

    let cpu_info = rc
        .filter(|c| !c.cpu.serial.is_empty() || !c.cpu.processor_id.is_empty())
        .map(|c| &c.cpu)
        .unwrap_or(&mc.cpu);
    let cpu_serial_display = if !cpu_info.serial.is_empty() && !cpu_info.processor_id.is_empty() {
        format!("{} ({})", cpu_info.serial, cpu_info.processor_id)
    } else if !cpu_info.serial.is_empty() {
        cpu_info.serial.clone()
    } else if !cpu_info.processor_id.is_empty() {
        cpu_info.processor_id.clone()
    } else {
        "n/a".to_string()
    };

    let dimms: &[DimmInfo] = rc
        .filter(|c| !c.dimms.is_empty())
        .map(|c| c.dimms.as_slice())
        .unwrap_or(&mc.dimms);

    let mut c = col()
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
                        format!("Hardware Inventory ({})", m.machine_hash),
                        Some(&format!(
                            "First seen {} · Last seen {}",
                            non_blank(&m.first_seen, "n/a"),
                            non_blank(&m.last_seen, "n/a")
                        )),
                    )
                    .grow(1.0),
                )
                .child(pill(
                    format!("{} threads", m.cpu_cores),
                    purple(),
                    purple().alpha(0.14),
                )),
        )
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(16.0)
                .child(kv_item("CPU", non_blank(&m.cpu_model, "Unknown")).grow(1.3))
                .child(kv_item("MOTHERBOARD", format_board(report)).grow(1.3))
                .child(kv_item("BIOS", non_blank(&m.bios_version, "n/a")).grow(0.5)),
        )
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(16.0)
                .child(kv_item("CPU SERIAL / ID", cpu_serial_display).grow(1.3))
                .child(kv_item("BOARD SERIAL", board_serial).grow(0.9))
                .child(kv_item("MEMORY", ram_label).grow(0.9))
                .child(kv_item("GPU", gpu).grow(1.2)),
        );

    if !dimms.is_empty() {
        c = c.child(dimms_table(dimms));
    } else if !m.dimm_serials.is_empty() {
        c = c.child(kv_item("DIMM SERIALS", m.dimm_serials.join(", ")).w_full());
    }

    c
}

fn dimms_table(dimms: &[DimmInfo]) -> El {
    let mut table = col().w_full().min_w(0.0).pt(4.0).child(
        row()
            .w_full()
            .min_w(0.0)
            .py(5.0)
            .gap(8.0)
            .child(
                text("SLOT")
                    .font(sans_semi(10.0))
                    .color(text_muted())
                    .w(74.0)
                    .truncate(),
            )
            .child(
                text("VENDOR")
                    .font(sans_semi(10.0))
                    .color(text_muted())
                    .w(76.0)
                    .truncate(),
            )
            .child(
                text("PART NUMBER")
                    .font(sans_semi(10.0))
                    .color(text_muted())
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            )
            .child(
                text("SIZE")
                    .font(sans_semi(10.0))
                    .color(text_muted())
                    .w(56.0)
                    .truncate(),
            )
            .child(
                text("SPEED")
                    .font(sans_semi(10.0))
                    .color(text_muted())
                    .w(74.0)
                    .truncate(),
            )
            .child(
                text("SERIAL")
                    .font(sans_semi(10.0))
                    .color(text_muted())
                    .w(96.0)
                    .truncate(),
            ),
    );

    for (idx, d) in dimms.iter().enumerate() {
        table = table.child(h_divider()).child(
            row()
                .key(format!("dimm-row-{idx}"))
                .w_full()
                .min_w(0.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .child(
                    text(non_blank(&d.locator, "-").to_string())
                        .font(mono_semi(11.0))
                        .color(text_primary())
                        .w(74.0)
                        .truncate(),
                )
                .child(
                    text(non_blank(&d.manufacturer, "-").to_string())
                        .font(sans_med(11.0))
                        .color(text_primary())
                        .w(76.0)
                        .truncate(),
                )
                .child(
                    text(non_blank(&d.part_number, "-").to_string())
                        .font(mono(11.0))
                        .color(text_secondary())
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    text(non_blank(&d.size, "-").to_string())
                        .font(mono(11.0))
                        .color(text_secondary())
                        .w(56.0)
                        .truncate(),
                )
                .child(
                    text(non_blank(&d.speed, "-").to_string())
                        .font(mono(11.0))
                        .color(text_secondary())
                        .w(74.0)
                        .truncate(),
                )
                .child(
                    text(non_blank(&d.serial, "n/a").to_string())
                        .font(mono_semi(11.0))
                        .color(accent())
                        .w(96.0)
                        .truncate(),
                ),
        );
    }

    table
}

fn run_selector_bar(report: &MachineReport, selected_run: usize) -> El {
    let mut tabs = row().w_full().min_w(0.0).gap(8.0).wrap();
    for (idx, run) in report.runs.iter().enumerate() {
        let active = idx == selected_run;
        let profile = if run.summary.profile.is_empty() {
            "Standard"
        } else {
            run.summary.profile.as_str()
        };
        tabs = tabs.child(
            row()
                .key(format!("run-chip-{idx}"))
                .px(10.0)
                .py(6.0)
                .radius(7.0)
                .gap(8.0)
                .center_y()
                .fill(if active {
                    bg_selected()
                } else {
                    bg_surface_alt()
                })
                .border(1.0, if active { accent() } else { border_subtle() })
                .on_press(move |s: &mut AppState| {
                    s.selected_run = idx;
                    s.log_selection = LogSelection::ReportTxt;
                })
                .child(
                    text(run.run_id.clone())
                        .font(mono_semi(11.5))
                        .color(text_primary()),
                )
                .child(
                    text(profile.to_string())
                        .font(sans(11.0))
                        .color(text_secondary()),
                )
                .child(status_badge(&run.summary.status)),
        );
    }
    tabs
}

fn verdict_and_memtest_section(run: &RunReport) -> El {
    let analysis = analyse_run_with_memtest(&run.summary, run.memtest.as_ref());
    let (verdict_fg, verdict_bg, verdict_label) = if analysis.passed {
        (success(), success_bg(), "COMBINED VERDICT: PASS")
    } else {
        (danger(), danger_bg(), "COMBINED VERDICT: FAIL")
    };

    let fault_col = col()
        .grow(1.15)
        .min_w(0.0)
        .clip_x()
        .pr(16.0)
        .gap(8.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .justify_between()
                .center_y()
                .gap(8.0)
                .child(pill(verdict_label, verdict_fg, verdict_bg))
                .child(
                    text(format!(
                        "CE {} · UE {} · MCE {}",
                        run.summary.edac_ce_count,
                        run.summary.edac_ue_count,
                        run.summary.mce_errors
                    ))
                    .font(mono(11.0))
                    .color(text_secondary())
                    .truncate(),
                ),
        )
        .child(
            text(format!("Fault Domain: {}", analysis.domain.label()))
                .font(sans_semi(13.0))
                .color(text_primary())
                .w_full()
                .truncate(),
        )
        .child(
            text(analysis.domain.guidance().to_string())
                .font(sans(11.5))
                .color(text_secondary())
                .w_full(),
        );

    let mt = run.memtest.as_ref().or(run.summary.memtest86plus.as_ref());
    let memtest_col = if let Some(mt) = mt {
        col()
            .grow(1.0)
            .min_w(0.0)
            .clip_x()
            .pl(16.0)
            .gap(8.0)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .justify_between()
                    .center_y()
                    .gap(8.0)
                    .child(
                        text("Bare-Metal MemTest86+")
                            .font(sans_semi(13.0))
                            .color(text_primary())
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(status_badge(&mt.status)),
            )
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(16.0)
                    .child(kv_item("PASSES", format!("{}", mt.passes_completed)).grow(1.0))
                    .child(kv_item("ERRORS", format!("{}", mt.error_count)).grow(1.0))
                    .child(kv_item("ELAPSED", format_duration(mt.elapsed_secs)).grow(1.0)),
            )
            .child(
                text(if mt.error_count > 0 {
                    format!(
                        "Failing range: {} .. {}",
                        non_blank(&mt.first_err_addr, "n/a"),
                        non_blank(&mt.last_err_addr, "n/a")
                    )
                } else {
                    non_blank(
                        &mt.detail,
                        "All bare-metal passes completed with zero errors.",
                    )
                    .to_string()
                })
                .font(mono(11.0))
                .color(if mt.error_count > 0 {
                    danger()
                } else {
                    text_secondary()
                })
                .w_full()
                .truncate(),
            )
    } else {
        col()
            .grow(1.0)
            .min_w(0.0)
            .clip_x()
            .pl(16.0)
            .gap(6.0)
            .child(
                text("Bare-Metal MemTest86+")
                    .font(sans_semi(13.0))
                    .color(text_primary()),
            )
            .child(
                text("No MemTest86+ NVRAM result recorded for this run.")
                    .font(sans(11.5))
                    .color(text_secondary())
                    .w_full(),
            )
    };

    row()
        .w_full()
        .min_w(0.0)
        .child(fault_col)
        .child(v_divider())
        .child(memtest_col)
}

fn telemetry_chart_section(samples: &[HeartbeatSample]) -> El {
    let peak_temp = samples
        .iter()
        .filter_map(|s| s.max_temp_c)
        .fold(0.0f32, f32::max);
    let max_ce = samples.iter().map(|s| s.edac_ce).max().unwrap_or(0);
    let max_ue = samples.iter().map(|s| s.edac_ue).max().unwrap_or(0);

    let header = row()
        .w_full()
        .min_w(0.0)
        .justify_between()
        .center_y()
        .gap(10.0)
        .child(
            section_title(
                "Temperature & EDAC Telemetry",
                Some("Max package temperature (°C) and EDAC CE/UE transitions across stages."),
            )
            .grow(1.0),
        )
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(pill(
                    if peak_temp > 0.0 {
                        format!("Peak {peak_temp:.1} °C")
                    } else {
                        "No temp data".into()
                    },
                    accent(),
                    bg_selected(),
                ))
                .child(pill(format!("CE: {max_ce}"), warn(), warn_bg()))
                .child(pill(
                    format!("UE: {max_ue}"),
                    if max_ue > 0 { danger() } else { success() },
                    if max_ue > 0 {
                        danger_bg()
                    } else {
                        success_bg()
                    },
                )),
        );

    if samples.len() < 2 {
        return col().w_full().min_w(0.0).gap(10.0).child(header).child(
            row()
                .w_full()
                .h(110.0)
                .radius(8.0)
                .fill(bg_input())
                .border(1.0, border_subtle())
                .center()
                .child(
                    text("Not enough heartbeat.log samples to plot a temperature curve.")
                        .font(sans(12.0))
                        .color(text_muted()),
                ),
        );
    }

    let chart_w = 720.0f32;
    let chart_h = 160.0f32;
    let pad_top = 14.0f32;
    let pad_bottom = 16.0f32;
    let plot_h = chart_h - pad_top - pad_bottom;

    let min_t = 30.0f32;
    let max_t = (peak_temp + 10.0).clamp(90.0, 115.0);

    let mut shape = Shape::new();

    for frac in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
        let y = pad_top + plot_h * frac;
        shape = shape.line([0.0, y], [chart_w, y], 1.0, LineCap::Butt, border_subtle());
    }

    let n = samples.len();
    let mut line_pts: Vec<[f32; 2]> = Vec::with_capacity(n);
    for (i, sample) in samples.iter().enumerate() {
        let x = i as f32 * chart_w / (n - 1) as f32;
        let temp = sample.max_temp_c.unwrap_or(min_t).clamp(min_t, max_t);
        let norm = (temp - min_t) / (max_t - min_t);
        let y = pad_top + plot_h * (1.0 - norm);
        line_pts.push([x, y]);
    }

    let mut area_pts = Vec::with_capacity(n + 2);
    area_pts.push([0.0, pad_top + plot_h]);
    area_pts.extend_from_slice(&line_pts);
    area_pts.push([chart_w, pad_top + plot_h]);

    shape = shape
        .fill(area_pts, accent().alpha(0.16))
        .stroke(line_pts.clone(), 2.4, accent());

    let mut prev_stage = "";
    let mut prev_ce = 0u64;
    let mut prev_ue = 0u64;
    for (i, sample) in samples.iter().enumerate() {
        let [x, y] = line_pts[i];
        if i > 0 && sample.stage != prev_stage {
            shape = shape.line(
                [x, pad_top],
                [x, pad_top + plot_h],
                1.0,
                LineCap::Butt,
                purple().alpha(0.35),
            );
        }
        prev_stage = &sample.stage;

        if sample.edac_ue > prev_ue {
            shape = shape.line(
                [x, pad_top],
                [x, pad_top + plot_h],
                2.0,
                LineCap::Butt,
                danger().alpha(0.75),
            );
            shape = shape.line([x, y - 5.0], [x, y + 5.0], 7.0, LineCap::Round, danger());
        } else if sample.edac_ce > prev_ce {
            shape = shape.line(
                [x, y],
                [x, pad_top + plot_h],
                1.5,
                LineCap::Butt,
                warn().alpha(0.55),
            );
            shape = shape.line([x, y - 4.0], [x, y + 4.0], 6.0, LineCap::Round, warn());
        }
        prev_ce = sample.edac_ce;
        prev_ue = sample.edac_ue;
    }

    shape = shape.view_box(chart_w, chart_h);

    let y_labels = col()
        .w(40.0)
        .h(chart_h)
        .justify_between()
        .py(8.0)
        .child(
            text(format!("{max_t:.0}°C"))
                .font(mono(10.0))
                .color(text_muted()),
        )
        .child(
            text(format!("{:.0}°C", (min_t + max_t) * 0.5))
                .font(mono(10.0))
                .color(text_muted()),
        )
        .child(
            text(format!("{min_t:.0}°C"))
                .font(mono(10.0))
                .color(text_muted()),
        );

    let mut stage_names: Vec<&str> = Vec::new();
    for sample in samples {
        if stage_names.last().copied() != Some(sample.stage.as_str()) {
            stage_names.push(sample.stage.as_str());
        }
    }
    let mut stage_bar = row().w_full().min_w(0.0).pl(46.0).gap(8.0);
    for st in stage_names {
        stage_bar = stage_bar.child(
            text(st.to_string())
                .font(mono(10.0))
                .color(text_secondary())
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    }

    col().w_full().min_w(0.0).gap(10.0).child(header).child(
        col()
            .w_full()
            .min_w(0.0)
            .clip_x()
            .padding(12.0)
            .radius(8.0)
            .fill(bg_input())
            .border(1.0, border_subtle())
            .gap(6.0)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(6.0)
                    .center_y()
                    .child(y_labels)
                    .child(canvas(shape).grow(1.0).min_w(0.0).h(chart_h)),
            )
            .child(stage_bar),
    )
}

fn stages_table_section(run: &RunReport) -> El {
    let mut table = col().w_full().min_w(0.0).child(
        row()
            .w_full()
            .min_w(0.0)
            .py(5.0)
            .gap(8.0)
            .child(
                text("STAGE")
                    .font(sans_semi(10.0))
                    .color(text_muted())
                    .w(132.0)
                    .truncate(),
            )
            .child(
                text("STATUS")
                    .font(sans_semi(10.0))
                    .color(text_muted())
                    .w(78.0)
                    .truncate(),
            )
            .child(
                text("DURATION")
                    .font(sans_semi(10.0))
                    .color(text_muted())
                    .w(68.0)
                    .truncate(),
            )
            .child(
                text("EXIT")
                    .font(sans_semi(10.0))
                    .color(text_muted())
                    .w(40.0)
                    .truncate(),
            )
            .child(
                text("DETAIL")
                    .font(sans_semi(10.0))
                    .color(text_muted())
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            ),
    );

    for (idx, st) in run.summary.stages.iter().enumerate() {
        table = table.child(h_divider()).child(
            row()
                .key(format!("stage-row-{idx}"))
                .w_full()
                .min_w(0.0)
                .py(7.0)
                .gap(8.0)
                .center_y()
                .child(
                    text(st.name.clone())
                        .font(mono_semi(11.5))
                        .color(text_primary())
                        .w(132.0)
                        .truncate(),
                )
                .child(row().w(78.0).child(status_badge(&st.status)))
                .child(
                    text(format_duration(st.duration_secs))
                        .font(mono(11.0))
                        .color(text_secondary())
                        .w(68.0)
                        .truncate(),
                )
                .child(
                    text(format!("{}", st.exit_code))
                        .font(mono(11.0))
                        .color(if st.exit_code == 0 {
                            text_secondary()
                        } else {
                            danger()
                        })
                        .w(40.0)
                        .truncate(),
                )
                .child(
                    text(non_blank(&st.detail, "-").to_string())
                        .font(sans(11.5))
                        .color(text_secondary())
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }

    col()
        .w_full()
        .min_w(0.0)
        .clip_x()
        .gap(8.0)
        .child(section_title(
            "Per-Stage Stress Results",
            Some("Linux stress suite outcomes recorded in summary.json."),
        ))
        .child(table)
}

fn logs_viewer_section(run: &RunReport, expanded: bool, selection: LogSelection) -> El {
    let mut tabs = row().w_full().min_w(0.0).gap(6.0).wrap().child(log_tab(
        "log-tab-report",
        "REPORT.txt",
        selection == LogSelection::ReportTxt,
        |s| {
            s.log_selection = LogSelection::ReportTxt;
            s.log_expanded = true;
        },
    ));

    for (idx, (name, _)) in run.stage_logs.iter().enumerate() {
        let active = selection == LogSelection::Stage(idx);
        tabs = tabs.child(
            row()
                .key(format!("log-tab-stage-{idx}"))
                .px(10.0)
                .py(5.0)
                .radius(6.0)
                .fill(if active {
                    accent_solid()
                } else {
                    bg_surface_alt()
                })
                .border(1.0, if active { accent() } else { border_subtle() })
                .on_press(move |s: &mut AppState| {
                    s.log_selection = LogSelection::Stage(idx);
                    s.log_expanded = true;
                })
                .child(text(name.clone()).font(mono_med(11.0)).color(if active {
                    bg_app()
                } else {
                    text_secondary()
                })),
        );
    }

    let mut c = col().w_full().min_w(0.0).clip_x().gap(10.0).child(
        row()
            .w_full()
            .min_w(0.0)
            .justify_between()
            .center_y()
            .gap(10.0)
            .child(
                section_title(
                    "REPORT.txt & Stage Logs",
                    Some("Inspect the combined summary or individual stress tool logs."),
                )
                .grow(1.0),
            )
            .child(secondary_button(
                "toggle-log-viewer",
                if expanded { "Collapse" } else { "Expand" },
                false,
                |s: &mut AppState| s.log_expanded = !s.log_expanded,
            )),
    );

    if expanded {
        let log_body = match selection {
            LogSelection::ReportTxt => run
                .report_txt
                .clone()
                .unwrap_or_else(|| "REPORT.txt not present in this run directory.".into()),
            LogSelection::Stage(idx) => run
                .stage_logs
                .get(idx)
                .map(|(_, body)| body.clone())
                .unwrap_or_else(|| "Stage log not available.".into()),
        };

        c = c.child(tabs).child(
            col()
                .w_full()
                .min_w(0.0)
                .clip_x()
                .padding(12.0)
                .radius(8.0)
                .fill(bg_input())
                .border(1.0, border_strong())
                .child(
                    text(log_body)
                        .font(mono(11.5).lh(17.0))
                        .color(text_primary())
                        .w_full(),
                ),
        );
    }

    c
}

fn log_tab(
    key: &'static str,
    label: &'static str,
    active: bool,
    on_press: fn(&mut AppState),
) -> El {
    row()
        .key(key)
        .px(10.0)
        .py(5.0)
        .radius(6.0)
        .fill(if active {
            accent_solid()
        } else {
            bg_surface_alt()
        })
        .border(1.0, if active { accent() } else { border_subtle() })
        .on_press(on_press)
        .child(text(label).font(mono_med(11.0)).color(if active {
            bg_app()
        } else {
            text_secondary()
        }))
}

fn format_board(report: &MachineReport) -> String {
    let m = &report.machine;
    let joined = [m.board_vendor.as_str(), m.board_name.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if joined.is_empty() {
        non_blank(&m.product_name, "Unknown Board").to_string()
    } else {
        joined
    }
}

fn format_duration(secs: u64) -> String {
    if secs == 0 {
        return "0s".into();
    }
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

fn non_blank<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.trim().is_empty() {
        fallback
    } else {
        value
    }
}
