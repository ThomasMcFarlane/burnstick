use crate::config::{BurnstickConfig, Profile};
use crate::devices::is_device_removable;
use crate::gpt_fat::{
    detect_gpt_free_space, install_into_gpt_free_space, patch_burnlog, sync_file_or_device,
    MIN_GPT_FREE_SPACE_BYTES, SECTOR_SIZE,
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
const DEFAULT_YCRUNCHER_URL: &str =
    "https://www.numberworld.org/y-cruncher/y-cruncher%20v0.8.5.9543-static.tar.xz";

pub struct FlashOptions {
    pub device: PathBuf,
    pub image: Option<String>,
    pub with_ycruncher: bool,
    pub ycruncher_path: Option<PathBuf>,
    pub wipe: bool,
    pub allow_non_removable: bool,
    pub yes: bool,
    pub smoke: bool,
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

    // Write raw image to target device with progress, sync_all(), and GPT read-back verification.
    write_and_verify_device(temp_img.path(), &opts.device)?;
    println!(
        "Flash complete and GPT header verified on {}.",
        opts.device.display()
    );
    Ok(())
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
    Ok(())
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
        Some(download_and_extract_ycruncher(DEFAULT_YCRUNCHER_URL)?)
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
    match &opts.image {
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
            let base = format!("{DEFAULT_RELEASE_REPO}/releases/latest/download");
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
}
