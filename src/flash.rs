use crate::config::{BurnstickConfig, Profile};
use crate::devices::is_device_removable;
use crate::gpt_fat::{
    detect_gpt_free_space, extract_burnboot_efi, install_into_gpt_free_space, patch_burnlog,
    replace_burnboot_in_place, sync_file_or_device, update_burnlog_in_place,
    MIN_GPT_FREE_SPACE_BYTES, SECTOR_SIZE,
};
use crate::ventoy::{
    fetch_and_extract_latest_ventoy, flash_unified_ventoy_disk, load_ventoy_payload_from_path,
    update_ventoy_burnstick_launcher,
};
use anyhow::{anyhow, bail, Context, Result};
use indicatif::{ProgressBar, ProgressStyle};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

pub const DEFAULT_RELEASE_REPO: &str = "https://github.com/ThomasMcFarlane/burnstick";
pub const DEFAULT_IMAGE_ASSET: &str = "burnstick-x86_64.img.zst";
const YCRUNCHER_INDEX_URL: &str = "https://www.numberworld.org/y-cruncher/";
const DEFAULT_YCRUNCHER_URL: &str =
    "https://cdn.numberworld.org/y-cruncher-downloads/y-cruncher%20v0.8.7.9547-static.tar.xz";

pub struct FlashOptions {
    pub device: PathBuf,
    pub image: Option<String>,
    pub with_ycruncher: bool,
    pub ycruncher_path: Option<PathBuf>,
    pub wipe: bool,
    pub allow_non_removable: bool,
    pub yes: bool,
    pub smoke: bool,
    pub no_ventoy: bool,
    pub ventoy_path: Option<PathBuf>,
}

/// Options for updating an existing burnstick USB drive in place without touching
/// `Ventoy` ISOs or `BURNLOG` run history.
#[derive(Debug, Clone, Default)]
pub struct ReconfigureOptions {
    /// Optional burnstick image path or URL used to replace `BURNBOOT` in place.
    pub image: Option<String>,
    /// Optional updated configuration written to `BURNLOG/burnstick.conf`.
    pub config: Option<BurnstickConfig>,
    /// Download y-cruncher locally and inject it into `BURNLOG/extras/y-cruncher`.
    pub with_ycruncher: bool,
    /// Local y-cruncher `.tar.xz` archive or Linux x86_64 ELF binary to inject.
    pub ycruncher_path: Option<PathBuf>,
    /// Remove `BURNLOG/extras/y-cruncher` if present.
    pub remove_ycruncher: bool,
    /// Allow modifying a non-removable drive or regular file.
    pub allow_non_removable: bool,
    /// Skip the interactive confirmation prompt.
    pub yes: bool,
}

/// Summary of changes applied by [`reconfigure_stick`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconfigureReport {
    pub updated_burnboot: bool,
    pub updated_config: bool,
    pub updated_ycruncher: bool,
    pub removed_ycruncher: bool,
    pub updated_ventoy_launcher: bool,
}

