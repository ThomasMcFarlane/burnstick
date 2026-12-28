use crate::state::AppState;
use crate::theme::{
    accent, bg_selected, bg_surface, border_subtle, danger, danger_bg, h_divider, kv_item, mono,
    pill, primary_button, sans, sans_med, sans_semi, secondary_button, section_title, success,
    success_bg, text_muted, text_primary, text_secondary, warn, warn_bg, wrapped_banner,
    wrapped_text,
};
use burnstick::updater::{expected_asset_name, ReleaseChannel, TargetKind};
use rune::{col, row, text, El, ScrollSpec};

#[derive(Debug, Clone, PartialEq, Eq)]
enum NoteBlock {
    Heading(String),
    Bullet(String),
    Labeled { label: String, value: String },
    Paragraph(String),
}

fn clean_inline_markdown(input: &str) -> String {
    // Expand [label](url) -> label (unless label is empty, then url).
    let mut link_cleaned = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open_bracket) = rest.find('[') {
        link_cleaned.push_str(&rest[..open_bracket]);
        let after_open = &rest[open_bracket + 1..];
        if let Some(close_bracket) = after_open.find("](") {
            let label = &after_open[..close_bracket];
            let after_mid = &after_open[close_bracket + 2..];
            if let Some(close_paren) = after_mid.find(')') {
                let url = &after_mid[..close_paren];
                if label.trim().is_empty() {
                    link_cleaned.push_str(url.trim());
                } else {
                    link_cleaned.push_str(label.trim());
                }
                rest = &after_mid[close_paren + 1..];
                continue;
            }
        }
        link_cleaned.push('[');
        rest = after_open;
    }
    link_cleaned.push_str(rest);

    // Strip paired bold/code/italic markers so raw ** / __ / ` do not leak into the UI.
    let stripped = link_cleaned
        .replace("**", "")
        .replace("__", "")
        .replace('`', "");
    stripped.trim().to_string()
}

fn parse_release_notes_blocks(markdown: &str) -> Vec<NoteBlock> {
    let mut blocks = Vec::new();
    for raw_line in markdown.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('#') {
            let heading = clean_inline_markdown(rest.trim_start_matches('#').trim());
            if !heading.is_empty() {
                blocks.push(NoteBlock::Heading(heading));
            }
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("• "))
        {
            let bullet = clean_inline_markdown(rest);
            if !bullet.is_empty() {
                blocks.push(NoteBlock::Bullet(bullet));
            }
            continue;
        }
        // Detect "**Label**: value" (such as "**Full Changelog**: https://...")
        if let Some(after_open) = trimmed.strip_prefix("**") {
            if let Some((label, after_close)) = after_open.split_once("**") {
                if let Some(value) = after_close.trim_start().strip_prefix(':') {
                    let clean_label = label.trim().to_string();
                    let clean_value = clean_inline_markdown(value);
                    if !clean_label.is_empty() && !clean_value.is_empty() {
                        blocks.push(NoteBlock::Labeled {
                            label: clean_label,
                            value: clean_value,
                        });
                        continue;
                    }
                }
            }
        }
        let para = clean_inline_markdown(trimmed);
        if !para.is_empty() {
            blocks.push(NoteBlock::Paragraph(para));
        }
    }
    blocks
}

fn render_release_notes(markdown: &str) -> El {
    let blocks = parse_release_notes_blocks(markdown);
    if blocks.is_empty() {
        return wrapped_text(
            "No release notes were published for this release.",
            sans(12.5).lh(18.0),
            text_secondary(),
        );
    }

    let mut list = col().w_full().min_w(0.0).clip_x().gap(6.0);
    for block in blocks {
        match block {
            NoteBlock::Heading(title) => {
                list = list.child(col().w_full().min_w(0.0).pt(4.0).child(wrapped_text(
                    title,
                    sans_semi(13.0).lh(18.0),
                    text_primary(),
                )));
            }
            NoteBlock::Bullet(item) => {
                list = list.child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .clip_x()
                        .gap(8.0)
                        .pl(4.0)
                        .child(text("•").font(sans_semi(12.5)).color(accent()))
                        .child(
                            col()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0)
                                .clip_x()
                                .child(wrapped_text(item, sans(12.5).lh(18.0), text_secondary())),
                        ),
                );
            }
            NoteBlock::Labeled { label, value } => {
                list = list.child(
                    col()
                        .w_full()
                        .min_w(0.0)
                        .clip_x()
                        .pt(4.0)
                        .gap(2.0)
                        .child(wrapped_text(
                            format!("{label}:"),
                            sans_semi(12.0).lh(16.0),
                            text_primary(),
                        ))
                        .child(wrapped_text(value, mono(11.5).lh(17.0), text_secondary())),
                );
            }
            NoteBlock::Paragraph(para) => {
                list = list.child(wrapped_text(para, sans(12.5).lh(18.0), text_secondary()));
            }
        }
    }
    list
}

