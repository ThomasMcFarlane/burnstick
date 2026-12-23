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

/// Query GitHub Releases for the latest Burnstick release on the given channel.
pub fn check_for_updates_on_channel(
    target: TargetKind,
    channel: ReleaseChannel,
) -> Result<UpdateInfo> {
    let url = match channel {
        ReleaseChannel::Stable => GITHUB_LATEST_RELEASE_API,
        ReleaseChannel::Canary => GITHUB_RELEASES_API,
    };

    let body = crate::net::get_github_json(url).with_context(|| {
        format!(
            "fetch {} Burnstick release metadata from GitHub",
            channel.label()
        )
    })?;

    match channel {
        ReleaseChannel::Stable => parse_release_json(
            &body,
            env!("CARGO_PKG_VERSION"),
            target,
            std::env::consts::OS,
            std::env::consts::ARCH,
        ),
        ReleaseChannel::Canary => parse_releases_list_json(
            &body,
            env!("CARGO_PKG_VERSION"),
            ReleaseChannel::Canary,
            target,
            std::env::consts::OS,
            std::env::consts::ARCH,
        ),
    }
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
}