pub fn run_flash(opts: FlashOptions) -> Result<()> {
    let free_space_info = if opts.wipe {
        None
    } else {
        detect_gpt_free_space(&opts.device, MIN_GPT_FREE_SPACE_BYTES)
    };

    if let Some(info) = free_space_info {
        if info.has_existing_burnstick {
            println!(
                "Detected existing GPT drive on {} with {} preserved partition(s) and existing BURNBOOT/BURNLOG partitions.",
                opts.device.display(),
                info.preserved_partitions.len()
            );
            println!("Updating BURNBOOT and BURNLOG in place without wiping existing partitions (pass --wipe to overwrite the whole disk).");
        } else {
            println!(
                "Detected existing GPT drive on {} with {} preserved partition(s) and {:.1} MiB of free trailing space.",
                opts.device.display(),
                info.preserved_partitions.len(),
                info.trailing_free_bytes as f64 / (1024.0 * 1024.0)
            );
            println!("Appending BURNBOOT and BURNLOG into free GPT space without wiping existing partitions (pass --wipe to overwrite the whole disk).");
        }

        let warning_verb = if info.has_existing_burnstick {
            "This will update existing BURNBOOT and BURNLOG partitions (preserving other partitions) on"
        } else {
            "This will append BURNBOOT and BURNLOG into free GPT space (preserving existing partitions) on"
        };
        guard_device_and_confirm(
            &opts.device,
            opts.allow_non_removable,
            opts.yes,
            warning_verb,
        )?;

        let temp_img = stage_and_patch_image(&opts)?;
        let report = install_into_gpt_free_space(temp_img.path(), &opts.device)?;

        println!(
            "GPT free-space install complete ({}).",
            if report.updated_in_place {
                "updated existing BURNBOOT/BURNLOG in place"
            } else {
                "created new BURNBOOT and BURNLOG partitions"
            }
        );
        for part in &report.preserved_partitions {
            println!(
                "  Preserved partition {}: '{}' (LBA {}..{}, {:.1} MiB)",
                part.index,
                part.name,
                part.first_lba,
                part.last_lba,
                part.byte_len() as f64 / (1024.0 * 1024.0)
            );
        }
        println!(
            "  Installed partition {}: 'BURNBOOT' (LBA {}..{}, {:.1} MiB, EFI)",
            report.burnboot.index,
            report.burnboot.first_lba,
            report.burnboot.last_lba,
            report.burnboot.byte_len() as f64 / (1024.0 * 1024.0)
        );
        println!(
            "  Installed partition {}: 'BURNLOG' (LBA {}..{}, {:.1} MiB)",
            report.burnlog.index,
            report.burnlog.first_lba,
            report.burnlog.last_lba,
            report.burnlog.byte_len() as f64 / (1024.0 * 1024.0)
        );
        println!("UEFI bootloader path on BURNBOOT: \\EFI\\burnstick\\grubx64.efi (and \\EFI\\BOOT\\BOOTX64.EFI).");
        return Ok(());
    }

    if opts.wipe {
        println!(
            "Flashing whole disk {} (--wipe requested).",
            opts.device.display()
        );
    } else {
        println!(
            "Flashing whole disk {} (no existing GPT drive with >= 520 MiB of free trailing space detected).",
            opts.device.display()
        );
    }

    guard_device_and_confirm(
        &opts.device,
        opts.allow_non_removable,
        opts.yes,
        "This will erase all data on",
    )?;

    let temp_img = stage_and_patch_image(&opts)?;

    // Whole-disk flash installs unified Ventoy + Burnstick 4-partition GPT by default.
    // Disable Ventoy when --no-ventoy is passed, or during headless CI --smoke unless --ventoy-path is given.
    let use_ventoy = !opts.no_ventoy && (!opts.smoke || opts.ventoy_path.is_some());
    if use_ventoy {
        let payload = if let Some(local_ventoy) = &opts.ventoy_path {
            println!("Loading local Ventoy archive {}...", local_ventoy.display());
            load_ventoy_payload_from_path(local_ventoy)?
        } else {
            let (_rel, payload) = fetch_and_extract_latest_ventoy()?;
            payload
        };

        let report = flash_unified_ventoy_disk(temp_img.path(), &opts.device, &payload)?;
        println!(
            "Unified Ventoy + Burnstick flash complete on {}.",
            opts.device.display()
        );
        println!(
            "  Partition {}: 'Ventoy' (LBA {}..{}, {:.1} MiB)",
            report.ventoy.index,
            report.ventoy.first_lba,
            report.ventoy.last_lba,
            report.ventoy.byte_len() as f64 / (1024.0 * 1024.0)
        );
        println!(
            "  Partition {}: 'VTOYEFI' (LBA {}..{}, {:.1} MiB, EFI)",
            report.vtoyefi.index,
            report.vtoyefi.first_lba,
            report.vtoyefi.last_lba,
            report.vtoyefi.byte_len() as f64 / (1024.0 * 1024.0)
        );
        println!(
            "  Partition {}: 'BURNBOOT' (LBA {}..{}, {:.1} MiB, EFI)",
            report.burnboot.index,
            report.burnboot.first_lba,
            report.burnboot.last_lba,
            report.burnboot.byte_len() as f64 / (1024.0 * 1024.0)
        );
        println!(
            "  Partition {}: 'BURNLOG' (LBA {}..{}, {:.1} MiB)",
            report.burnlog.index,
            report.burnlog.first_lba,
            report.burnlog.last_lba,
            report.burnlog.byte_len() as f64 / (1024.0 * 1024.0)
        );
        return Ok(());
    }

    // Write raw 2-partition image to target device with progress, sync_all(), and GPT read-back verification.
    write_and_verify_device(temp_img.path(), &opts.device)?;
    println!(
        "Flash complete and GPT header verified on {}.",
        opts.device.display()
    );
    Ok(())
}

