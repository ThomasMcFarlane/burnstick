use crate::state::{AppState, LogSelection};
use crate::theme::{
    card, kv_chip, labeled_input, mono, mono_med, mono_semi, pill, primary_button, sans, sans_med,
    sans_semi, secondary_button, section_title, status_badge, ACCENT, ACCENT_SOLID, BG_APP,
    BG_INPUT, BG_SELECTED, BG_SURFACE, BG_SURFACE_ALT, BORDER_STRONG, BORDER_SUBTLE, DANGER,
    DANGER_BG, PURPLE, SUCCESS, SUCCESS_BG, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARN,
    WARN_BG,
};
use burnstick::logs::{
    analyse_run_with_memtest, build_component_history, ComponentHistory, DimmInfo, HeartbeatSample,
    MachineReport, RunReport,
};
use rune::{canvas, col, row, text, El, LineCap, ScrollSpec, Shape};
use std::collections::BTreeSet;

pub fn view(s: &AppState) -> El {
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(16.0)
        .gap(14.0)
        .child(source_bar(s))
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .gap(14.0)
                .child(left_sidebar(s))
                .child(detail_pane(s)),
        )
}

fn source_bar(s: &AppState) -> El {
    let mut bar = row()
        .w_full()
        .px(14.0)
        .py(10.0)
        .radius(10.0)
        .fill(BG_SURFACE)
        .border(1.0, BORDER_SUBTLE)
        .gap(12.0)
        .center_y()
        .child(col().grow(1.0).min_w(0.0).child(labeled_input(
            "reports-path-input",
            "BURNLOG mounted volume or raw .img path",
            "/Volumes/BURNLOG or /mnt/BURNLOG or ./burnstick.img",
            &s.burnlog_path,
            |s: &mut AppState| &mut s.burnlog_path,
        )))
        .child(row().gap(8.0).center_y().child(primary_button(
            "reports-load-btn",
            if s.reports_loading {
                "Loading..."
            } else {
                "Load Reports"
            },
            s.reports_loading,
            |s: &mut AppState| s.start_load_reports(),
        )));

    if let Some(err) = &s.reports_error {
        bar = col().w_full().gap(8.0).child(bar).child(
            row()
                .w_full()
                .px(12.0)
                .py(8.0)
                .radius(8.0)
                .fill(DANGER_BG)
                .child(
                    text(format!("Failed to load BURNLOG: {err}"))
                        .font(sans(12.0))
                        .color(DANGER),
                ),
        );
    }

    bar
}

fn left_sidebar(s: &AppState) -> El {
    col()
        .w(295.0)
        .h_full()
        .min_h(0.0)
        .gap(12.0)
        .child(machine_sidebar(s))
        .child(component_serials_card(s))
}

fn machine_sidebar(s: &AppState) -> El {
    let mut list = col().w_full().gap(8.0);
    if s.reports.is_empty() {
        list = list.child(
            col()
                .w_full()
                .padding(12.0)
                .radius(8.0)
                .fill(BG_SURFACE_ALT)
                .gap(4.0)
                .child(
                    text("No machines loaded")
                        .font(sans_semi(13.0))
                        .color(TEXT_PRIMARY),
                )
                .child(
                    text("Enter a BURNLOG volume or raw .img path above and click Load Reports.")
                        .font(sans(11.5))
                        .color(TEXT_SECONDARY),
                ),
        );
    } else {
        for (idx, report) in s.reports.iter().enumerate() {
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
                .padding(10.0)
                .radius(10.0)
                .gap(4.0)
                .fill(if selected {
                    BG_SELECTED
                } else {
                    BG_SURFACE_ALT
                })
                .border(1.0, if selected { ACCENT } else { BORDER_SUBTLE })
                .on_press(move |s: &mut AppState| {
                    s.selected_machine = idx;
                    s.selected_run = 0;
                    s.log_selection = LogSelection::ReportTxt;
                })
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .center_y()
                        .child(
                            text(report.machine.machine_hash.clone())
                                .font(mono_semi(12.5))
                                .color(ACCENT),
                        )
                        .child(status_badge(latest_status)),
                )
                .child(
                    text(board_summary)
                        .font(sans_med(12.0))
                        .color(TEXT_PRIMARY)
                        .truncate(),
                )
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .center_y()
                        .gap(6.0)
                        .child(
                            text(cpu_summary)
                                .font(sans(11.0))
                                .color(TEXT_SECONDARY)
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
                            .font(sans(10.5))
                            .color(TEXT_MUTED),
                        ),
                );
            list = list.child(item);
        }
    }

    col()
        .w_full()
        .h(215.0)
        .fill(BG_SURFACE)
        .border(1.0, BORDER_SUBTLE)
        .radius(12.0)
        .padding(12.0)
        .gap(8.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("Tested Machines")
                        .font(sans_semi(13.0))
                        .color(TEXT_PRIMARY),
                )
                .child(pill(format!("{}", s.reports.len()), ACCENT, BG_SELECTED)),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        )
}

