pub mod flash;
pub mod reconfigure;
pub mod reports;

use crate::state::{AppState, Tab};
use crate::theme::{
    sans, sans_bold, sans_med, sans_semi, ACCENT, ACCENT_SOLID, BG_APP, BG_HEADER, BG_SURFACE,
    BG_SURFACE_ALT, BORDER_SUBTLE, TEXT_PRIMARY, TEXT_SECONDARY,
};
use rune::{col, el, row, text, Cx, El};

pub fn view(s: &AppState, _cx: &mut Cx<AppState>) -> El {
    let body = match s.tab {
        Tab::Flash => flash::view(s),
        Tab::Reconfigure => reconfigure::view(s),
        Tab::Reports => reports::view(s),
    };

    col()
        .w_full()
        .h_full()
        .fill(BG_APP)
        .child(header(s))
        .child(el().w_full().h(1.0).fill(BORDER_SUBTLE))
        .child(col().w_full().grow(1.0).min_h(0.0).child(body))
}

fn header(s: &AppState) -> El {
    let brand_badge = el()
        .size(30.0, 30.0)
        .radius(8.0)
        .fill(ACCENT_SOLID)
        .center()
        .child(text("B").font(sans_bold(15.0)).color(BG_APP));

    let brand = row().center_y().gap(10.0).child(brand_badge).child(
        col()
            .gap(1.0)
            .child(
                row()
                    .center_y()
                    .gap(8.0)
                    .child(text("Burnstick").font(sans_semi(16.0)).color(TEXT_PRIMARY))
                    .child(
                        row()
                            .px(6.0)
                            .py(2.0)
                            .radius(5.0)
                            .fill(BG_SURFACE_ALT)
                            .border(1.0, BORDER_SUBTLE)
                            .child(
                                text(format!("v{}", env!("CARGO_PKG_VERSION")))
                                    .font(sans_med(10.5))
                                    .color(ACCENT),
                            ),
                    ),
            )
            .child(
                text("USB Hardware Burn-in Appliance Manager")
                    .font(sans(11.0))
                    .color(TEXT_SECONDARY),
            ),
    );

    let nav = row()
        .padding(4.0)
        .gap(4.0)
        .radius(10.0)
        .fill(BG_SURFACE)
        .border(1.0, BORDER_SUBTLE)
        .child(nav_tab(
            "tab-flash",
            "Flash USB",
            s.tab == Tab::Flash,
            |s| {
                s.tab = Tab::Flash;
            },
        ))
        .child(nav_tab(
            "tab-reconfigure",
            "Reconfigure Stick",
            s.tab == Tab::Reconfigure,
            |s| {
                s.tab = Tab::Reconfigure;
            },
        ))
        .child(nav_tab(
            "tab-reports",
            "Machines & Reports",
            s.tab == Tab::Reports,
            |s| {
                s.tab = Tab::Reports;
            },
        ));

    row()
        .w_full()
        .h(62.0)
        .px(20.0)
        .fill(BG_HEADER)
        .center_y()
        .justify_between()
        .child(brand)
        .child(nav)
}

fn nav_tab(
    key: &'static str,
    label: &'static str,
    active: bool,
    on_press: fn(&mut AppState),
) -> El {
    row()
        .key(key)
        .role("tab")
        .focusable(true)
        .px(14.0)
        .h(32.0)
        .radius(7.0)
        .center()
        .fill(if active { ACCENT_SOLID } else { BG_SURFACE })
        .on_press(on_press)
        .child(text(label).font(sans_semi(12.5)).color(if active {
            BG_APP
        } else {
            TEXT_SECONDARY
        }))
}