/// Update `BURNBOOT`, `burnstick.conf`, or `/extras/y-cruncher` on an existing stick in place
/// without modifying `Ventoy` ISOs or `BURNLOG` machine/run history.
pub fn reconfigure_stick(device: &Path, opts: ReconfigureOptions) -> Result<ReconfigureReport> {
    if opts.image.is_none()
        && opts.config.is_none()
        && !opts.with_ycruncher
        && opts.ycruncher_path.is_none()
        && !opts.remove_ycruncher
    {
        bail!("nothing to reconfigure: specify --image, --profile, --with-ycruncher, --ycruncher-path, or --remove-ycruncher");
    }

    if opts.remove_ycruncher && (opts.with_ycruncher || opts.ycruncher_path.is_some()) {
        bail!("cannot combine --remove-ycruncher with --with-ycruncher or --ycruncher-path");
    }

    guard_device_and_confirm(
        device,
        opts.allow_non_removable,
        opts.yes,
        "This will update Burnstick boot/config files (preserving Ventoy ISOs and BURNLOG history) on",
    )?;

    let mut report = ReconfigureReport {
        updated_burnboot: false,
        updated_config: false,
        updated_ycruncher: false,
        removed_ycruncher: false,
        updated_ventoy_launcher: false,
    };

    if let Some(image_spec) = &opts.image {
        let mut temp_img = NamedTempFile::new().context("create temporary raw image file")?;
        acquire_raw_image_spec(Some(image_spec), temp_img.as_file_mut())?;
        temp_img.as_file_mut().flush()?;

        replace_burnboot_in_place(temp_img.path(), device)?;
        report.updated_burnboot = true;

        if let Some(efi_bytes) = extract_burnboot_efi(temp_img.path())? {
            if update_ventoy_burnstick_launcher(device, &efi_bytes)? {
                report.updated_ventoy_launcher = true;
            }
        }
    }

    let ycruncher_bytes = if let Some(local_path) = &opts.ycruncher_path {
        Some(load_ycruncher_from_path(local_path)?)
    } else if opts.with_ycruncher {
        Some(download_and_extract_ycruncher(
            &resolve_latest_ycruncher_url(),
        )?)
    } else {
        None
    };

    if opts.config.is_some() || ycruncher_bytes.is_some() || opts.remove_ycruncher {
        let conf_text = opts.config.as_ref().map(|c| c.to_conf_string());
        let grub_override = opts.config.as_ref().map(|cfg| {
            format!(
                "set MEMTEST_PASSES={}\nset AUTO_REBOOT_AFTER_MEMTEST={}\n",
                cfg.memtest_passes,
                if cfg.auto_reboot_after_memtest { 1 } else { 0 }
            )
        });

        let removed = update_burnlog_in_place(
            device,
            conf_text.as_deref(),
            grub_override.as_deref(),
            ycruncher_bytes.as_deref(),
            opts.remove_ycruncher,
        )?;
        report.updated_config = opts.config.is_some();
        report.updated_ycruncher = ycruncher_bytes.is_some();
        report.removed_ycruncher = removed;
    }

    Ok(report)
}

fn guard_device_and_confirm(
    device: &Path,
    allow_non_removable: bool,
    yes: bool,
    warning_verb: &str,
) -> Result<()> {
    // 1. Guard against writing to non-removable/system drives.
    if !allow_non_removable {
        let removable = is_device_removable(device).unwrap_or(false);
        if !removable {
            bail!(
                "refusing to write to {}: device is not listed as a removable USB drive. Pass --allow-non-removable to override.",
                device.display()
            );
        }
    }

    // 2. Ask for interactive confirmation unless --yes is set.
    if !yes {
        eprint!(
            "WARNING: {warning_verb} {}. Type 'yes' to continue: ",
            device.display()
        );
        io::stderr().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        if answer.trim() != "yes" {
            bail!("aborted by user");
        }
    }
    unmount_macos_disk_if_needed(device);
    Ok(())
}