fn component_serials_card(s: &AppState) -> El {
    let mut history = build_component_history(&s.reports);
    history.sort_by(|a, b| {
        let a_fail = a.fails > 0;
        let b_fail = b.fails > 0;
        b_fail
            .cmp(&a_fail)
            .then_with(|| component_kind_rank(&a.kind).cmp(&component_kind_rank(&b.kind)))
            .then_with(|| a.serial.cmp(&b.serial))
    });

    let mut list = col().w_full().gap(6.0);
    if history.is_empty() {
        list = list.child(
            col()
                .w_full()
                .padding(10.0)
                .radius(8.0)
                .fill(BG_SURFACE_ALT)
                .child(
                    text("No component serials recorded yet.")
                        .font(sans(11.5))
                        .color(TEXT_SECONDARY),
                ),
        );
    } else {
        for (idx, item) in history.iter().enumerate() {
            list = list.child(component_history_row(idx, item));
        }
    }

    col()
        .key("component-serials-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(BG_SURFACE)
        .border(1.0, BORDER_SUBTLE)
        .radius(12.0)
        .padding(12.0)
        .gap(8.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("Component Serials")
                        .font(sans_semi(13.0))
                        .color(TEXT_PRIMARY),
                )
                .child(pill(
                    format!("{}", history.len()),
                    PURPLE,
                    PURPLE.alpha(0.14),
                )),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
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
        format!("{} machines", unique_machines.len())
    } else {
        format!(
            "{} run{}",
            item.runs.len(),
            if item.runs.len() == 1 { "" } else { "s" }
        )
    };

    let mut counts = row().gap(4.0).center_y();
    if item.passes > 0 {
        counts = counts.child(pill(format!("{}P", item.passes), SUCCESS, SUCCESS_BG));
    }
    if item.fails > 0 {
        counts = counts.child(pill(format!("{}F", item.fails), DANGER, DANGER_BG));
    }

    col()
        .key(format!("component-serial-{idx}"))
        .w_full()
        .px(10.0)
        .py(8.0)
        .radius(8.0)
        .gap(3.0)
        .fill(BG_SURFACE_ALT)
        .border(
            1.0,
            if item.fails > 0 {
                DANGER.alpha(0.35)
            } else {
                BORDER_SUBTLE
            },
        )
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .gap(6.0)
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(
                            text(component_kind_short(&item.kind))
                                .font(sans_semi(10.0))
                                .color(TEXT_MUTED),
                        )
                        .child(
                            text(item.serial.clone())
                                .font(mono_semi(11.5))
                                .color(ACCENT)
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
                .justify_between()
                .center_y()
                .gap(6.0)
                .child(
                    text(item.label.clone())
                        .font(sans(10.5))
                        .color(TEXT_SECONDARY)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(text(machine_note).font(sans(10.0)).color(TEXT_MUTED)),
        )
}

fn detail_pane(s: &AppState) -> El {
    let Some(machine_report) = s.reports.get(s.selected_machine) else {
        return card()
            .grow(1.0)
            .h_full()
            .center()
            .child(
                text("Select a machine on the left to inspect hardware inventory, telemetry charts, and stage logs.")
                    .font(sans(13.0))
                    .color(TEXT_SECONDARY),
            );
    };

    let active_run = machine_report.runs.get(s.selected_run);

    let mut content = col()
        .w_full()
        .gap(12.0)
        .child(hardware_card(machine_report, active_run))
        .child(run_selector_bar(machine_report, s.selected_run));

    if let Some(run) = active_run {
        content = content
            .child(verdict_and_memtest_row(run))
            .child(telemetry_chart_card(&run.heartbeat))
            .child(stages_table_card(run))
            .child(logs_viewer_card(run, s.log_expanded, s.log_selection));
    }

    col()
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(content)
}

fn hardware_card(report: &MachineReport, run: Option<&RunReport>) -> El {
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
        .fill(BG_SURFACE)
        .border(1.0, BORDER_SUBTLE)
        .radius(12.0)
        .padding(12.0)
        .gap(8.0)
        .w_full()
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(section_title(
                    format!("Hardware Inventory & Serials ({})", m.machine_hash),
                    Some(&format!(
                        "First seen: {}   Last seen: {}",
                        non_blank(&m.first_seen, "n/a"),
                        non_blank(&m.last_seen, "n/a")
                    )),
                ))
                .child(pill(
                    format!("{} threads", m.cpu_cores),
                    PURPLE,
                    PURPLE.alpha(0.14),
                )),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    kv_chip("CPU", non_blank(&m.cpu_model, "Unknown"))
                        .grow(1.3)
                        .min_w(0.0),
                )
                .child(
                    kv_chip("MOTHERBOARD", format_board(report))
                        .grow(1.3)
                        .min_w(0.0),
                )
                .child(
                    kv_chip("BIOS", non_blank(&m.bios_version, "n/a"))
                        .grow(0.5)
                        .min_w(0.0),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    kv_chip("CPU SERIAL / ID", cpu_serial_display)
                        .grow(1.3)
                        .min_w(0.0),
                )
                .child(kv_chip("BOARD SERIAL", board_serial).grow(0.9).min_w(0.0))
                .child(kv_chip("MEMORY", ram_label).grow(0.8).min_w(0.0))
                .child(kv_chip("GPU", gpu).grow(1.2).min_w(0.0)),
        );

    if !dimms.is_empty() {
        c = c.child(dimms_table(dimms));
    } else if !m.dimm_serials.is_empty() {
        c = c.child(
            kv_chip("DIMM SERIALS", m.dimm_serials.join(", "))
                .w_full()
                .min_w(0.0),
        );
    }

    c
}