fn channel_tab(key: &'static str, label: &str, active: bool, channel: ReleaseChannel) -> El {
    row()
        .key(key)
        .role("tab")
        .focusable(true)
        .px(12.0)
        .h(26.0)
        .radius(6.0)
        .center()
        .fill(if active { bg_selected() } else { bg_surface() })
        .border(
            1.0,
            if active {
                accent().alpha(0.45)
            } else {
                border_subtle()
            },
        )
        .on_press(move |s: &mut AppState| s.set_update_channel(channel))
        .child(
            text(label.to_string())
                .font(sans_med(11.5))
                .color(if active { accent() } else { text_secondary() }),
        )
}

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
                    "Automatically checks GitHub Releases and installs SHA-256 verified Stable or Canary builds.",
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

    let channel_picker = row()
        .key("updates-channel-picker")
        .center_y()
        .gap(6.0)
        .child(channel_tab(
            "updates-channel-stable",
            "Stable",
            s.update_channel == ReleaseChannel::Stable,
            ReleaseChannel::Stable,
        ))
        .child(channel_tab(
            "updates-channel-canary",
            "Canary",
            s.update_channel == ReleaseChannel::Canary,
            ReleaseChannel::Canary,
        ));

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
                .gap(24.0)
                .center_y()
                .child(kv_item("CURRENT VERSION", current_ver))
                .child(kv_item("PLATFORM PACKAGE", target_asset)),
        )
        .child(
            row()
                .center_y()
                .gap(10.0)
                .child(channel_picker)
                .child(secondary_button(
                    "updates-check-btn",
                    if s.update_checking {
                        "Checking..."
                    } else {
                        "Check for Updates"
                    },
                    busy,
                    |s: &mut AppState| s.start_check_updates(),
                )),
        );

    let mut content = col()
        .key("updates-screen")
        .w_full()
        .max_w(760.0)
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
        } else if info.is_different_version() {
            pill("SWITCH CHANNEL", warn(), warn_bg())
        } else {
            pill("UP TO DATE", success(), success_bg())
        };

        let mut badges = row().center_y().gap(8.0);
        if info.is_prerelease {
            badges = badges.child(pill("CANARY", warn(), warn_bg()));
        }
        badges = badges.child(status_pill);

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
                        text(format!(
                            "Latest {} Release: v{}",
                            info.channel.label(),
                            info.latest_version
                        ))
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
            .child(badges);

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

        let notes_section = col()
            .w_full()
            .min_w(0.0)
            .clip_x()
            .gap(8.0)
            .child(section_title("Release Notes", None))
            .child(render_release_notes(&info.release_notes));

        let can_install = info.can_install();
        let install_disabled = !can_install || busy;
        let install_btn_label = if s.update_installing {
            "Installing...".to_string()
        } else if info.update_available {
            "Download & Install Update".to_string()
        } else if info.is_different_version() {
            format!(
                "Switch to {} (v{})",
                info.channel.label(),
                info.latest_version
            )
        } else {
            "Up to Date".to_string()
        };
        let install_hint = if info.update_available {
            "Download the verified package and install it in place."
        } else if info.is_different_version() {
            "Download and install this channel build to switch channels."
        } else {
            "You are already running the latest Burnstick release on this channel."
        };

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
                    .child(wrapped_text(install_hint, sans_med(12.0), text_secondary())),
            )
            .child(primary_button(
                "updates-install-btn",
                install_btn_label,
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
        let empty_title = if s.update_checking {
            format!("Checking {} channel...", s.update_channel.label())
        } else {
            "No update data loaded".to_string()
        };
        let empty_body = if s.update_checking {
            "Querying GitHub Releases for the latest package metadata."
        } else {
            "Click Check for Updates to retry querying GitHub Releases."
        };
        content = content.child(
            col()
                .key("updates-empty-state")
                .w_full()
                .min_w(0.0)
                .clip_x()
                .py(18.0)
                .gap(6.0)
                .child(
                    text(empty_title)
                        .font(sans_semi(14.0))
                        .color(text_primary())
                        .w_full()
                        .truncate(),
                )
                .child(wrapped_text(empty_body, sans(12.5), text_secondary())),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_github_markdown_release_notes_without_raw_tokens() {
        let md = "## What's Changed\n\
            * fix(appliance): persist `MemTest86+` NVRAM by @ThomasMcFarlane in [#35](https://github.com/ThomasMcFarlane/burnstick/pull/35)\n\
            - feat(gui): **clickable** report viewer\n\n\
            **Full Changelog**: https://github.com/ThomasMcFarlane/burnstick/compare/v0.5.0-canary.7...v0.5.0-canary.8\n";

        let blocks = parse_release_notes_blocks(md);
        assert_eq!(
            blocks,
            vec![
                NoteBlock::Heading("What's Changed".to_string()),
                NoteBlock::Bullet(
                    "fix(appliance): persist MemTest86+ NVRAM by @ThomasMcFarlane in #35"
                        .to_string()
                ),
                NoteBlock::Bullet("feat(gui): clickable report viewer".to_string()),
                NoteBlock::Labeled {
                    label: "Full Changelog".to_string(),
                    value: "https://github.com/ThomasMcFarlane/burnstick/compare/v0.5.0-canary.7...v0.5.0-canary.8".to_string(),
                },
            ]
        );
    }
}
