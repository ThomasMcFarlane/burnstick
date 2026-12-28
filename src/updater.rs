use crate::release_signing::{self, ManifestTrust};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// GitHub Releases API endpoint for the latest stable Burnstick release.
pub const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/ThomasMcFarlane/burnstick/releases/latest";

/// GitHub Releases API endpoint listing recent releases (including Canary pre-releases).
pub const GITHUB_RELEASES_API: &str =
    "https://api.github.com/repos/ThomasMcFarlane/burnstick/releases?per_page=20";

/// Non-API GitHub Atom feed listing recent releases (exempt from the 60 req/hr API rate limit).
pub const GITHUB_RELEASES_ATOM: &str = "https://github.com/ThomasMcFarlane/burnstick/releases.atom";

/// Non-API GitHub web URL that redirects to the latest stable release tag page.
pub const GITHUB_LATEST_RELEASE_WEB: &str =
    "https://github.com/ThomasMcFarlane/burnstick/releases/latest";

const GITHUB_RELEASE_TAG_BASE: &str = "https://github.com/ThomasMcFarlane/burnstick/releases/tag/";

const GITHUB_RELEASE_DOWNLOAD_BASE: &str =
    "https://github.com/ThomasMcFarlane/burnstick/releases/download/";

const MAX_FALLBACK_CANDIDATES: usize = 5;

/// Asset filename containing SHA-256 digests for release artifacts.
pub const CHECKSUMS_ASSET_NAME: &str = "SHA256SUMS.txt";

/// Apple Developer Team ID that signs Burnstick for macOS.
pub const MACOS_TEAM_ID: &str = "3HAUJ9AR87";

/// Release update channel (`Stable` or `Canary`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseChannel {
    #[default]
    Stable,
    Canary,
}

impl ReleaseChannel {
    /// Choose the default channel for a running version (`Canary` for prereleases containing `-`).
    pub fn default_for_version(version: &str) -> Self {
        if version.contains('-') {
            Self::Canary
        } else {
            Self::Stable
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Stable => "Stable",
            Self::Canary => "Canary",
        }
    }
}

/// Metadata describing an available or current Burnstick release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub tag_name: String,
    pub update_available: bool,
    #[serde(default)]
    pub channel: ReleaseChannel,
    #[serde(default)]
    pub is_prerelease: bool,
    pub release_notes: String,
    pub release_url: String,
    pub asset_name: String,
    pub asset_url: String,
    pub checksums_url: Option<String>,
}

impl UpdateInfo {
    /// Return `true` when the target release differs from the running version
    /// (including switching channels between Stable and Canary).
    pub fn is_different_version(&self) -> bool {
        normalize_version(&self.current_version) != normalize_version(&self.latest_version)
    }

    fn is_channel_switch(&self) -> bool {
        ReleaseChannel::default_for_version(&self.current_version) != self.channel
    }

    /// Return `true` when this release is an older version on the same channel.
    pub fn is_downgrade(&self) -> bool {
        self.is_different_version() && !self.update_available && !self.is_channel_switch()
    }

    /// Return `true` when this release can be installed without a downgrade override: it is newer,
    /// or the user switched channel.
    pub fn can_install(&self) -> bool {
        self.is_different_version() && !self.is_downgrade()
    }
}

/// Target binary type to check and update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Gui,
    Cli,
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

/// Parse a `major.minor.patch` semantic version string, stripping an optional leading `v`
/// and any pre-release (`-...`) or build metadata (`+...`) suffix.
pub fn parse_semver(version: &str) -> Result<(u64, u64, u64)> {
    let trimmed = version.trim();
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let core = without_v.split(['-', '+']).next().unwrap_or("").trim();

    let mut parts = core.split('.');
    let major = parts
        .next()
        .ok_or_else(|| anyhow!("invalid semver '{version}': missing major version"))?
        .parse::<u64>()
        .with_context(|| format!("invalid semver '{version}': invalid major version"))?;
    let minor = parts
        .next()
        .ok_or_else(|| anyhow!("invalid semver '{version}': missing minor version"))?
        .parse::<u64>()
        .with_context(|| format!("invalid semver '{version}': invalid minor version"))?;
    let patch = parts
        .next()
        .ok_or_else(|| anyhow!("invalid semver '{version}': missing patch version"))?
        .parse::<u64>()
        .with_context(|| format!("invalid semver '{version}': invalid patch version"))?;

    if parts.next().is_some() {
        bail!("invalid semver '{version}': expected major.minor.patch");
    }

    Ok((major, minor, patch))
}

fn normalize_version(version: &str) -> String {
    let trimmed = version.trim();
    trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed)
        .to_string()
}

fn split_prerelease(version: &str) -> Option<String> {
    let norm = normalize_version(version);
    let without_build = norm.split('+').next().unwrap_or("");
    without_build
        .split_once('-')
        .map(|(_, pre)| pre.to_string())
}

fn compare_prerelease(a: &Option<String>, b: &Option<String>) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (None, None) => Ordering::Equal,
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (Some(pa), Some(pb)) => {
            let mut ia = pa.split('.');
            let mut ib = pb.split('.');
            loop {
                match (ia.next(), ib.next()) {
                    (None, None) => return Ordering::Equal,
                    (None, Some(_)) => return Ordering::Less,
                    (Some(_), None) => return Ordering::Greater,
                    (Some(sa), Some(sb)) => {
                        let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                            (Ok(na), Ok(nb)) => na.cmp(&nb),
                            (Ok(_), Err(_)) => Ordering::Less,
                            (Err(_), Ok(_)) => Ordering::Greater,
                            (Err(_), Err(_)) => sa.cmp(sb),
                        };
                        if ord != Ordering::Equal {
                            return ord;
                        }
                    }
                }
            }
        }
    }
}

/// Return `true` when `latest` is strictly newer than `current` (including pre-release ordering).
pub fn is_newer_version(current: &str, latest: &str) -> Result<bool> {
    let current_tuple = parse_semver(current)?;
    let latest_tuple = parse_semver(latest)?;
    match latest_tuple.cmp(&current_tuple) {
        std::cmp::Ordering::Greater => Ok(true),
        std::cmp::Ordering::Less => Ok(false),
        std::cmp::Ordering::Equal => {
            let cur_pre = split_prerelease(current);
            let lat_pre = split_prerelease(latest);
            Ok(compare_prerelease(&lat_pre, &cur_pre) == std::cmp::Ordering::Greater)
        }
    }
}