fn unmount_macos_disk_if_needed(device: &Path) {
    #[cfg(target_os = "macos")]
    {
        let raw = device.to_string_lossy();
        if raw.starts_with("/dev/disk") || raw.starts_with("/dev/rdisk") {
            let disk_arg = raw.replace("/dev/rdisk", "/dev/disk");
            let _ = std::process::Command::new("diskutil")
                .args(["unmountDisk", "force", &disk_arg])
                .status();
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = device;
    }
}

fn stage_and_patch_image(opts: &FlashOptions) -> Result<NamedTempFile> {
    // 3. Acquire a writable decompressed raw .img file in a temporary location.
    let mut temp_img = NamedTempFile::new().context("create temporary raw image file")?;
    acquire_raw_image(opts, temp_img.as_file_mut())?;
    temp_img.as_file_mut().flush()?;

    // 4. Build burnstick.conf and optional y-cruncher payload.
    let profile = if opts.smoke {
        Profile::Smoke
    } else {
        Profile::Standard
    };
    let cfg = BurnstickConfig::for_profile(profile);

    let ycruncher_bytes = if let Some(local_path) = &opts.ycruncher_path {
        Some(load_ycruncher_from_path(local_path)?)
    } else if opts.with_ycruncher {
        Some(download_and_extract_ycruncher(
            &resolve_latest_ycruncher_url(),
        )?)
    } else {
        None
    };

    // 5. Patch BURNLOG FAT32 partition directly in pure Rust.
    println!(
        "Patching BURNLOG partition with '{}' profile...",
        cfg.profile
    );
    let grub_override = format!(
        "set MEMTEST_PASSES={}\nset AUTO_REBOOT_AFTER_MEMTEST={}\n",
        cfg.memtest_passes,
        if cfg.auto_reboot_after_memtest { 1 } else { 0 }
    );
    patch_burnlog(
        temp_img.path(),
        &cfg.to_conf_string(),
        Some(&grub_override),
        ycruncher_bytes.as_deref(),
    )?;

    Ok(temp_img)
}

fn acquire_raw_image(opts: &FlashOptions, dest: &mut File) -> Result<()> {
    acquire_raw_image_spec(opts.image.as_deref(), dest)
}

fn acquire_raw_image_spec(image: Option<&str>, dest: &mut File) -> Result<()> {
    match image {
        Some(spec) if spec.starts_with("http://") || spec.starts_with("https://") => {
            println!("Downloading image from {spec}...");
            let mut tmp_dl = NamedTempFile::new()?;
            download_to_file(spec, tmp_dl.as_file_mut())?;
            tmp_dl.as_file_mut().seek(SeekFrom::Start(0))?;
            if spec.ends_with(".zst") {
                decompress_zst(tmp_dl.as_file_mut(), dest)?;
            } else {
                io::copy(tmp_dl.as_file_mut(), dest)?;
            }
            Ok(())
        }
        Some(local) => {
            let path = Path::new(local);
            let mut src =
                File::open(path).with_context(|| format!("open image {}", path.display()))?;
            if local.ends_with(".zst") {
                println!("Decompressing {}...", path.display());
                decompress_zst(&mut src, dest)?;
            } else {
                println!("Copying {} to staging file...", path.display());
                io::copy(&mut src, dest)?;
            }
            Ok(())
        }
        None => {
            let pkg_ver = env!("CARGO_PKG_VERSION");
            let base = if pkg_ver.contains('-') {
                format!("{DEFAULT_RELEASE_REPO}/releases/download/v{pkg_ver}")
            } else {
                format!("{DEFAULT_RELEASE_REPO}/releases/latest/download")
            };
            let img_url = format!("{base}/{DEFAULT_IMAGE_ASSET}");
            let sums_url = format!("{base}/SHA256SUMS.txt");

            println!("Downloading SHA256SUMS.txt from {sums_url}...");
            let sums_text = download_to_string(&sums_url)?;
            let expected_hash = find_expected_sha256(&sums_text, DEFAULT_IMAGE_ASSET)?;

            println!("Downloading {DEFAULT_IMAGE_ASSET} from {img_url}...");
            let mut tmp_zst = NamedTempFile::new()?;
            let actual_hash = download_to_file(&img_url, tmp_zst.as_file_mut())?;
            if !actual_hash.eq_ignore_ascii_case(&expected_hash) {
                bail!(
                    "SHA-256 mismatch for {DEFAULT_IMAGE_ASSET}: expected {expected_hash}, got {actual_hash}"
                );
            }
            println!("SHA-256 verified: {actual_hash}");

            tmp_zst.as_file_mut().seek(SeekFrom::Start(0))?;
            println!("Decompressing {DEFAULT_IMAGE_ASSET}...");
            decompress_zst(tmp_zst.as_file_mut(), dest)?;
            Ok(())
        }
    }
}

fn find_expected_sha256(sums_text: &str, filename: &str) -> Result<String> {
    for line in sums_text.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let Some(name) = parts.next() else { continue };
        let cleaned = name.trim_start_matches('*');
        if cleaned == filename || cleaned.ends_with(&format!("/{filename}")) {
            return Ok(hash.to_string());
        }
    }
    bail!("SHA256SUMS.txt does not contain an entry for {filename}")
}