fn dimms_table(dimms: &[DimmInfo]) -> El {
    let mut table = col().w_full().gap(4.0).child(
        row()
            .w_full()
            .px(8.0)
            .py(2.0)
            .gap(8.0)
            .child(text("SLOT").font(sans_semi(10.0)).color(TEXT_MUTED).w(82.0))
            .child(
                text("MANUFACTURER")
                    .font(sans_semi(10.0))
                    .color(TEXT_MUTED)
                    .w(92.0),
            )
            .child(
                text("PART NUMBER")
                    .font(sans_semi(10.0))
                    .color(TEXT_MUTED)
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(text("SIZE").font(sans_semi(10.0)).color(TEXT_MUTED).w(62.0))
            .child(
                text("SPEED")
                    .font(sans_semi(10.0))
                    .color(TEXT_MUTED)
                    .w(80.0),
            )
            .child(
                text("SERIAL")
                    .font(sans_semi(10.0))
                    .color(TEXT_MUTED)
                    .w(112.0),
            ),
    );

    for (idx, d) in dimms.iter().enumerate() {
        table = table.child(
            row()
                .key(format!("dimm-row-{idx}"))
                .w_full()
                .px(8.0)
                .py(5.0)
                .radius(6.0)
                .fill(BG_SURFACE_ALT)
                .border(1.0, BORDER_SUBTLE)
                .gap(8.0)
                .center_y()
                .child(
                    text(non_blank(&d.locator, "-").to_string())
                        .font(mono_semi(11.0))
                        .color(TEXT_PRIMARY)
                        .w(82.0)
                        .truncate(),
                )
                .child(
                    text(non_blank(&d.manufacturer, "-").to_string())
                        .font(sans_med(11.0))
                        .color(TEXT_PRIMARY)
                        .w(92.0)
                        .truncate(),
                )
                .child(
                    text(non_blank(&d.part_number, "-").to_string())
                        .font(mono(11.0))
                        .color(TEXT_SECONDARY)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    text(non_blank(&d.size, "-").to_string())
                        .font(mono(11.0))
                        .color(TEXT_SECONDARY)
                        .w(62.0)
                        .truncate(),
                )
                .child(
                    text(non_blank(&d.speed, "-").to_string())
                        .font(mono(11.0))
                        .color(TEXT_SECONDARY)
                        .w(80.0)
                        .truncate(),
                )
                .child(
                    text(non_blank(&d.serial, "n/a").to_string())
                        .font(mono_semi(11.0))
                        .color(ACCENT)
                        .w(112.0)
                        .truncate(),
                ),
        );
    }

    table
}

fn run_selector_bar(report: &MachineReport, selected_run: usize) -> El {
    let mut tabs = row().w_full().gap(8.0).wrap();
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
                .py(7.0)
                .radius(8.0)
                .gap(8.0)
                .center_y()
                .fill(if active { BG_SELECTED } else { BG_SURFACE })
                .border(1.0, if active { ACCENT } else { BORDER_SUBTLE })
                .on_press(move |s: &mut AppState| {
                    s.selected_run = idx;
                    s.log_selection = LogSelection::ReportTxt;
                })
                .child(
                    text(run.run_id.clone())
                        .font(mono_semi(12.0))
                        .color(TEXT_PRIMARY),
                )
                .child(
                    text(profile.to_string())
                        .font(sans(11.5))
                        .color(TEXT_SECONDARY),
                )
                .child(status_badge(&run.summary.status)),
        );
    }
    tabs
}