/// Return the expected GitHub Release asset filename for the given target, OS, and architecture.
pub fn expected_asset_name_for(target: TargetKind, os: &str, arch: &str) -> Result<&'static str> {
    match (target, os, arch) {
        (TargetKind::Gui, "macos", "aarch64") => Ok("Burnstick-macos-aarch64.dmg"),
        (TargetKind::Gui, "macos", "x86_64") => Ok("Burnstick-macos-x86_64.dmg"),
        (TargetKind::Gui, "linux", "x86_64") => Ok("burnstick-gui-linux-x86_64"),
        (TargetKind::Gui, "windows", "x86_64") => Ok("burnstick-gui-windows-x86_64.exe"),
        (TargetKind::Cli, "macos", "aarch64") => Ok("burnstick-macos-aarch64"),
        (TargetKind::Cli, "macos", "x86_64") => Ok("burnstick-macos-x86_64"),
        (TargetKind::Cli, "linux", "x86_64") => Ok("burnstick-linux-x86_64"),
        (TargetKind::Cli, "linux", "aarch64") => Ok("burnstick-linux-aarch64"),
        (TargetKind::Cli, "windows", "x86_64") => Ok("burnstick-windows-x86_64.exe"),
        _ => bail!("unsupported platform {os}/{arch} for {target:?} self-update"),
    }
}

/// Return the expected GitHub Release asset filename for the current host platform.
pub fn expected_asset_name(target: TargetKind) -> Result<&'static str> {
    expected_asset_name_for(target, std::env::consts::OS, std::env::consts::ARCH)
}

fn release_to_update_info(
    release: GitHubRelease,
    current_version: &str,
    channel: ReleaseChannel,
    target: TargetKind,
    os: &str,
    arch: &str,
) -> Result<UpdateInfo> {
    let latest_version = normalize_version(&release.tag_name);
    let update_available = is_newer_version(current_version, &release.tag_name)?;
    let expected_name = expected_asset_name_for(target, os, arch)?;

    let checksums_url = release
        .assets
        .iter()
        .find(|a| a.name == CHECKSUMS_ASSET_NAME)
        .map(|a| a.browser_download_url.clone());

    let asset = release
        .assets
        .into_iter()
        .find(|a| a.name == expected_name)
        .ok_or_else(|| {
            anyhow!(
                "release {} does not contain expected asset '{expected_name}'",
                release.tag_name
            )
        })?;

    Ok(UpdateInfo {
        current_version: current_version.to_string(),
        latest_version,
        tag_name: release.tag_name,
        update_available,
        channel,
        is_prerelease: release.prerelease,
        release_notes: release.body.unwrap_or_default(),
        release_url: release.html_url,
        asset_name: asset.name,
        asset_url: asset.browser_download_url,
        checksums_url,
    })
}

/// Parse GitHub Releases API JSON (single release object) into an [`UpdateInfo`].
pub fn parse_release_json(
    api_json: &str,
    current_version: &str,
    target: TargetKind,
    os: &str,
    arch: &str,
) -> Result<UpdateInfo> {
    let release: GitHubRelease =
        serde_json::from_str(api_json).context("parse Burnstick GitHub release JSON")?;
    let channel = if release.prerelease {
        ReleaseChannel::Canary
    } else {
        ReleaseChannel::Stable
    };
    release_to_update_info(release, current_version, channel, target, os, arch)
}