fn download_to_string(url: &str) -> Result<String> {
    let resp = ureq::get(url)
        .call()
        .with_context(|| format!("HTTP GET {url}"))?;
    resp.into_string().context("read response text")
}

fn download_to_file(url: &str, out: &mut File) -> Result<String> {
    let resp = ureq::get(url)
        .call()
        .with_context(|| format!("HTTP GET {url}"))?;
    let total_size = resp
        .header("Content-Length")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);

    let pb = make_progress_bar(total_size);
    let mut reader = resp.into_reader();
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        pb.inc(n as u64);
    }
    pb.finish_and_clear();
    out.flush()?;
    Ok(hex::encode(hasher.finalize()))
}

fn decompress_zst(src: &mut File, dest: &mut File) -> Result<()> {
    let mut decoder =
        zstd::stream::read::Decoder::new(BufReader::new(src)).context("initialise zstd decoder")?;
    io::copy(&mut decoder, dest).context("decompress zstd image")?;
    dest.flush()?;
    Ok(())
}

/// Extract the latest Linux static `.tar.xz` download URL from the y-cruncher homepage HTML.
pub fn parse_latest_ycruncher_url(html: &str) -> Option<String> {
    let mut search_start = 0;
    while let Some(rel) = html[search_start..].find("https://") {
        let abs = search_start + rel;
        let rest = &html[abs..];
        let end = rest
            .find(['"', '\'', '<', '>', '\n', '\r'])
            .unwrap_or(rest.len());
        let candidate = &rest[..end];
        if candidate.contains("y-cruncher") && candidate.ends_with("-static.tar.xz") {
            return Some(candidate.replace(' ', "%20"));
        }
        search_start = abs + 8;
    }
    None
}

fn resolve_latest_ycruncher_url() -> String {
    if let Ok(html) = download_to_string(YCRUNCHER_INDEX_URL) {
        if let Some(url) = parse_latest_ycruncher_url(&html) {
            return url;
        }
    }
    DEFAULT_YCRUNCHER_URL.to_string()
}

fn download_and_extract_ycruncher(url: &str) -> Result<Vec<u8>> {
    println!("Downloading y-cruncher from {url}...");
    let mut tmp = NamedTempFile::new()?;
    download_to_file(url, tmp.as_file_mut())?;
    tmp.as_file_mut().seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    tmp.as_file_mut().read_to_end(&mut bytes)?;
    extract_ycruncher_bytes(&bytes, url)
}

fn load_ycruncher_from_path(path: &Path) -> Result<Vec<u8>> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let name = path.to_string_lossy();
    extract_ycruncher_bytes(&bytes, &name)
}