fn verdict_and_memtest_row(run: &RunReport) -> El {
    let analysis = analyse_run_with_memtest(&run.summary, run.memtest.as_ref());
    let (verdict_fg, verdict_bg, verdict_label) = if analysis.passed {
        (SUCCESS, SUCCESS_BG, "COMBINED VERDICT: PASS")
    } else {
        (DANGER, DANGER_BG, "COMBINED VERDICT: FAIL")
    };

    let fault_card = col()
        .grow(1.1)
        .min_w(0.0)
        .fill(BG_SURFACE)
        .border(1.0, verdict_fg.alpha(0.35))
        .radius(12.0)
        .padding(14.0)
        .gap(8.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(pill(verdict_label, verdict_fg, verdict_bg))
                .child(
                    text(format!(
                        "EDAC CE {}  UE {}  MCE {}",
                        run.summary.edac_ce_count,
                        run.summary.edac_ue_count,
                        run.summary.mce_errors
                    ))
                    .font(mono(11.0))
                    .color(TEXT_SECONDARY),
                ),
        )
        .child(
            text(format!("Fault Domain: {}", analysis.domain.label()))
                .font(sans_semi(13.0))
                .color(TEXT_PRIMARY),
        )
        .child(
            text(analysis.domain.guidance().to_string())
                .font(sans(11.5))
                .color(TEXT_SECONDARY),
        );

    let mt = run.memtest.as_ref().or(run.summary.memtest86plus.as_ref());
    let memtest_card = if let Some(mt) = mt {
        col()
            .grow(1.0)
            .min_w(0.0)
            .fill(BG_SURFACE)
            .border(1.0, BORDER_SUBTLE)
            .radius(12.0)
            .padding(14.0)
            .gap(8.0)
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .center_y()
                    .child(
                        text("Bare-Metal MemTest86+")
                            .font(sans_semi(13.0))
                            .color(TEXT_PRIMARY),
                    )
                    .child(status_badge(&mt.status)),
            )
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .child(
                        kv_chip("PASSES", format!("{}", mt.passes_completed))
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        kv_chip("ERRORS", format!("{}", mt.error_count))
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        kv_chip("ELAPSED", format_duration(mt.elapsed_secs))
                            .grow(1.0)
                            .min_w(0.0),
                    ),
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
                .font(mono(11.5))
                .color(if mt.error_count > 0 {
                    DANGER
                } else {
                    TEXT_SECONDARY
                }),
            )
    } else {
        col()
            .grow(1.0)
            .min_w(0.0)
            .fill(BG_SURFACE)
            .border(1.0, BORDER_SUBTLE)
            .radius(12.0)
            .padding(14.0)
            .gap(6.0)
            .child(
                text("Bare-Metal MemTest86+")
                    .font(sans_semi(13.0))
                    .color(TEXT_PRIMARY),
            )
            .child(
                text("No MemTest86+ NVRAM result recorded for this run.")
                    .font(sans(11.5))
                    .color(TEXT_SECONDARY),
            )
    };

    row()
        .w_full()
        .gap(12.0)
        .child(fault_card)
        .child(memtest_card)
}