/// Parse GitHub Releases list API JSON and select the appropriate release for `channel`.
pub fn parse_releases_list_json(
    api_json: &str,
    current_version: &str,
    channel: ReleaseChannel,
    target: TargetKind,
    os: &str,
    arch: &str,
) -> Result<UpdateInfo> {
    let releases: Vec<GitHubRelease> =
        serde_json::from_str(api_json).context("parse Burnstick GitHub releases list JSON")?;

    let non_drafts: Vec<GitHubRelease> = releases.into_iter().filter(|r| !r.draft).collect();
    let selected = match channel {
        ReleaseChannel::Stable => non_drafts.into_iter().find(|r| !r.prerelease),
        ReleaseChannel::Canary => {
            // Prefer the newest pre-release if one exists, or the newest release overall if
            // Stable is ahead of all pre-releases.
            non_drafts.into_iter().max_by(|a, b| {
                let sa = parse_semver(&a.tag_name).unwrap_or((0, 0, 0));
                let sb = parse_semver(&b.tag_name).unwrap_or((0, 0, 0));
                sa.cmp(&sb).then_with(|| {
                    compare_prerelease(
                        &split_prerelease(&a.tag_name),
                        &split_prerelease(&b.tag_name),
                    )
                })
            })
        }
    }
    .ok_or_else(|| anyhow!("no {} release found on GitHub", channel.label()))?;

    release_to_update_info(selected, current_version, channel, target, os, arch)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AtomReleaseEntry {
    tag_name: String,
    release_url: String,
    is_prerelease: bool,
    release_notes: String,
}

fn validate_release_tag(tag: &str) -> Result<()> {
    if tag.is_empty()
        || tag.contains("..")
        || !tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
    {
        bail!("invalid release tag '{tag}'");
    }
    parse_semver(tag)?;
    Ok(())
}

fn extract_tag_from_release_url(url: &str) -> Option<String> {
    let rest = url.strip_prefix(GITHUB_RELEASE_TAG_BASE)?;
    let tag = rest.split(['?', '#', '/']).next()?;
    validate_release_tag(tag).ok()?;
    Some(tag.to_string())
}

fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(rel_end) = input[i..].find(';') {
                let entity = &input[i + 1..i + rel_end];
                let decoded = match entity {
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "amp" => Some('&'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                        u32::from_str_radix(&entity[2..], 16)
                            .ok()
                            .and_then(char::from_u32)
                    }
                    _ if entity.starts_with('#') => {
                        entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                    }
                    _ => None,
                };
                if let Some(ch) = decoded {
                    out.push(ch);
                    i += rel_end + 1;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Convert GitHub's XML-escaped HTML `<content type="html">` block from `releases.atom`
/// into clean Markdown so release notes look identical to the JSON API response.
pub fn atom_html_to_markdown(raw_content: &str) -> String {
    let html = decode_xml_entities(raw_content);
    let mut out = String::with_capacity(html.len());
    let mut rest = html.as_str();

    while !rest.is_empty() {
        if let Some(tag_start) = rest.find('<') {
            out.push_str(&rest[..tag_start]);
            let after_lt = &rest[tag_start + 1..];
            if let Some(tag_end) = after_lt.find('>') {
                let raw_tag = after_lt[..tag_end].trim();
                let lower = raw_tag.to_ascii_lowercase();
                let tag_name = lower
                    .trim_start_matches('/')
                    .split(|c: char| c.is_ascii_whitespace() || c == '/')
                    .next()
                    .unwrap_or("");
                let is_closing = lower.starts_with('/');
                match (is_closing, tag_name) {
                    (false, "h1" | "h2" | "h3" | "h4") => {
                        if !out.ends_with('\n') && !out.is_empty() {
                            out.push('\n');
                        }
                        out.push_str("## ");
                    }
                    (true, "h1" | "h2" | "h3" | "h4" | "p" | "div" | "ul" | "ol" | "li") => {
                        if !out.ends_with('\n') {
                            out.push('\n');
                        }
                    }
                    (false, "li") => {
                        if !out.ends_with('\n') && !out.is_empty() {
                            out.push('\n');
                        }
                        out.push_str("- ");
                    }
                    (false, "br") => out.push('\n'),
                    (false, "strong" | "b") | (true, "strong" | "b") => out.push_str("**"),
                    (false, "code" | "tt") | (true, "code" | "tt") => out.push('`'),
                    _ => {}
                }
                rest = &after_lt[tag_end + 1..];
            } else {
                out.push_str(&rest[tag_start..]);
                break;
            }
        } else {
            out.push_str(rest);
            break;
        }
    }

    // Normalise blank lines and trim per-line trailing whitespace.
    let mut lines = Vec::new();
    let mut prev_blank = true;
    for line in out.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !prev_blank {
                lines.push(String::new());
                prev_blank = true;
            }
        } else {
            lines.push(trimmed.to_string());
            prev_blank = false;
        }
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

fn parse_releases_atom(atom_xml: &str) -> Vec<AtomReleaseEntry> {
    let mut entries = Vec::new();
    let mut rest = atom_xml;
    while let Some(start) = rest.find("<entry>") {
        let after_start = &rest[start + "<entry>".len()..];
        let Some(end) = after_start.find("</entry>") else {
            break;
        };
        let block = &after_start[..end];
        rest = &after_start[end + "</entry>".len()..];

        // Extract href="https://github.com/ThomasMcFarlane/burnstick/releases/tag/<tag>"
        let mut release_url = None;
        let mut search = block;
        while let Some(href_pos) = search.find("href=\"") {
            let after_href = &search[href_pos + 6..];
            let Some(quote_end) = after_href.find('"') else {
                break;
            };
            let href = &after_href[..quote_end];
            if href.starts_with(GITHUB_RELEASE_TAG_BASE) {
                release_url = Some(href.to_string());
                break;
            }
            search = &after_href[quote_end + 1..];
        }
        let Some(release_url) = release_url else {
            continue;
        };
        let Some(tag_name) = extract_tag_from_release_url(&release_url) else {
            continue;
        };

        let release_notes = block
            .find("<content")
            .and_then(|pos| {
                let after = &block[pos..];
                let open_end = after.find('>')?;
                let body = &after[open_end + 1..];
                let close_pos = body.find("</content>")?;
                Some(atom_html_to_markdown(&body[..close_pos]))
            })
            .unwrap_or_default();

        let is_prerelease = split_prerelease(&tag_name).is_some();
        entries.push(AtomReleaseEntry {
            tag_name,
            release_url,
            is_prerelease,
            release_notes,
        });
    }
    entries
}

fn compare_release_tags(a: &str, b: &str) -> std::cmp::Ordering {
    let sa = parse_semver(a).unwrap_or((0, 0, 0));
    let sb = parse_semver(b).unwrap_or((0, 0, 0));
    sa.cmp(&sb)
        .then_with(|| compare_prerelease(&split_prerelease(a), &split_prerelease(b)))
}

fn build_fallback_update_info(
    tag_name: &str,
    release_notes: String,
    current_version: &str,
    channel: ReleaseChannel,
    expected_name: &str,
    fetch_text: &mut impl FnMut(&str) -> Result<String>,
) -> Result<UpdateInfo> {
    validate_release_tag(tag_name)?;
    let checksums_url = format!("{GITHUB_RELEASE_DOWNLOAD_BASE}{tag_name}/{CHECKSUMS_ASSET_NAME}");
    let sums = fetch_text(&checksums_url)?;
    parse_sha256sums(&sums, expected_name)?;

    Ok(UpdateInfo {
        current_version: current_version.to_string(),
        latest_version: normalize_version(tag_name),
        tag_name: tag_name.to_string(),
        update_available: is_newer_version(current_version, tag_name)?,
        channel,
        is_prerelease: split_prerelease(tag_name).is_some(),
        release_notes,
        release_url: format!("{GITHUB_RELEASE_TAG_BASE}{tag_name}"),
        asset_name: expected_name.to_string(),
        asset_url: format!("{GITHUB_RELEASE_DOWNLOAD_BASE}{tag_name}/{expected_name}"),
        checksums_url: Some(checksums_url),
    })
}

fn check_for_updates_fallback(
    current_version: &str,
    channel: ReleaseChannel,
    target: TargetKind,
    os: &str,
    arch: &str,
    resolve_latest_url: &mut impl FnMut(&str) -> Result<String>,
    fetch_text: &mut impl FnMut(&str) -> Result<String>,
) -> Result<UpdateInfo> {
    let expected_name = expected_asset_name_for(target, os, arch)?;
    let atom_entries = fetch_text(GITHUB_RELEASES_ATOM)
        .map(|xml| parse_releases_atom(&xml))
        .unwrap_or_default();

    if channel == ReleaseChannel::Stable {
        if let Ok(final_url) = resolve_latest_url(GITHUB_LATEST_RELEASE_WEB) {
            if let Some(tag_name) = extract_tag_from_release_url(&final_url) {
                let notes = atom_entries
                    .iter()
                    .find(|e| e.tag_name == tag_name)
                    .map(|e| e.release_notes.clone())
                    .unwrap_or_default();
                if let Ok(info) = build_fallback_update_info(
                    &tag_name,
                    notes,
                    current_version,
                    ReleaseChannel::Stable,
                    expected_name,
                    fetch_text,
                ) {
                    return Ok(info);
                }
            }
        }
    }

    let mut candidates: Vec<AtomReleaseEntry> = match channel {
        ReleaseChannel::Stable => atom_entries
            .into_iter()
            .filter(|e| !e.is_prerelease)
            .collect(),
        ReleaseChannel::Canary => atom_entries,
    };
    candidates.sort_by(|a, b| compare_release_tags(&b.tag_name, &a.tag_name));

    let mut last_err = None;
    for entry in candidates.into_iter().take(MAX_FALLBACK_CANDIDATES) {
        match build_fallback_update_info(
            &entry.tag_name,
            entry.release_notes,
            current_version,
            channel,
            expected_name,
            fetch_text,
        ) {
            Ok(info) => return Ok(info),
            Err(err) => last_err = Some(err),
        }
    }

    match last_err {
        Some(err) => Err(err),
        None => bail!(
            "no {} release found in GitHub releases feed",
            channel.label()
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn check_for_updates_with_fetchers(
    current_version: &str,
    target: TargetKind,
    channel: ReleaseChannel,
    os: &str,
    arch: &str,
    mut fetch_api_json: impl FnMut(&str) -> Result<String>,
    mut resolve_latest_url: impl FnMut(&str) -> Result<String>,
    mut fetch_text: impl FnMut(&str) -> Result<String>,
) -> Result<UpdateInfo> {
    let api_url = match channel {
        ReleaseChannel::Stable => GITHUB_LATEST_RELEASE_API,
        ReleaseChannel::Canary => GITHUB_RELEASES_API,
    };

    let api_err = match fetch_api_json(api_url) {
        Ok(body) => {
            let parsed = match channel {
                ReleaseChannel::Stable => {
                    parse_release_json(&body, current_version, target, os, arch)
                }
                ReleaseChannel::Canary => parse_releases_list_json(
                    &body,
                    current_version,
                    ReleaseChannel::Canary,
                    target,
                    os,
                    arch,
                ),
            };
            match parsed {
                Ok(info) => return Ok(info),
                Err(err) => err,
            }
        }
        Err(err) => err,
    };

    match check_for_updates_fallback(
        current_version,
        channel,
        target,
        os,
        arch,
        &mut resolve_latest_url,
        &mut fetch_text,
    ) {
        Ok(info) => Ok(info),
        Err(fallback_err) => Err(anyhow!(
            "Could not check GitHub for {} updates ({api_err}; web feed fallback also failed: {fallback_err})",
            channel.label()
        )),
    }
}

/// Query GitHub Releases for the latest Burnstick release on the given channel.
///
/// Uses the GitHub JSON API with `ETag` caching first, and automatically falls back
/// to GitHub's non-API `releases.atom` feed and direct `SHA256SUMS.txt` download URLs
/// when the unauthenticated API rate limit (HTTP 403/429) is reached.
pub fn check_for_updates_on_channel(
    target: TargetKind,
    channel: ReleaseChannel,
) -> Result<UpdateInfo> {
    check_for_updates_with_fetchers(
        env!("CARGO_PKG_VERSION"),
        target,
        channel,
        std::env::consts::OS,
        std::env::consts::ARCH,
        crate::net::get_github_json,
        crate::net::resolve_final_url,
        crate::net::get_text,
    )
}

/// Query GitHub Releases using the default channel for the running version.
pub fn check_for_updates(target: TargetKind) -> Result<UpdateInfo> {
    check_for_updates_on_channel(
        target,
        ReleaseChannel::default_for_version(env!("CARGO_PKG_VERSION")),
    )
}

/// Extract the expected lowercase SHA-256 hex digest for `asset_name` from `SHA256SUMS.txt`.
pub fn parse_sha256sums(sums_text: &str, asset_name: &str) -> Result<String> {
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        let cleaned = name.trim_start_matches('*').trim_start_matches("./");
        if cleaned == asset_name || cleaned.ends_with(&format!("/{asset_name}")) {
            if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
                bail!("invalid SHA-256 digest '{hash}' for {asset_name} in {CHECKSUMS_ASSET_NAME}");
            }
            return Ok(hash.to_ascii_lowercase());
        }
    }
    bail!("{CHECKSUMS_ASSET_NAME} does not contain an entry for {asset_name}")
}

/// Compute the lowercase hex SHA-256 digest of a file on disk.
pub fn compute_file_sha256(path: &Path) -> Result<String> {
    let mut file =
        File::open(path).with_context(|| format!("open {} for SHA-256 check", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Verify that `path` matches `expected_hex` (case-insensitive) and return the actual digest.
pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<String> {
    let actual = compute_file_sha256(path)?;
    if !actual.eq_ignore_ascii_case(expected_hex) {
        bail!(
            "SHA-256 mismatch for {}: expected {}, got {}",
            path.display(),
            expected_hex.to_ascii_lowercase(),
            actual
        );
    }
    Ok(actual)
}

fn validate_asset_filename(asset_name: &str) -> Result<()> {
    let mut components = Path::new(asset_name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => bail!("unsafe asset filename '{asset_name}'"),
    }
}

/// Download the release asset into `dest_dir` and verify it. See
/// [`download_and_verify_signed_update`].
pub fn download_and_verify_update(info: &UpdateInfo, dest_dir: &Path) -> Result<PathBuf> {
    download_and_verify_signed_update(info, dest_dir).map(|(path, _)| path)
}

/// Download the release asset into `dest_dir` and verify it against the release manifest.
///
/// A release without `SHA256SUMS.txt` is refused. When this build holds a release public key, the
/// manifest must also have a valid signature for this release tag.
pub fn download_and_verify_signed_update(
    info: &UpdateInfo,
    dest_dir: &Path,
) -> Result<(PathBuf, ManifestTrust)> {
    validate_asset_filename(&info.asset_name)?;
    let checksums_url = info.checksums_url.as_deref().ok_or_else(|| {
        anyhow!(
            "release {} has no {CHECKSUMS_ASSET_NAME}, so the update cannot be verified",
            info.tag_name
        )
    })?;
    let (manifest, trust) = release_signing::fetch_manifest(checksums_url, Some(&info.tag_name))?;
    let expected = parse_sha256sums(&manifest, &info.asset_name)?;

    fs::create_dir_all(dest_dir)
        .with_context(|| format!("create update directory {}", dest_dir.display()))?;
    let dest_path = dest_dir.join(&info.asset_name);
    let result = (|| {
        let resp = crate::net::get(&info.asset_url)?;
        let mut out = File::create(&dest_path)
            .with_context(|| format!("create downloaded asset {}", dest_path.display()))?;
        let actual = crate::net::save_body(resp, &mut out, |_| {})?;
        if !actual.eq_ignore_ascii_case(&expected) {
            bail!(
                "SHA-256 mismatch for {}: expected {expected}, got {actual}",
                info.asset_name
            );
        }
        Ok(())
    })();
    if let Err(err) = result {
        let _ = fs::remove_file(&dest_path);
        return Err(err);
    }
    Ok((dest_path, trust))
}

/// Apply a verified downloaded update for the current platform and target binary type.
pub fn apply_update(
    info: &UpdateInfo,
    downloaded_path: &Path,
    target: TargetKind,
) -> Result<String> {
    if !downloaded_path.exists() {
        bail!(
            "downloaded update file does not exist: {}",
            downloaded_path.display()
        );
    }

    #[cfg(target_os = "macos")]
    {
        if target == TargetKind::Gui
            && downloaded_path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("dmg"))
        {
            return apply_macos_dmg_update(info, downloaded_path);
        }
        verify_macos_signature(downloaded_path)?;
        apply_unix_binary_update(info, downloaded_path)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = target;
        apply_unix_binary_update(info, downloaded_path)
    }

    #[cfg(target_os = "windows")]
    {
        let _ = target;
        apply_windows_staged_update(info, downloaded_path)
    }
}

#[cfg(unix)]
fn apply_unix_binary_update(info: &UpdateInfo, downloaded_path: &Path) -> Result<String> {
    let current_exe = std::env::current_exe().context("resolve current executable path")?;
    replace_unix_executable(&current_exe, downloaded_path)?;
    Ok(format!(
        "Updated {} from {} to {} at {}.",
        info.asset_name,
        info.current_version,
        info.latest_version,
        current_exe.display()
    ))
}

/// Atomically replace `current_exe` on Unix by staging `<exe>.new` with mode `0755`
/// in the same directory and renaming it over `current_exe`.
#[cfg(unix)]
pub fn replace_unix_executable(current_exe: &Path, downloaded_path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let parent = current_exe.parent().ok_or_else(|| {
        anyhow!(
            "cannot determine parent directory for {}",
            current_exe.display()
        )
    })?;
    let file_name = current_exe
        .file_name()
        .ok_or_else(|| anyhow!("cannot determine filename for {}", current_exe.display()))?;
    let mut staged_name = file_name.to_os_string();
    staged_name.push(".new");
    let staged_path = parent.join(staged_name);

    fs::copy(downloaded_path, &staged_path).with_context(|| {
        format!(
            "stage updated executable at {} (check write permissions on {})",
            staged_path.display(),
            parent.display()
        )
    })?;

    if let Err(err) = fs::set_permissions(&staged_path, fs::Permissions::from_mode(0o755)) {
        let _ = fs::remove_file(&staged_path);
        return Err(err).with_context(|| {
            format!(
                "set executable permissions (0755) on {}",
                staged_path.display()
            )
        });
    }

    if let Err(err) = fs::rename(&staged_path, current_exe) {
        let _ = fs::remove_file(&staged_path);
        return Err(err).with_context(|| {
            format!(
                "replace executable {} with {}",
                current_exe.display(),
                staged_path.display()
            )
        });
    }

    Ok(())
}

/// Check that Apple's certificate chain, the Burnstick Team ID and the code are all intact.
#[cfg(target_os = "macos")]
fn verify_macos_signature(path: &Path) -> Result<()> {
    // The two certificate fields mark an Apple Developer ID certificate.
    let requirement = format!(
        "=anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
         and certificate leaf[field.1.2.840.113635.100.6.1.13] exists \
         and certificate leaf[subject.OU] = \"{MACOS_TEAM_ID}\""
    );
    let out = std::process::Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict", "--test-requirement"])
        .arg(&requirement)
        .arg(path)
        .output()
        .context("run codesign")?;
    if !out.status.success() {
        bail!(
            "{} is not signed by the Burnstick developer (Team ID {MACOS_TEAM_ID}): {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Move `staged` to `dest`. The old app stays at `backup` until the new one is in place, and it is
/// restored when the move fails.
#[cfg(any(target_os = "macos", test))]
fn replace_app_bundle(dest: &Path, staged: &Path, backup: &Path) -> Result<()> {
    if dest.exists() {
        // A crash during an earlier update can leave an old backup.
        if backup.exists() {
            fs::remove_dir_all(backup)
                .with_context(|| format!("remove old backup {}", backup.display()))?;
        }
        fs::rename(dest, backup).with_context(|| format!("back up {}", dest.display()))?;
    }
    if let Err(err) = fs::rename(staged, dest) {
        if backup.exists() {
            fs::rename(backup, dest).with_context(|| {
                format!(
                    "restore {} from {} after a failed update ({err})",
                    dest.display(),
                    backup.display()
                )
            })?;
        }
        return Err(err).with_context(|| format!("install {}", dest.display()));
    }
    let _ = fs::remove_dir_all(backup);
    Ok(())
}

#[cfg(target_os = "macos")]
fn apply_macos_dmg_update(info: &UpdateInfo, downloaded_path: &Path) -> Result<String> {
    use std::process::Command;

    let mount_dir = tempfile::tempdir().context("create temporary DMG mountpoint")?;
    let mount_path = mount_dir.path();

    let attach = Command::new("/usr/bin/hdiutil")
        .arg("attach")
        .arg("-nobrowse")
        .arg("-mountpoint")
        .arg(mount_path)
        .arg(downloaded_path)
        .output()
        .context("run hdiutil attach")?;

    if !attach.status.success() {
        let stderr = String::from_utf8_lossy(&attach.stderr);
        bail!("hdiutil attach failed: {}", stderr.trim());
    }

    let detach = |path: &Path| {
        let status = Command::new("/usr/bin/hdiutil")
            .arg("detach")
            .arg(path)
            .arg("-quiet")
            .status();
        if !matches!(status, Ok(s) if s.success()) {
            let _ = Command::new("/usr/bin/hdiutil")
                .arg("detach")
                .arg(path)
                .arg("-force")
                .arg("-quiet")
                .status();
        }
    };

    let src_app = mount_path.join("Burnstick.app");
    if !src_app.exists() {
        detach(mount_path);
        bail!(
            "mounted DMG {} does not contain Burnstick.app",
            downloaded_path.display()
        );
    }

    let applications_dir = Path::new("/Applications");
    let dest_app = applications_dir.join("Burnstick.app");
    let staged_app = applications_dir.join(".Burnstick.app.new");

    // Check the image before anything is copied, and never offer a rejected image to the user.
    if let Err(err) = verify_macos_signature(&src_app) {
        detach(mount_path);
        return Err(err);
    }

    let mut signature_error = false;
    let install_result: Result<()> = (|| {
        if staged_app.exists() {
            fs::remove_dir_all(&staged_app)?;
        }

        let copy = Command::new("/usr/bin/ditto")
            .arg(&src_app)
            .arg(&staged_app)
            .output()
            .context("run ditto to copy Burnstick.app")?;
        if !copy.status.success() {
            let stderr = String::from_utf8_lossy(&copy.stderr);
            bail!("ditto failed: {}", stderr.trim());
        }

        // The copy is what runs, so check it again before it replaces the old app.
        verify_macos_signature(&staged_app).inspect_err(|_| signature_error = true)?;
        replace_app_bundle(
            &dest_app,
            &staged_app,
            &applications_dir.join(".Burnstick.app.old"),
        )
    })();

    detach(mount_path);

    match install_result {
        Ok(()) => Ok(format!(
            "Installed Burnstick {} to {}. Relaunch Burnstick to use the new version.",
            info.latest_version,
            dest_app.display()
        )),
        Err(install_err) => {
            if staged_app.exists() {
                let _ = fs::remove_dir_all(&staged_app);
            }
            if signature_error {
                return Err(install_err);
            }
            let open_status = Command::new("/usr/bin/open")
                .arg(downloaded_path)
                .status()
                .context("open verified DMG in Finder")?;
            if !open_status.success() {
                return Err(install_err).context(
                    "failed to install Burnstick.app to /Applications and failed to open DMG",
                );
            }
            Ok(format!(
                "Could not write to /Applications ({install_err}). Opened verified DMG {} for manual installation of Burnstick {}.",
                downloaded_path.display(),
                info.latest_version
            ))
        }
    }
}

#[cfg(target_os = "windows")]
fn apply_windows_staged_update(info: &UpdateInfo, downloaded_path: &Path) -> Result<String> {
    let current_exe = std::env::current_exe().context("resolve current executable path")?;
    let parent = current_exe.parent().ok_or_else(|| {
        anyhow!(
            "cannot determine parent directory for {}",
            current_exe.display()
        )
    })?;
    let file_name = current_exe
        .file_name()
        .ok_or_else(|| anyhow!("cannot determine filename for {}", current_exe.display()))?;
    let mut staged_name = file_name.to_os_string();
    staged_name.push(".new");
    let staged_path = parent.join(staged_name);

    fs::copy(downloaded_path, &staged_path)
        .with_context(|| format!("stage updated executable at {}", staged_path.display()))?;

    Ok(format!(
        "Staged Burnstick {} at {}. Close Burnstick and replace {} with {} to complete the update.",
        info.latest_version,
        staged_path.display(),
        current_exe.display(),
        staged_path.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn parses_and_compares_semver_versions() {
        assert_eq!(parse_semver("0.4.0").unwrap(), (0, 4, 0));
        assert_eq!(parse_semver("v0.4.1").unwrap(), (0, 4, 1));
        assert_eq!(parse_semver("V1.2.3").unwrap(), (1, 2, 3));
        assert_eq!(parse_semver("0.10.0-rc.1").unwrap(), (0, 10, 0));

        assert!(is_newer_version("0.4.0", "0.4.1").unwrap());
        assert!(is_newer_version("0.4.0", "v0.4.1").unwrap());
        assert!(is_newer_version("0.4.1", "0.10.0").unwrap());
        assert!(is_newer_version("0.99.99", "1.0.0").unwrap());

        assert!(!is_newer_version("0.4.0", "0.4.0").unwrap());
        assert!(!is_newer_version("0.4.0", "v0.4.0").unwrap());
        assert!(!is_newer_version("0.4.1", "0.4.0").unwrap());
        assert!(!is_newer_version("0.10.0", "0.4.1").unwrap());

        assert!(is_newer_version("0.4.5", "0.5.0-canary.1").unwrap());
        assert!(is_newer_version("0.5.0-canary.1", "0.5.0-canary.2").unwrap());
        assert!(is_newer_version("0.5.0-canary.2", "0.5.0").unwrap());
        assert!(!is_newer_version("0.5.0", "0.5.0-canary.1").unwrap());
        assert!(!is_newer_version("0.5.0-canary.1", "0.5.0-canary.1").unwrap());
        assert_eq!(
            ReleaseChannel::default_for_version("0.5.0-canary.1"),
            ReleaseChannel::Canary
        );
        assert_eq!(
            ReleaseChannel::default_for_version("0.4.5"),
            ReleaseChannel::Stable
        );

        assert!(parse_semver("0.4").is_err());
        assert!(parse_semver("v0.4.0.1").is_err());
        assert!(parse_semver("not-a-version").is_err());
    }

    #[test]
    fn selects_expected_platform_assets() {
        assert_eq!(
            expected_asset_name_for(TargetKind::Gui, "macos", "aarch64").unwrap(),
            "Burnstick-macos-aarch64.dmg"
        );
        assert_eq!(
            expected_asset_name_for(TargetKind::Gui, "macos", "x86_64").unwrap(),
            "Burnstick-macos-x86_64.dmg"
        );
        assert_eq!(
            expected_asset_name_for(TargetKind::Gui, "linux", "x86_64").unwrap(),
            "burnstick-gui-linux-x86_64"
        );
        assert_eq!(
            expected_asset_name_for(TargetKind::Gui, "windows", "x86_64").unwrap(),
            "burnstick-gui-windows-x86_64.exe"
        );
        assert!(expected_asset_name_for(TargetKind::Gui, "linux", "aarch64").is_err());

        assert_eq!(
            expected_asset_name_for(TargetKind::Cli, "macos", "aarch64").unwrap(),
            "burnstick-macos-aarch64"
        );
        assert_eq!(
            expected_asset_name_for(TargetKind::Cli, "macos", "x86_64").unwrap(),
            "burnstick-macos-x86_64"
        );
        assert_eq!(
            expected_asset_name_for(TargetKind::Cli, "linux", "x86_64").unwrap(),
            "burnstick-linux-x86_64"
        );
        assert_eq!(
            expected_asset_name_for(TargetKind::Cli, "linux", "aarch64").unwrap(),
            "burnstick-linux-aarch64"
        );
        assert_eq!(
            expected_asset_name_for(TargetKind::Cli, "windows", "x86_64").unwrap(),
            "burnstick-windows-x86_64.exe"
        );
        assert!(expected_asset_name_for(TargetKind::Cli, "freebsd", "x86_64").is_err());
    }

    #[test]
    fn parses_github_release_json_for_cli_and_gui() {
        let sample_json = r#"{
            "tag_name": "v0.10.0",
            "html_url": "https://github.com/ThomasMcFarlane/burnstick/releases/tag/v0.10.0",
            "body": "Adds self-updater support.",
            "assets": [
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://example.invalid/SHA256SUMS.txt"
                },
                {
                    "name": "burnstick-linux-x86_64",
                    "browser_download_url": "https://example.invalid/burnstick-linux-x86_64"
                },
                {
                    "name": "Burnstick-macos-aarch64.dmg",
                    "browser_download_url": "https://example.invalid/Burnstick-macos-aarch64.dmg"
                }
            ]
        }"#;

        let cli_info =
            parse_release_json(sample_json, "0.4.1", TargetKind::Cli, "linux", "x86_64").unwrap();
        assert_eq!(cli_info.current_version, "0.4.1");
        assert_eq!(cli_info.latest_version, "0.10.0");
        assert_eq!(cli_info.tag_name, "v0.10.0");
        assert!(cli_info.update_available);
        assert_eq!(cli_info.release_notes, "Adds self-updater support.");
        assert_eq!(
            cli_info.release_url,
            "https://github.com/ThomasMcFarlane/burnstick/releases/tag/v0.10.0"
        );
        assert_eq!(cli_info.asset_name, "burnstick-linux-x86_64");
        assert_eq!(
            cli_info.asset_url,
            "https://example.invalid/burnstick-linux-x86_64"
        );
        assert_eq!(
            cli_info.checksums_url.as_deref(),
            Some("https://example.invalid/SHA256SUMS.txt")
        );

        let gui_info =
            parse_release_json(sample_json, "0.10.0", TargetKind::Gui, "macos", "aarch64").unwrap();
        assert!(!gui_info.update_available);
        assert_eq!(gui_info.asset_name, "Burnstick-macos-aarch64.dmg");

        assert!(
            parse_release_json(sample_json, "0.4.0", TargetKind::Cli, "windows", "x86_64").is_err()
        );
    }

    #[test]
    fn parses_sha256sums_and_verifies_files() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("burnstick-linux-x86_64");
        fs::write(&file_path, b"burnstick binary payload").unwrap();
        let actual_hash = compute_file_sha256(&file_path).unwrap();

        let sums = format!(
            "# release checksums\n\
             {upper}  burnstick-linux-x86_64\n\
             0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef *./dist/Burnstick-macos-aarch64.dmg\n",
            upper = actual_hash.to_ascii_uppercase()
        );

        let parsed = parse_sha256sums(&sums, "burnstick-linux-x86_64").unwrap();
        assert_eq!(parsed, actual_hash);

        let mac_hash = parse_sha256sums(&sums, "Burnstick-macos-aarch64.dmg").unwrap();
        assert_eq!(
            mac_hash,
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        );

        assert!(parse_sha256sums(&sums, "missing-asset").is_err());
        assert!(
            parse_sha256sums("short  burnstick-linux-x86_64\n", "burnstick-linux-x86_64").is_err()
        );

        verify_file_sha256(&file_path, &parsed).unwrap();
        verify_file_sha256(&file_path, &parsed.to_ascii_uppercase()).unwrap();
        assert!(verify_file_sha256(
            &file_path,
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"
        )
        .is_err());
    }

    fn update_info(current: &str, latest: &str, channel: ReleaseChannel) -> UpdateInfo {
        UpdateInfo {
            current_version: current.into(),
            latest_version: latest.into(),
            tag_name: format!("v{latest}"),
            update_available: is_newer_version(current, latest).unwrap(),
            channel,
            is_prerelease: latest.contains('-'),
            release_notes: String::new(),
            release_url: String::new(),
            asset_name: "burnstick-linux-x86_64".into(),
            asset_url: "https://example.invalid/burnstick-linux-x86_64".into(),
            checksums_url: None,
        }
    }

    #[test]
    fn an_update_without_a_checksum_manifest_is_refused() {
        let dir = tempdir().unwrap();
        let info = update_info("0.4.4", "0.4.5", ReleaseChannel::Stable);
        let err = download_and_verify_update(&info, dir.path()).unwrap_err();
        assert!(err.to_string().contains("cannot be verified"));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn older_releases_on_the_same_channel_are_downgrades() {
        use ReleaseChannel::{Canary, Stable};
        for (current, latest, channel, can_install, downgrade) in [
            ("0.4.5", "0.4.6", Stable, true, false),
            ("0.4.5", "0.4.5", Stable, false, false),
            ("0.4.5", "0.4.4", Stable, false, true),
            ("0.5.0-canary.2", "0.5.0-canary.1", Canary, false, true),
            // Leaving Canary for the latest Stable release is a deliberate channel switch.
            ("0.5.0-canary.2", "0.4.5", Stable, true, false),
        ] {
            let info = update_info(current, latest, channel);
            assert_eq!(info.can_install(), can_install, "{current} -> {latest}");
            assert_eq!(info.is_downgrade(), downgrade, "{current} -> {latest}");
        }
    }

    #[test]
    fn a_failed_app_swap_restores_the_old_app() {
        let dir = tempdir().unwrap();
        let [dest, staged, backup] = ["App", "App.new", "App.old"].map(|n| dir.path().join(n));
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("version"), "old").unwrap();
        fs::create_dir(&backup).unwrap();

        // The staged app is missing, so the second rename fails.
        assert!(replace_app_bundle(&dest, &staged, &backup).is_err());
        assert_eq!(fs::read(dest.join("version")).unwrap(), b"old");

        fs::create_dir(&staged).unwrap();
        fs::write(staged.join("version"), "new").unwrap();
        replace_app_bundle(&dest, &staged, &backup).unwrap();
        assert_eq!(fs::read(dest.join("version")).unwrap(), b"new");
        assert!(!backup.exists() && !staged.exists());
    }

    #[cfg(unix)]
    #[test]
    fn replaces_unix_executable_atomically() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().unwrap();
        let current_exe = dir.path().join("burnstick");
        let downloaded = dir.path().join("downloaded-burnstick");

        fs::write(&current_exe, b"old-binary").unwrap();
        fs::write(&downloaded, b"new-binary").unwrap();

        replace_unix_executable(&current_exe, &downloaded).unwrap();

        assert_eq!(fs::read(&current_exe).unwrap(), b"new-binary");
        let mode = fs::metadata(&current_exe).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
        assert!(!dir.path().join("burnstick.new").exists());
    }

    #[test]
    fn converts_atom_html_release_notes_to_clean_markdown() {
        let escaped = "&lt;h2&gt;What&#39;s Changed&lt;/h2&gt;\n\
            &lt;ul&gt;\n\
            &lt;li&gt;fix(appliance): persist &lt;code&gt;MemTest86+&lt;/code&gt; NVRAM by @ThomasMcFarlane in &lt;a href=&quot;https://github.com/ThomasMcFarlane/burnstick/pull/35&quot;&gt;#35&lt;/a&gt;&lt;/li&gt;\n\
            &lt;/ul&gt;\n\
            &lt;p&gt;&lt;strong&gt;Full Changelog&lt;/strong&gt;: &lt;a href=&quot;https://github.com/ThomasMcFarlane/burnstick/compare/v0.5.0-canary.7...v0.5.0-canary.8&quot;&gt;v0.5.0-canary.7...v0.5.0-canary.8&lt;/a&gt;&lt;/p&gt;";

        let md = atom_html_to_markdown(escaped);
        assert!(md.contains("## What's Changed"), "got: {md}");
        assert!(
            md.contains("- fix(appliance): persist `MemTest86+` NVRAM by @ThomasMcFarlane in #35"),
            "got: {md}"
        );
        assert!(
            md.contains("**Full Changelog**: v0.5.0-canary.7...v0.5.0-canary.8"),
            "got: {md}"
        );
    }

    #[test]
    fn falls_back_to_atom_feed_on_github_api_403_and_skips_unreleased_tags() {
        let sample_atom = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <link rel="alternate" type="text/html" href="https://github.com/ThomasMcFarlane/burnstick/releases/tag/v0.5.0-canary.9"/>
    <content type="html">&lt;p&gt;Tag without assets yet&lt;/p&gt;</content>
  </entry>
  <entry>
    <link rel="alternate" type="text/html" href="https://github.com/ThomasMcFarlane/burnstick/releases/tag/v0.5.0-canary.8"/>
    <content type="html">&lt;h2&gt;What&#39;s Changed&lt;/h2&gt;&lt;ul&gt;&lt;li&gt;Fix MemTest86+ NVRAM&lt;/li&gt;&lt;/ul&gt;</content>
  </entry>
  <entry>
    <link rel="alternate" type="text/html" href="https://github.com/ThomasMcFarlane/burnstick/releases/tag/../../evil"/>
    <content type="html">ignored</content>
  </entry>
</feed>"#;

        let sums = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  Burnstick-macos-aarch64.dmg\n";

        let info = check_for_updates_with_fetchers(
            "0.5.0-canary.6",
            TargetKind::Gui,
            ReleaseChannel::Canary,
            "macos",
            "aarch64",
            |_| bail!("GitHub API rate limit exceeded (HTTP 403) for {GITHUB_RELEASES_API}"),
            |_| bail!("unused for canary"),
            |url| match url {
                GITHUB_RELEASES_ATOM => Ok(sample_atom.to_string()),
                "https://github.com/ThomasMcFarlane/burnstick/releases/download/v0.5.0-canary.9/SHA256SUMS.txt" => {
                    bail!("HTTP 404 Not Found")
                }
                "https://github.com/ThomasMcFarlane/burnstick/releases/download/v0.5.0-canary.8/SHA256SUMS.txt" => {
                    Ok(sums.to_string())
                }
                other => bail!("unexpected url: {other}"),
            },
        )
        .unwrap();

        assert_eq!(info.tag_name, "v0.5.0-canary.8");
        assert_eq!(info.latest_version, "0.5.0-canary.8");
        assert!(info.update_available);
        assert!(info.is_prerelease);
        assert_eq!(info.asset_name, "Burnstick-macos-aarch64.dmg");
        assert_eq!(
            info.asset_url,
            "https://github.com/ThomasMcFarlane/burnstick/releases/download/v0.5.0-canary.8/Burnstick-macos-aarch64.dmg"
        );
        assert_eq!(
            info.checksums_url.as_deref(),
            Some("https://github.com/ThomasMcFarlane/burnstick/releases/download/v0.5.0-canary.8/SHA256SUMS.txt")
        );
        assert!(info.release_notes.contains("## What's Changed"));
        assert!(info.release_notes.contains("- Fix MemTest86+ NVRAM"));
    }

    #[test]
    fn falls_back_to_latest_redirect_for_stable_on_api_403() {
        let sums = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  burnstick-linux-x86_64\n";

        let info = check_for_updates_with_fetchers(
            "0.4.4",
            TargetKind::Cli,
            ReleaseChannel::Stable,
            "linux",
            "x86_64",
            |_| bail!("GitHub API rate limit exceeded (HTTP 403)"),
            |url| {
                assert_eq!(url, GITHUB_LATEST_RELEASE_WEB);
                Ok("https://github.com/ThomasMcFarlane/burnstick/releases/tag/v0.4.5".to_string())
            },
            |url| match url {
                GITHUB_RELEASES_ATOM => Ok(String::new()),
                "https://github.com/ThomasMcFarlane/burnstick/releases/download/v0.4.5/SHA256SUMS.txt" => {
                    Ok(sums.to_string())
                }
                other => bail!("unexpected url: {other}"),
            },
        )
        .unwrap();

        assert_eq!(info.tag_name, "v0.4.5");
        assert_eq!(info.channel, ReleaseChannel::Stable);
        assert!(!info.is_prerelease);
        assert!(info.update_available);
    }

    #[test]
    fn reports_clear_error_when_both_api_and_fallback_fail() {
        let err = check_for_updates_with_fetchers(
            "0.5.0-canary.6",
            TargetKind::Gui,
            ReleaseChannel::Canary,
            "macos",
            "aarch64",
            |_| bail!("GitHub API rate limit exceeded (HTTP 403)"),
            |_| bail!("offline"),
            |_| bail!("DNS resolution failed"),
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("Could not check GitHub for Canary updates"),
            "got: {msg}"
        );
        assert!(msg.contains("403"), "got: {msg}");
        assert!(msg.contains("web feed fallback also failed"), "got: {msg}");
    }
}
