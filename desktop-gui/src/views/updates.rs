use crate::state::AppState;
use crate::theme::{
    accent, bg_selected, danger, danger_bg, h_divider, kv_item, mono, pill, primary_button, sans,
    sans_med, sans_semi, secondary_button, section_title, success, success_bg, text_muted,
    text_primary, text_secondary, warn, warn_bg, wrapped_banner, wrapped_text,
};
use burnstick::updater::{expected_asset_name, TargetKind};
use rune::{col, row, text, El, ScrollSpec};

/// Self-updater view accessible from the top-right header with or without a selected drive.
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
                    text("Software Updates")
                        .font(sans_semi(20.0))
                        .color(text_primary())
                        .w_full()
                        .truncate(),
                )
                .child(wrapped_text(
                    "Check GitHub Releases and install SHA-256 verified Burnstick updates.",
                    sans(12.5),
                    text_secondary(),
                )),
        )
        .child(secondary_button(
            "updates-back-btn",
            "Back",
            false,
            |s: &mut AppState| s.showing_updates = false,
        ));

    let current_ver = format!("v{}", env!("CARGO_PKG_VERSION"));
    let target_asset = expected_asset_name(TargetKind::Gui).unwrap_or("Unsupported platform");
    let busy = s.update_checking || s.update_installing;

    let version_row = row()
        .w_full()
        .min_w(0.0)
        .justify_between()
        .center_y()
        .gap(16.0)
        .child(
            row()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(28.0)
                .center_y()
                .child(kv_item("CURRENT VERSION", current_ver))
                .child(kv_item("PLATFORM PACKAGE", target_asset)),
        )
        .child(secondary_button(
            "updates-check-btn",
            if s.update_checking {
                "Checking..."
            } else {
                "Check for Updates"
            },
            busy,
            |s: &mut AppState| s.start_check_updates(),
        ));

    let mut content = col()
        .key("updates-screen")
        .w_full()
        .max_w(720.0)
        .min_w(0.0)
        .clip_x()
        .py(32.0)
        .px(28.0)
        .gap(20.0)
        .child(header)
        .child(h_divider())
        .child(version_row)
        .child(h_divider());

    if let Some(info) = &s.update_info {
        let status_pill = if info.update_available {
            pill("UPDATE AVAILABLE", accent(), bg_selected())
        } else {
            pill("UP TO DATE", success(), success_bg())
        };

        let release_header = row()
            .w_full()
            .min_w(0.0)
            .justify_between()
            .center_y()
            .gap(12.0)
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .clip_x()
                    .gap(3.0)
                    .child(
                        text(format!("Latest Release: v{}", info.latest_version))
                            .font(sans_semi(15.0))
                            .color(text_primary())
                            .w_full()
                            .truncate(),
                    )
                    .child(
                        text(format!("Package: {}", info.asset_name))
                            .font(mono(11.5))
                            .color(text_secondary())
                            .w_full()
                            .truncate(),
                    ),
            )
            .child(status_pill);

        let sha_row = if let Some(digest) = &s.update_verified_sha256 {
            row()
                .key("updates-sha-status")
                .w_full()
                .min_w(0.0)
                .center_y()
                .gap(10.0)
                .child(pill("SHA-256 VERIFIED", success(), success_bg()))
                .child(
                    text(digest.clone())
                        .font(mono(11.0))
                        .color(text_secondary())
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                )
        } else if info.checksums_url.is_some() {
            row()
                .key("updates-sha-status")
                .w_full()
                .min_w(0.0)
                .center_y()
                .gap(10.0)
                .child(pill("SHA-256 READY", accent(), bg_selected()))
                .child(
                    text("SHA256SUMS.txt digest will be verified before installation.")
                        .font(sans(12.0))
                        .color(text_secondary())
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                )
        } else {
            row()
                .key("updates-sha-status")
                .w_full()
                .min_w(0.0)
                .center_y()
                .gap(10.0)
                .child(pill("NO CHECKSUM", warn(), warn_bg()))
                .child(
                    text("This release does not publish a SHA256SUMS.txt file.")
                        .font(sans(12.0))
                        .color(text_secondary())
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                )
        };

        let notes_body = if info.release_notes.trim().is_empty() {
            "No release notes were published for this release.".to_string()
        } else {
            info.release_notes.trim().to_string()
        };

        let notes_section = col()
            .w_full()
            .min_w(0.0)
            .clip_x()
            .gap(8.0)
            .child(section_title("Release Notes", None))
            .child(wrapped_text(
                &notes_body,
                sans(12.5).lh(18.0),
                text_secondary(),
            ));

        let install_disabled = !info.update_available || busy;
        let install_row = row()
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
                    .child(wrapped_text(
                        if info.update_available {
                            "Download the verified package and install it in place."
                        } else {
                            "You are already running the latest Burnstick release."
                        },
                        sans_med(12.0),
                        text_secondary(),
                    )),
            )
            .child(primary_button(
                "updates-install-btn",
                if s.update_installing {
                    "Installing..."
                } else {
                    "Download & Install Update"
                },
                install_disabled,
                |s: &mut AppState| s.start_install_update(),
            ));

        content = content
            .child(release_header)
            .child(sha_row)
            .child(h_divider())
            .child(notes_section)
            .child(h_divider())
            .child(install_row);
    } else {
        content = content.child(
            col()
                .key("updates-empty-state")
                .w_full()
                .min_w(0.0)
                .clip_x()
                .py(18.0)
                .gap(6.0)
                .child(
                    text("No update check run yet")
                        .font(sans_semi(14.0))
                        .color(text_primary())
                        .w_full()
                        .truncate(),
                )
                .child(wrapped_text(
                    "Click Check for Updates to query GitHub Releases for a newer Burnstick desktop build.",
                    sans(12.5),
                    text_secondary(),
                )),
        );
    }

    if let Some(err) = &s.update_error {
        content = content.child(wrapped_banner(
            Some("updates-error-banner"),
            format!("Update error: {err}"),
            danger(),
            danger_bg(),
            0.35,
        ));
    } else if let Some(msg) = &s.update_status {
        content = content.child(wrapped_banner(
            Some("updates-status-banner"),
            msg.clone(),
            success(),
            success_bg(),
            0.32,
        ));
    }

    content = content.child(wrapped_text(
        "Updates are fetched directly from GitHub Releases and verified with SHA-256 before applying.",
        sans(11.5),
        text_muted(),
    ));

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .clip_x()
        .scroll(ScrollSpec::default())
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .clip_x()
                .justify_center()
                .child(content),
        )
}