fn telemetry_chart_card(samples: &[HeartbeatSample]) -> El {
    let peak_temp = samples
        .iter()
        .filter_map(|s| s.max_temp_c)
        .fold(0.0f32, f32::max);
    let max_ce = samples.iter().map(|s| s.edac_ce).max().unwrap_or(0);
    let max_ue = samples.iter().map(|s| s.edac_ue).max().unwrap_or(0);

    let header = row()
        .w_full()
        .justify_between()
        .center_y()
        .child(section_title(
            "Temperature & EDAC Telemetry",
            Some("Max package temperature (°C) and EDAC CE/UE transitions across stages."),
        ))
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(pill(
                    if peak_temp > 0.0 {
                        format!("Peak {peak_temp:.1} °C")
                    } else {
                        "No temp data".into()
                    },
                    ACCENT,
                    BG_SELECTED,
                ))
                .child(pill(format!("CE: {max_ce}"), WARN, WARN_BG))
                .child(pill(
                    format!("UE: {max_ue}"),
                    if max_ue > 0 { DANGER } else { SUCCESS },
                    if max_ue > 0 { DANGER_BG } else { SUCCESS_BG },
                )),
        );

    if samples.len() < 2 {
        return card().w_full().child(header).child(
            row()
                .w_full()
                .h(120.0)
                .radius(9.0)
                .fill(BG_INPUT)
                .center()
                .child(
                    text("Not enough heartbeat.log samples to plot a temperature curve.")
                        .font(sans(12.0))
                        .color(TEXT_MUTED),
                ),
        );
    }

    let chart_w = 720.0f32;
    let chart_h = 165.0f32;
    let pad_top = 14.0f32;
    let pad_bottom = 16.0f32;
    let plot_h = chart_h - pad_top - pad_bottom;

    let min_t = 30.0f32;
    let max_t = (peak_temp + 10.0).clamp(90.0, 115.0);

    let mut shape = Shape::new();

    for frac in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
        let y = pad_top + plot_h * frac;
        shape = shape.line([0.0, y], [chart_w, y], 1.0, LineCap::Butt, BORDER_SUBTLE);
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
        .fill(area_pts, ACCENT.alpha(0.18))
        .stroke(line_pts.clone(), 2.4, ACCENT);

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
                PURPLE.alpha(0.35),
            );
        }
        prev_stage = &sample.stage;

        if sample.edac_ue > prev_ue {
            shape = shape.line(
                [x, pad_top],
                [x, pad_top + plot_h],
                2.0,
                LineCap::Butt,
                DANGER.alpha(0.75),
            );
            shape = shape.line([x, y - 5.0], [x, y + 5.0], 7.0, LineCap::Round, DANGER);
        } else if sample.edac_ce > prev_ce {
            shape = shape.line(
                [x, y],
                [x, pad_top + plot_h],
                1.5,
                LineCap::Butt,
                WARN.alpha(0.55),
            );
            shape = shape.line([x, y - 4.0], [x, y + 4.0], 6.0, LineCap::Round, WARN);
        }
        prev_ce = sample.edac_ce;
        prev_ue = sample.edac_ue;
    }

    shape = shape.view_box(chart_w, chart_h);

    let y_labels = col()
        .w(42.0)
        .h(chart_h)
        .justify_between()
        .py(8.0)
        .child(
            text(format!("{max_t:.0}°C"))
                .font(mono(10.5))
                .color(TEXT_MUTED),
        )
        .child(
            text(format!("{:.0}°C", (min_t + max_t) * 0.5))
                .font(mono(10.5))
                .color(TEXT_MUTED),
        )
        .child(
            text(format!("{min_t:.0}°C"))
                .font(mono(10.5))
                .color(TEXT_MUTED),
        );

    let mut stage_names: Vec<&str> = Vec::new();
    for sample in samples {
        if stage_names.last().copied() != Some(sample.stage.as_str()) {
            stage_names.push(sample.stage.as_str());
        }
    }
    let mut stage_bar = row().w_full().pl(46.0).justify_between();
    for st in stage_names {
        stage_bar = stage_bar.child(text(st.to_string()).font(mono(10.5)).color(TEXT_SECONDARY));
    }

    card().w_full().child(header).child(
        col()
            .w_full()
            .padding(10.0)
            .radius(9.0)
            .fill(BG_INPUT)
            .border(1.0, BORDER_SUBTLE)
            .gap(6.0)
            .child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(y_labels)
                    .child(canvas(shape).grow(1.0).h(chart_h)),
            )
            .child(stage_bar),
    )
}