/// Extract the Linux x86_64 `y-cruncher` ELF binary from a `.tar.xz` archive or raw ELF file.
pub fn extract_ycruncher_bytes(data: &[u8], hint_name: &str) -> Result<Vec<u8>> {
    // Raw ELF executable magic: 0x7F 'E' 'L' 'F'
    if data.len() >= 4 && &data[0..4] == b"\x7fELF" {
        return Ok(data.to_vec());
    }

    // XZ magic: FD 37 7A 58 5A 00
    if data.len() >= 6 && &data[0..6] == b"\xFD7zXZ\x00" || hint_name.ends_with(".tar.xz") {
        let mut tar_bytes = Vec::new();
        let mut cursor = BufReader::new(Cursor::new(data));
        lzma_rs::xz_decompress(&mut cursor, &mut tar_bytes)
            .context("decompress y-cruncher .tar.xz archive")?;
        let mut archive = tar::Archive::new(Cursor::new(tar_bytes));
        for entry in archive.entries().context("read tar entries")? {
            let mut entry = entry?;
            let path = entry.path()?.to_string_lossy().to_string();
            let file_name = Path::new(&path)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            if file_name == "y-cruncher" && entry.header().entry_type().is_file() {
                let mut bin = Vec::new();
                entry.read_to_end(&mut bin)?;
                if bin.len() >= 4 && &bin[0..4] == b"\x7fELF" {
                    return Ok(bin);
                }
            }
        }
        bail!("archive does not contain a Linux ELF 'y-cruncher' binary");
    }

    Err(anyhow!(
        "unrecognised y-cruncher input '{hint_name}': expected a Linux ELF binary or .tar.xz archive"
    ))
}

fn write_and_verify_device(img_path: &Path, device_path: &Path) -> Result<()> {
    let mut src = File::open(img_path)?;
    let total_bytes = src.metadata()?.len();
    if total_bytes < SECTOR_SIZE * 2 {
        bail!("image is too small to hold a GPT header");
    }

    // Capture the expected first two sectors (protective MBR + primary GPT header).
    let mut expected_header = [0u8; 1024];
    src.read_exact(&mut expected_header)?;
    src.seek(SeekFrom::Start(0))?;

    let mut dst = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(device_path)
        .with_context(|| format!("open target device {}", device_path.display()))?;

    println!(
        "Writing {:.1} MiB to {}...",
        total_bytes as f64 / (1024.0 * 1024.0),
        device_path.display()
    );
    let pb = make_progress_bar(total_bytes);
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])?;
        pb.inc(n as u64);
    }
    pb.finish_and_clear();
    dst.flush()?;
    sync_file_or_device(&dst).context("sync target device")?;

    // Read back and verify the primary GPT header at LBA 1.
    dst.seek(SeekFrom::Start(0))?;
    let mut readback = [0u8; 1024];
    dst.read_exact(&mut readback)
        .context("read back GPT header from target device")?;
    if readback[512..1024] != expected_header[512..1024] {
        bail!(
            "GPT header read-back verification failed on {}",
            device_path.display()
        );
    }
    Ok(())
}