fn stages_table_card(run: &RunReport) -> El {
    let mut table = col().w_full().gap(6.0);

    table = table.child(
        row()
            .w_full()
            .px(10.0)
            .py(5.0)
            .child(
                text("STAGE")
                    .font(sans_semi(10.5))
                    .color(TEXT_MUTED)
                    .w(150.0),
            )
            .child(
                text("STATUS")
                    .font(sans_semi(10.5))
                    .color(TEXT_MUTED)
                    .w(90.0),
            )
            .child(
                text("DURATION")
                    .font(sans_semi(10.5))
                    .color(TEXT_MUTED)
                    .w(80.0),
            )
            .child(text("EXIT").font(sans_semi(10.5)).color(TEXT_MUTED).w(48.0))
            .child(
                text("DETAIL")
                    .font(sans_semi(10.5))
                    .color(TEXT_MUTED)
                    .grow(1.0),
            ),
    );

    for (idx, st) in run.summary.stages.iter().enumerate() {
        table = table.child(
            row()
                .key(format!("stage-row-{idx}"))
                .w_full()
                .px(10.0)
                .py(7.0)
                .radius(7.0)
                .fill(BG_SURFACE_ALT)
                .center_y()
                .child(
                    text(st.name.clone())
                        .font(mono_semi(12.0))
                        .color(TEXT_PRIMARY)
                        .w(150.0),
                )
                .child(row().w(90.0).child(status_badge(&st.status)))
                .child(
                    text(format_duration(st.duration_secs))
                        .font(mono(11.5))
                        .color(TEXT_SECONDARY)
                        .w(80.0),
                )
                .child(
                    text(format!("{}", st.exit_code))
                        .font(mono(11.5))
                        .color(if st.exit_code == 0 {
                            TEXT_SECONDARY
                        } else {
                            DANGER
                        })
                        .w(48.0),
                )
                .child(
                    text(non_blank(&st.detail, "-").to_string())
                        .font(sans(11.5))
                        .color(TEXT_SECONDARY)
                        .grow(1.0)
                        .truncate(),
                ),
        );
    }

    card()
        .w_full()
        .child(section_title(
            "Per-Stage Stress Results",
            Some("Linux stress suite outcomes recorded in summary.json."),
        ))
        .child(table)
}

fn logs_viewer_card(run: &RunReport, expanded: bool, selection: LogSelection) -> El {
    let mut tabs = row().w_full().gap(6.0).wrap().child(log_tab(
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
                .fill(if active { ACCENT_SOLID } else { BG_SURFACE_ALT })
                .border(1.0, if active { ACCENT } else { BORDER_SUBTLE })
                .on_press(move |s: &mut AppState| {
                    s.log_selection = LogSelection::Stage(idx);
                    s.log_expanded = true;
                })
                .child(text(name.clone()).font(mono_med(11.5)).color(if active {
                    BG_APP
                } else {
                    TEXT_SECONDARY
                })),
        );
    }

    let mut c = card().w_full().child(
        row()
            .w_full()
            .justify_between()
            .center_y()
            .child(section_title(
                "REPORT.txt & Stage Logs",
                Some("Inspect the combined summary or individual stress tool logs."),
            ))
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
                .padding(12.0)
                .radius(8.0)
                .fill(BG_INPUT)
                .border(1.0, BORDER_STRONG)
                .child(text(log_body).font(mono(11.5).lh(17.0)).color(TEXT_PRIMARY)),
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
        .fill(if active { ACCENT_SOLID } else { BG_SURFACE_ALT })
        .border(1.0, if active { ACCENT } else { BORDER_SUBTLE })
        .on_press(on_press)
        .child(
            text(label)
                .font(mono_med(11.5))
                .color(if active { BG_APP } else { TEXT_SECONDARY }),
        )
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