fn make_progress_bar(total: u64) -> ProgressBar {
    if total > 0 {
        let pb = ProgressBar::new(total);
        pb.set_style(
            ProgressStyle::with_template(
                "[{elapsed_precise}] [{bar:40.cyan/blue}] {bytes}/{total_bytes} ({bytes_per_sec})",
            )
            .unwrap()
            .progress_chars("#>-"),
        );
        pb
    } else {
        ProgressBar::new_spinner()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sha256sums_lines() {
        let text = "deadbeef00112233  burnstick-x86_64.img.zst\n\
                    cafebabe44556677 *burnstick-linux-x86_64\n";
        assert_eq!(
            find_expected_sha256(text, "burnstick-x86_64.img.zst").unwrap(),
            "deadbeef00112233"
        );
        assert_eq!(
            find_expected_sha256(text, "burnstick-linux-x86_64").unwrap(),
            "cafebabe44556677"
        );
    }

    #[test]
    fn accepts_raw_elf_ycruncher() {
        let elf = b"\x7fELF\x02\x01\x01\x00test";
        let out = extract_ycruncher_bytes(elf, "y-cruncher").unwrap();
        assert_eq!(out, elf);
    }

    #[test]
    fn reconfigure_stick_updates_boot_config_and_ycruncher_preserving_ventoy_and_history() {
        use crate::gpt_fat::{
            inspect_burnlog, test_helpers::create_synthetic_image, GptTable, SliceIo,
        };
        use crate::ventoy::{flash_unified_ventoy_disk, VentoyPayload};
        use fatfs::{FileSystem, FsOptions};
        use tempfile::tempdir;

        let dir = tempdir().unwrap();
        let src_v1 = dir.path().join("burnstick-v1.img");
        let src_v2 = dir.path().join("burnstick-v2.img");
        let stick = dir.path().join("unified-stick.img");

        create_synthetic_image(&src_v1).unwrap();
        create_synthetic_image(&src_v2).unwrap();

        // Populate distinct EFI binaries in v1 and v2 BURNBOOT.
        for (img_path, efi_bytes) in [
            (&src_v1, b"MZ\x90\x00BURNSTICK_EFI_V1".as_slice()),
            (&src_v2, b"MZ\x90\x00BURNSTICK_EFI_V2_UPDATED".as_slice()),
        ] {
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(img_path)
                .unwrap();
            let gpt = GptTable::read_from(&mut f).unwrap();
            let boot = gpt.find_by_name("BURNBOOT").unwrap().clone();
            let slice = SliceIo::new(&mut f, boot.byte_offset(), boot.byte_len()).unwrap();
            let fs = FileSystem::new(slice, FsOptions::new()).unwrap();
            {
                let efi = fs.root_dir().create_dir("EFI").unwrap();
                let bs = efi.create_dir("burnstick").unwrap();
                let mut ef = bs.create_file("grubx64.efi").unwrap();
                ef.write_all(efi_bytes).unwrap();
            }
            fs.unmount().unwrap();
        }

        let initial_cfg = BurnstickConfig::for_profile(Profile::Quick);
        patch_burnlog(&src_v1, &initial_cfg.to_conf_string(), None, None).unwrap();

        {
            let f = File::create(&stick).unwrap();
            f.set_len(128 * 1024 * 1024).unwrap();
        }
        let payload = VentoyPayload {
            boot_img: vec![0x90u8; 512],
            core_img: None,
            vtoyefi_img: vec![0x42u8; 2 * 1024 * 1024],
        };
        flash_unified_ventoy_disk(&src_v1, &stick, &payload).unwrap();

        // Plant a user ISO on Ventoy and a historical run file in BURNLOG.
        let iso_data = b"FAKE_LINUX_ISO_CONTENT_MUST_SURVIVE";
        let history_data = b"{\"run_id\":\"20261210T010000Z\",\"status\":\"PASS\"}";
        {
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&stick)
                .unwrap();
            let gpt = GptTable::read_from(&mut f).unwrap();

            let ventoy = gpt.find_by_name("Ventoy").unwrap().clone();
            {
                let slice = SliceIo::new(&mut f, ventoy.byte_offset(), ventoy.byte_len()).unwrap();
                let fs = FileSystem::new(slice, FsOptions::new()).unwrap();
                {
                    let mut iso = fs.root_dir().create_file("ubuntu.iso").unwrap();
                    iso.write_all(iso_data).unwrap();
                }
                fs.unmount().unwrap();
            }

            let burnlog = gpt.find_by_name("BURNLOG").unwrap().clone();
            {
                let slice =
                    SliceIo::new(&mut f, burnlog.byte_offset(), burnlog.byte_len()).unwrap();
                let fs = FileSystem::new(slice, FsOptions::new()).unwrap();
                {
                    let m = fs
                        .root_dir()
                        .create_dir("machines")
                        .unwrap()
                        .create_dir("deadbeef1234")
                        .unwrap();
                    let r = m
                        .create_dir("runs")
                        .unwrap()
                        .create_dir("20261210T010000Z")
                        .unwrap();
                    let mut sf = r.create_file("summary.json").unwrap();
                    sf.write_all(history_data).unwrap();
                }
                fs.unmount().unwrap();
            }
        }

        // Write a fake y-cruncher ELF on disk.
        let yc_file = dir.path().join("y-cruncher");
        let fake_yc = b"\x7fELF_FAKE_YCRUNCHER_BINARY";
        fs::write(&yc_file, fake_yc).unwrap();

        // 1. Reconfigure BURNBOOT + config + inject y-cruncher.
        let new_cfg = BurnstickConfig::for_profile(Profile::Thorough);
        let rep = reconfigure_stick(
            &stick,
            ReconfigureOptions {
                image: Some(src_v2.to_string_lossy().to_string()),
                config: Some(new_cfg.clone()),
                with_ycruncher: false,
                ycruncher_path: Some(yc_file),
                remove_ycruncher: false,
                allow_non_removable: true,
                yes: true,
            },
        )
        .unwrap();

        assert!(rep.updated_burnboot);
        assert!(rep.updated_config);
        assert!(rep.updated_ycruncher);
        assert!(!rep.removed_ycruncher);
        assert!(rep.updated_ventoy_launcher);

        // Verify updated config + y-cruncher.
        let (conf_after, yc_after) = inspect_burnlog(&stick).unwrap();
        assert_eq!(
            conf_after.as_deref(),
            Some(new_cfg.to_conf_string().as_str())
        );
        assert_eq!(yc_after, Some(fake_yc.len() as u64));

        // Verify Ventoy ISO and BURNLOG history survived, and /burnstick.efi was updated.
        {
            let mut f = File::open(&stick).unwrap();
            let gpt = GptTable::read_from(&mut f).unwrap();

            let ventoy = gpt.find_by_name("Ventoy").unwrap().clone();
            {
                let slice = SliceIo::new(&mut f, ventoy.byte_offset(), ventoy.byte_len()).unwrap();
                let fs = FileSystem::new(slice, FsOptions::new()).unwrap();
                let mut iso_read = Vec::new();
                fs.root_dir()
                    .open_file("ubuntu.iso")
                    .unwrap()
                    .read_to_end(&mut iso_read)
                    .unwrap();
                assert_eq!(iso_read, iso_data);

                let mut efi_read = Vec::new();
                fs.root_dir()
                    .open_file("burnstick.efi")
                    .unwrap()
                    .read_to_end(&mut efi_read)
                    .unwrap();
                assert_eq!(efi_read, b"MZ\x90\x00BURNSTICK_EFI_V2_UPDATED");
            }

            let burnlog = gpt.find_by_name("BURNLOG").unwrap().clone();
            {
                let slice =
                    SliceIo::new(&mut f, burnlog.byte_offset(), burnlog.byte_len()).unwrap();
                let fs = FileSystem::new(slice, FsOptions::new()).unwrap();
                let mut hist_read = Vec::new();
                fs.root_dir()
                    .open_dir("machines")
                    .unwrap()
                    .open_dir("deadbeef1234")
                    .unwrap()
                    .open_dir("runs")
                    .unwrap()
                    .open_dir("20261210T010000Z")
                    .unwrap()
                    .open_file("summary.json")
                    .unwrap()
                    .read_to_end(&mut hist_read)
                    .unwrap();
                assert_eq!(hist_read, history_data);
            }
        }

        // 2. Remove y-cruncher via reconfigure_stick.
        let rep2 = reconfigure_stick(
            &stick,
            ReconfigureOptions {
                remove_ycruncher: true,
                allow_non_removable: true,
                yes: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(rep2.removed_ycruncher);
        let (conf_after2, yc_after2) = inspect_burnlog(&stick).unwrap();
        assert_eq!(
            conf_after2.as_deref(),
            Some(new_cfg.to_conf_string().as_str())
        );
        assert!(yc_after2.is_none());
    }

    #[test]
    fn parses_latest_ycruncher_url_from_homepage_html() {
        let html = r#"
            <a href="https://cdn.numberworld.org/y-cruncher-downloads/y-cruncher%20v0.8.7.9547-static.tar.xz">
              y-cruncher v0.8.7.9547-static.tar.xz
            </a>
        "#;
        assert_eq!(
            parse_latest_ycruncher_url(html).as_deref(),
            Some("https://cdn.numberworld.org/y-cruncher-downloads/y-cruncher%20v0.8.7.9547-static.tar.xz")
        );
        assert_eq!(parse_latest_ycruncher_url("<html>no links</html>"), None);
    }
}
