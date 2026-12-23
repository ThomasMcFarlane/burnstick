use crate::config::{BurnstickConfig, Profile};
use crate::gpt_fat::{
    append_to_gpt, copy_range, extract_burnboot_efi, inspect_target, replace_burnboot,
    update_burnlog, BurnlogUpdate, ConfigMerge, GptPartition, TargetLayout,
    MIN_GPT_FREE_SPACE_BYTES, SECTOR_SIZE,
};
use crate::release_signing::{self, ManifestTrust};
use crate::sector_io::SectorIo;
use crate::target::{self, DeviceIdentity, TargetDevice};
use crate::ventoy::{
    download_ventoy_payload, flash_unified_ventoy_disk, load_ventoy_payload_from_path,
    update_ventoy_burnstick_launcher,
};
use crate::ycruncher::{self, YCruncherBundle};
use anyhow::{bail, ensure, Context, Result};
use indicatif::{ProgressBar, ProgressStyle};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

pub const DEFAULT_RELEASE_REPO: &str = "https://github.com/ThomasMcFarlane/burnstick";
pub const DEFAULT_IMAGE_ASSET: &str = "burnstick-x86_64.img.zst";
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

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

/// How a flash changes the target disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlashPlan {
    WholeDisk,
    Append,
    UpdateInPlace,
}

/// Choose the plan. A disk with data is only erased when `wipe` is set.
fn plan_flash(layout: &TargetLayout, wipe: bool) -> Result<FlashPlan> {
    match layout {
        _ if wipe => Ok(FlashPlan::WholeDisk),
        TargetLayout::Blank => Ok(FlashPlan::WholeDisk),
        TargetLayout::Usable(info) if info.has_existing_burnstick => Ok(FlashPlan::UpdateInPlace),
        TargetLayout::Usable(_) => Ok(FlashPlan::Append),
        TargetLayout::NeedsWipe(reason) => bail!(
            "refusing to erase the disk: {reason}. Nothing was written. Pass --wipe to erase the whole disk."
        ),
    }
}

/// Where the burnstick image comes from.
#[derive(Debug, PartialEq, Eq)]
enum ImageSource {
    LatestRelease,
    Local(PathBuf, Option<String>),
    Remote(String, String),
}

impl ImageSource {
    /// Check an `--image` value. A URL needs a digest, from `--image-sha256` or from a
    /// `#sha256=<digest>` suffix.
    fn parse(spec: Option<&str>, sha256: Option<&str>) -> Result<Self> {
        let Some(spec) = spec else {
            ensure!(sha256.is_none(), "--image-sha256 needs --image");
            return Ok(Self::LatestRelease);
        };
        let scheme = spec.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
        let (location, suffix) = match (&scheme, spec.split_once("#sha256=")) {
            (Some(_), Some((url, digest))) => (url, Some(digest)),
            _ => (spec, None),
        };
        let digest = sha256.or(suffix).map(str::to_ascii_lowercase);
        if let Some(digest) = &digest {
            ensure!(
                digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid image SHA-256 digest '{digest}'"
            );
        }
        match scheme.as_deref() {
            None => Ok(Self::Local(PathBuf::from(location), digest)),
            Some("https") => match digest {
                Some(digest) => Ok(Self::Remote(location.to_string(), digest)),
                None => bail!(
                    "a remote image needs its SHA-256 digest. Pass --image-sha256 <digest>, or add #sha256=<digest> to the URL."
                ),
            },
            Some(other) => bail!("refusing to download an image over {other}://. Use https://."),
        }
    }
}

/// Flash a burnstick image. See [`run_flash_with_image_sha256`].
pub fn run_flash(opts: FlashOptions) -> Result<()> {
    run_flash_with_image_sha256(opts, None)
}

/// Flash a burnstick image, and check a custom `--image` against `image_sha256`.
///
/// The target is identified first. All downloads finish before it is opened for writing, and the
/// open handle must still refer to the disk that was confirmed.
pub fn run_flash_with_image_sha256(opts: FlashOptions, image_sha256: Option<&str>) -> Result<()> {
    let image = ImageSource::parse(opts.image.as_deref(), image_sha256)?;
    let identity = target::probe(&opts.device)?;
    guard_removable(&opts.device, identity.as_ref(), opts.allow_non_removable)?;

    let layout = match &identity {
        Some(id) if !opts.wipe => inspect_path(&opts.device, id)?,
        _ => TargetLayout::Blank,
    };
    let plan = plan_flash(&layout, opts.wipe)?;
    describe_plan(&opts, plan, &layout);

    // Whole-disk flash installs unified Ventoy + Burnstick 4-partition GPT by default.
    // Disable Ventoy when --no-ventoy is passed, or during headless CI --smoke unless --ventoy-path is given.
    let use_ventoy = plan == FlashPlan::WholeDisk
        && !opts.no_ventoy
        && (!opts.smoke || opts.ventoy_path.is_some());
    if use_ventoy && identity.as_ref().is_none_or(|id| id.size_bytes == 0) {
        bail!(
            "{} does not exist or is empty. Create a file of the wanted size first, or pass --no-ventoy.",
            opts.device.display()
        );
    }
    confirm(
        &opts.device,
        identity.as_ref(),
        opts.yes,
        match plan {
            FlashPlan::WholeDisk => "This will erase all data on",
            FlashPlan::Append => {
                "This will append BURNBOOT and BURNLOG into free GPT space (preserving existing partitions) on"
            }
            FlashPlan::UpdateInPlace => {
                "This will replace BURNBOOT (preserving BURNLOG history and other partitions) on"
            }
        },
    )?;

    // Finish every download before the target is opened.
    let staged = stage_image(&image)?;
    let ycruncher = acquire_ycruncher(opts.ycruncher_path.as_deref(), opts.with_ycruncher)?;
    let ventoy = match (&opts.ventoy_path, use_ventoy) {
        (Some(path), true) => {
            println!("Loading local Ventoy archive {}...", path.display());
            Some(load_ventoy_payload_from_path(path)?)
        }
        (None, true) => Some(download_ventoy_payload()?),
        (_, false) => None,
    };
    let cfg = BurnstickConfig::for_profile(if opts.smoke {
        Profile::Smoke
    } else {
        Profile::Standard
    });
    // An existing BURNLOG keeps its settings, unless the user asked for the smoke profile.
    let merge = if plan == FlashPlan::UpdateInPlace && !opts.smoke {
        ConfigMerge::KeepExisting
    } else {
        ConfigMerge::Replace
    };
    let burnlog_update = BurnlogUpdate {
        config: Some((&cfg, merge)),
        ycruncher: ycruncher.as_ref(),
        remove_ycruncher: false,
    };
    if plan != FlashPlan::UpdateInPlace {
        println!(
            "Patching BURNLOG partition with '{}' profile...",
            cfg.profile
        );
        let mut image = SectorIo::from_file(staged.reopen()?)?;
        update_burnlog(&mut image, &burnlog_update)?;
        image.flush()?;
    }
    let image_len = staged.as_file().metadata()?.len();

    let mut dev = match &identity {
        Some(id) => {
            let min_len = if ventoy.is_none() && plan == FlashPlan::WholeDisk {
                image_len
            } else {
                0
            };
            target::open(&opts.device, id, opts.allow_non_removable, min_len)?
        }
        None => target::create_image(&opts.device, image_len)?,
    };
    if !opts.wipe {
        let len = dev.len();
        let current = inspect_target(&mut dev, len, MIN_GPT_FREE_SPACE_BYTES)?;
        ensure!(
            plan_flash(&current, false)? == plan,
            "the contents of {} changed after they were checked. Nothing was written.",
            opts.device.display()
        );
    }

    println!("Writing to {}...", opts.device.display());
    let summary = match plan {
        FlashPlan::WholeDisk => match &ventoy {
            Some(payload) => {
                let len = dev.len();
                let report = flash_unified_ventoy_disk(staged.path(), &mut dev, len, payload)?;
                FlashSummary {
                    title: "Unified Ventoy + Burnstick flash complete",
                    preserved: Vec::new(),
                    installed: vec![
                        report.ventoy,
                        report.vtoyefi,
                        report.burnboot,
                        report.burnlog,
                    ],
                }
            }
            None => {
                write_raw_image(staged.path(), &mut dev)?;
                FlashSummary {
                    title: "Flash complete",
                    preserved: Vec::new(),
                    installed: Vec::new(),
                }
            }
        },
        FlashPlan::Append => {
            let report = append_to_gpt(staged.path(), &mut dev)?;
            FlashSummary {
                title: "GPT free-space install complete: created BURNBOOT and BURNLOG",
                preserved: report.preserved_partitions,
                installed: vec![report.burnboot, report.burnlog],
            }
        }
        FlashPlan::UpdateInPlace => {
            update_burnlog(&mut dev, &burnlog_update)?;
            let report = replace_burnboot(staged.path(), &mut dev)?;
            let mut preserved = report.preserved_partitions;
            preserved.push(report.burnlog);
            FlashSummary {
                title: "Update complete: replaced BURNBOOT and kept BURNLOG history",
                preserved,
                installed: vec![report.burnboot],
            }
        }
    };
    finish_device(&mut dev)?;
    summary.print(&opts.device);
    Ok(())
}

struct FlashSummary {
    title: &'static str,
    preserved: Vec<GptPartition>,
    installed: Vec<GptPartition>,
}

impl FlashSummary {
    fn print(&self, device: &Path) {
        println!(
            "{} on {} (read-back verified).",
            self.title,
            device.display()
        );
        for (verb, parts) in [
            ("Preserved", &self.preserved),
            ("Installed", &self.installed),
        ] {
            for part in parts {
                println!(
                    "  {verb} partition {}: '{}' (LBA {}..{}, {:.1} MiB{})",
                    part.index,
                    part.name,
                    part.first_lba,
                    part.last_lba,
                    part.byte_len() as f64 / (1024.0 * 1024.0),
                    if part.is_efi_system() { ", EFI" } else { "" }
                );
            }
        }
    }
}

fn describe_plan(opts: &FlashOptions, plan: FlashPlan, layout: &TargetLayout) {
    let device = opts.device.display();
    match (plan, layout) {
        (FlashPlan::WholeDisk, _) if opts.wipe => {
            println!("Flashing whole disk {device} (--wipe requested).");
        }
        (FlashPlan::WholeDisk, _) => println!("Flashing whole disk {device} (it is blank)."),
        (FlashPlan::Append, TargetLayout::Usable(info)) => println!(
            "{device} has {} partition(s) to preserve and {:.1} MiB of free trailing space. Burnstick will use the free space (pass --wipe to erase the whole disk).",
            info.preserved_partitions.len(),
            info.trailing_free_bytes as f64 / (1024.0 * 1024.0)
        ),
        _ => println!(
            "{device} already holds Burnstick. Burnstick will update BURNBOOT in place and keep the BURNLOG history (pass --wipe to erase the whole disk)."
        ),
    }
    if plan != FlashPlan::WholeDisk && opts.ventoy_path.is_some() {
        println!("Note: Ventoy is only installed when the whole disk is erased with --wipe.");
    }
}

/// Read what the target holds now. `identity` is the value that [`target::probe`] returned.
pub fn inspect_path(path: &Path, identity: &DeviceIdentity) -> Result<TargetLayout> {
    let file = File::open(path)
        .with_context(|| format!("read {} (administrator rights needed?)", path.display()))?;
    let mut dev = SectorIo::new(file, identity.size_bytes);
    inspect_target(&mut dev, identity.size_bytes, MIN_GPT_FREE_SPACE_BYTES)
}

/// Prove that the medium holds the written data, then reload the partition table.
fn finish_device(dev: &mut SectorIo<TargetDevice>) -> Result<()> {
    println!("Verifying written data...");
    dev.finish()?;
    dev.inner().reload_partitions();
    Ok(())
}

/// Update `BURNBOOT`, `burnstick.conf`, or `/extras/y-cruncher` on an existing stick in place
/// without modifying `Ventoy` ISOs or `BURNLOG` machine/run history.
pub fn reconfigure_stick(device: &Path, opts: ReconfigureOptions) -> Result<ReconfigureReport> {
    reconfigure_stick_with_image_sha256(device, opts, None)
}

/// [`reconfigure_stick`] that also checks a custom image against `image_sha256`.
pub fn reconfigure_stick_with_image_sha256(
    device: &Path,
    opts: ReconfigureOptions,
    image_sha256: Option<&str>,
) -> Result<ReconfigureReport> {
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
    let image = ImageSource::parse(opts.image.as_deref(), image_sha256)?;
    let Some(identity) = target::probe(device)? else {
        bail!("{} does not exist", device.display());
    };
    guard_removable(device, Some(&identity), opts.allow_non_removable)?;
    confirm(
        device,
        Some(&identity),
        opts.yes,
        "This will update Burnstick boot/config files (preserving Ventoy ISOs and BURNLOG history) on",
    )?;

    // Finish every download before the target is opened.
    let staged = match &opts.image {
        Some(_) => Some(stage_image(&image)?),
        None => None,
    };
    let launcher = match &staged {
        Some(img) => extract_burnboot_efi(img.path())?,
        None => None,
    };
    let ycruncher = acquire_ycruncher(opts.ycruncher_path.as_deref(), opts.with_ycruncher)?;

    let mut dev = target::open(device, &identity, opts.allow_non_removable, 0)?;
    let mut report = ReconfigureReport {
        updated_burnboot: false,
        updated_config: opts.config.is_some(),
        updated_ycruncher: ycruncher.is_some(),
        removed_ycruncher: false,
        updated_ventoy_launcher: false,
    };
    if opts.config.is_some() || ycruncher.is_some() || opts.remove_ycruncher {
        report.removed_ycruncher = update_burnlog(
            &mut dev,
            &BurnlogUpdate {
                config: opts.config.as_ref().map(|cfg| (cfg, ConfigMerge::Replace)),
                ycruncher: ycruncher.as_ref(),
                remove_ycruncher: opts.remove_ycruncher,
            },
        )? && opts.remove_ycruncher;
    }
    if let Some(img) = &staged {
        replace_burnboot(img.path(), &mut dev)?;
        report.updated_burnboot = true;
        if let Some(efi_bytes) = &launcher {
            report.updated_ventoy_launcher = update_ventoy_burnstick_launcher(&mut dev, efi_bytes)?;
        }
    }
    finish_device(&mut dev)?;
    Ok(report)
}

/// Refuse disks that are not removable, unless the user overrides the check.
fn guard_removable(
    device: &Path,
    identity: Option<&DeviceIdentity>,
    allow_non_removable: bool,
) -> Result<()> {
    if !allow_non_removable && !identity.is_some_and(|id| id.removable) {
        bail!(
            "refusing to write to {}: device is not listed as a removable USB drive. Pass --allow-non-removable to override.",
            device.display()
        );
    }
    Ok(())
}

fn confirm(
    device: &Path,
    identity: Option<&DeviceIdentity>,
    yes: bool,
    warning_verb: &str,
) -> Result<()> {
    let details = identity.map_or("new image file".to_string(), DeviceIdentity::describe);
    if yes {
        println!("Target: {} ({details})", device.display());
        return Ok(());
    }
    eprint!(
        "WARNING: {warning_verb} {} ({details}). Type 'yes' to continue: ",
        device.display()
    );
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if answer.trim() != "yes" {
        bail!("aborted by user");
    }
    Ok(())
}

fn acquire_ycruncher(local: Option<&Path>, download: bool) -> Result<Option<YCruncherBundle>> {
    match local {
        Some(path) => ycruncher::load(path).map(Some),
        None if download => ycruncher::download().map(Some),
        None => Ok(None),
    }
}

/// Store the decompressed raw image in a temporary file.
fn stage_image(source: &ImageSource) -> Result<NamedTempFile> {
    let mut staged = NamedTempFile::new().context("create temporary raw image file")?;
    match source {
        ImageSource::Local(path, digest) => {
            let mut src =
                File::open(path).with_context(|| format!("open image {}", path.display()))?;
            if let Some(expected) = digest {
                let mut hasher = Sha256::new();
                io::copy(&mut src, &mut hasher).context("read image")?;
                check_digest(&path.display(), &hex::encode(hasher.finalize()), expected)?;
            }
            unpack_image(&mut src, staged.as_file_mut())?;
        }
        ImageSource::Remote(url, digest) => {
            download_image(url, digest, staged.as_file_mut())?;
        }
        ImageSource::LatestRelease => {
            let version = env!("CARGO_PKG_VERSION");
            let (base, tag) = if version.contains('-') {
                let tag = format!("v{version}");
                (
                    format!("{DEFAULT_RELEASE_REPO}/releases/download/{tag}"),
                    Some(tag),
                )
            } else {
                (
                    format!("{DEFAULT_RELEASE_REPO}/releases/latest/download"),
                    None,
                )
            };
            let (manifest, trust) =
                release_signing::fetch_manifest(&format!("{base}/SHA256SUMS.txt"), tag.as_deref())?;
            if trust == ManifestTrust::ChecksumOnly {
                println!("Note: this build has no release signing key, so only the SHA-256 digest is checked.");
            }
            let digest = crate::updater::parse_sha256sums(&manifest, DEFAULT_IMAGE_ASSET)?;
            download_image(
                &format!("{base}/{DEFAULT_IMAGE_ASSET}"),
                &digest,
                staged.as_file_mut(),
            )?;
        }
    }
    staged.as_file_mut().flush()?;
    Ok(staged)
}

fn check_digest(what: &dyn std::fmt::Display, actual: &str, expected: &str) -> Result<()> {
    ensure!(
        actual.eq_ignore_ascii_case(expected),
        "SHA-256 mismatch for {what}: expected {expected}, got {actual}"
    );
    println!("SHA-256 verified: {actual}");
    Ok(())
}

fn download_image(url: &str, expected: &str, dest: &mut File) -> Result<()> {
    println!("Downloading image from {url}...");
    let resp = crate::net::get(url)?;
    let bar = make_progress_bar(crate::net::content_length(&resp));
    let mut download = NamedTempFile::new()?;
    let actual = crate::net::save_body(resp, download.as_file_mut(), |n| bar.inc(n))?;
    bar.finish_and_clear();
    check_digest(&url, &actual, expected)?;
    unpack_image(download.as_file_mut(), dest)
}

/// Copy a raw image, and decompress it when it is zstd data.
fn unpack_image(src: &mut File, dest: &mut File) -> Result<()> {
    src.seek(SeekFrom::Start(0))?;
    let mut magic = Vec::new();
    Read::by_ref(src).take(4).read_to_end(&mut magic)?;
    src.seek(SeekFrom::Start(0))?;
    if magic == ZSTD_MAGIC {
        println!("Decompressing image...");
        let mut decoder = zstd::stream::read::Decoder::new(BufReader::new(src))
            .context("initialise zstd decoder")?;
        io::copy(&mut decoder, dest).context("decompress zstd image")?;
    } else {
        io::copy(src, dest).context("copy image")?;
    }
    Ok(())
}

/// Write a raw 2-partition image to the start of the disk.
fn write_raw_image(img_path: &Path, dev: &mut SectorIo<TargetDevice>) -> Result<()> {
    let mut src = File::open(img_path)?;
    let total = src.metadata()?.len();
    ensure!(
        total >= SECTOR_SIZE * 34 && total.is_multiple_of(SECTOR_SIZE),
        "the image size of {total} bytes is not valid"
    );
    ensure!(
        total <= dev.len(),
        "the image needs {:.1} MiB, but the disk has {:.1} MiB",
        total as f64 / (1024.0 * 1024.0),
        dev.len() as f64 / (1024.0 * 1024.0)
    );
    const CHUNK: u64 = 1024 * 1024;
    let head = total.min(CHUNK);
    // Write the partition table last, so that an interrupted flash is not mistaken for a complete one.
    dev.seek(SeekFrom::Start(0))?;
    dev.write_all(&vec![0u8; head as usize])?;
    let bar = make_progress_bar(total);
    let mut offset = head;
    while offset < total {
        let len = (total - offset).min(CHUNK);
        copy_range(&mut src, offset, dev, offset, len)?;
        bar.inc(len);
        offset += len;
    }
    copy_range(&mut src, 0, dev, 0, head)?;
    dev.flush()?;
    bar.finish_and_clear();
    Ok(())
}

pub(crate) fn make_progress_bar(total: u64) -> ProgressBar {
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
    use crate::exfat::ExfatVolume;
    use crate::gpt_fat::test_helpers::{
        create_synthetic_image, read_partition_file, write_partition_files,
    };
    use crate::gpt_fat::{inspect_burnlog, GptTable, SliceIo};
    use crate::ventoy::VentoyPayload;
    use std::fs::{self, OpenOptions};
    use tempfile::tempdir;

    const RUN: &str = "machines/deadbeef1234/runs/20261210T010000Z/summary.json";

    fn open_rw(path: &Path) -> SectorIo<File> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        SectorIo::from_file(file).unwrap()
    }

    fn with_ventoy<R>(
        img: &Path,
        f: impl FnOnce(&mut ExfatVolume<SliceIo<&mut SectorIo<File>>>) -> R,
    ) -> R {
        let mut dev = open_rw(img);
        let part = GptTable::read_from(&mut dev)
            .unwrap()
            .find_by_name("Ventoy")
            .unwrap()
            .clone();
        let slice = SliceIo::new(&mut dev, part.byte_offset(), part.byte_len()).unwrap();
        let mut volume = ExfatVolume::open(slice, part.byte_len()).unwrap();
        f(&mut volume)
    }

    /// Image with a recognisable EFI loader.
    fn image_with_loader(path: &Path, loader: &[u8]) {
        create_synthetic_image(path).unwrap();
        write_partition_files(path, "BURNBOOT", &[("EFI/burnstick/grubx64.efi", loader)]);
    }

    fn flash_options(device: &Path, image: &Path) -> FlashOptions {
        FlashOptions {
            device: device.to_path_buf(),
            image: Some(image.to_string_lossy().to_string()),
            with_ycruncher: false,
            ycruncher_path: None,
            wipe: false,
            allow_non_removable: true,
            yes: true,
            smoke: false,
            no_ventoy: true,
            ventoy_path: None,
        }
    }

    #[test]
    fn a_disk_with_data_is_never_erased_without_wipe() {
        let dir = tempdir().unwrap();
        let image = dir.path().join("burnstick.img");
        image_with_loader(&image, b"loader");
        let disk = dir.path().join("mbr-disk.img");
        let mut data = vec![0u8; 64 * 1024 * 1024];
        data[510..512].copy_from_slice(&[0x55, 0xAA]);
        data[30 * 1024 * 1024] = 0x42;
        fs::write(&disk, &data).unwrap();

        let err = run_flash(flash_options(&disk, &image)).unwrap_err();
        assert!(err.to_string().contains("--wipe"), "unexpected: {err}");
        assert!(
            fs::read(&disk).unwrap() == data,
            "the refused flash wrote data"
        );

        run_flash(FlashOptions {
            wipe: true,
            ..flash_options(&disk, &image)
        })
        .unwrap();
        assert!(inspect_burnlog(&disk).unwrap().0.is_some());
    }

    #[test]
    fn a_new_image_file_is_created_and_a_second_flash_keeps_history() {
        let dir = tempdir().unwrap();
        let v1 = dir.path().join("v1.img");
        let v2 = dir.path().join("v2.img");
        image_with_loader(&v1, b"loader v1");
        image_with_loader(&v2, b"loader v2");
        let disk = dir.path().join("new-disk.img");
        run_flash(flash_options(&disk, &v1)).unwrap();
        write_partition_files(&disk, "BURNLOG", &[(RUN, b"history")]);

        run_flash(flash_options(&disk, &v2)).unwrap();
        let mut dev = open_rw(&disk);
        assert_eq!(
            read_partition_file(&mut dev, "BURNLOG", RUN).unwrap(),
            b"history"
        );
        assert_eq!(
            read_partition_file(&mut dev, "BURNBOOT", "EFI/burnstick/grubx64.efi").unwrap(),
            b"loader v2"
        );
    }

    #[test]
    fn a_wrong_image_digest_leaves_the_disk_unchanged() {
        let dir = tempdir().unwrap();
        let image = dir.path().join("burnstick.img");
        image_with_loader(&image, b"loader");
        let disk = dir.path().join("blank.img");
        fs::write(&disk, vec![0u8; 64 * 1024 * 1024]).unwrap();

        let err = run_flash_with_image_sha256(flash_options(&disk, &image), Some(&"0".repeat(64)))
            .unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"));
        assert!(fs::read(&disk).unwrap().iter().all(|&b| b == 0));

        let digest = hex::encode(Sha256::digest(fs::read(&image).unwrap()));
        run_flash_with_image_sha256(flash_options(&disk, &image), Some(&digest)).unwrap();
    }

    #[test]
    fn remote_images_need_https_and_a_digest() {
        let digest = "Ab".repeat(32);
        let url = "https://example.invalid/burnstick.img.zst";
        let remote = ImageSource::Remote(url.into(), digest.to_ascii_lowercase());
        let suffixed = format!("{url}#sha256={digest}");
        assert_eq!(
            ImageSource::parse(Some(url), Some(&digest)).unwrap(),
            remote
        );
        assert_eq!(ImageSource::parse(Some(&suffixed), None).unwrap(), remote);
        assert!(ImageSource::parse(Some(url), None)
            .unwrap_err()
            .to_string()
            .contains("--image-sha256"));
        for bad in [
            "http://example.invalid/a.img",
            "ftp://example.invalid/a.img",
        ] {
            assert!(ImageSource::parse(Some(bad), Some(&digest)).is_err());
        }
        assert!(ImageSource::parse(Some(url), Some("abc")).is_err());
        assert!(ImageSource::parse(None, Some(&digest)).is_err());
        assert_eq!(
            ImageSource::parse(Some("local.img"), None).unwrap(),
            ImageSource::Local("local.img".into(), None)
        );
    }

    #[test]
    fn reconfigure_keeps_isos_history_and_user_settings() {
        let dir = tempdir().unwrap();
        let src_v1 = dir.path().join("burnstick-v1.img");
        let src_v2 = dir.path().join("burnstick-v2.img");
        let stick = dir.path().join("unified-stick.img");
        image_with_loader(&src_v1, b"BURNSTICK_EFI_V1");
        image_with_loader(&src_v2, b"BURNSTICK_EFI_V2_UPDATED");

        let len = 128 * 1024 * 1024;
        File::create(&stick).unwrap().set_len(len).unwrap();
        let payload = VentoyPayload {
            boot_img: vec![0x90u8; 512],
            core_img: None,
            vtoyefi_img: vec![0x42u8; 2 * 1024 * 1024],
        };
        let mut dev = open_rw(&stick);
        flash_unified_ventoy_disk(&src_v1, &mut dev, len, &payload).unwrap();
        dev.finish().unwrap();
        drop(dev);

        with_ventoy(&stick, |volume| {
            volume.write_file("ubuntu.iso", b"ISO").unwrap();
            volume
                .write_file("ventoy/ventoy.json", br#"{"theme":{"file":"/t.txt"}}"#)
                .unwrap();
        });
        write_partition_files(
            &stick,
            "BURNLOG",
            &[(RUN, b"history"), ("burnstick.conf", b"UI_MODE=tui\n")],
        );

        let yc_dir = dir.path().join("yc");
        fs::create_dir_all(yc_dir.join("Binaries")).unwrap();
        fs::write(yc_dir.join("y-cruncher"), b"\x7fELF launcher").unwrap();
        fs::write(yc_dir.join("Binaries/05-A64"), b"\x7fELF program").unwrap();

        let new_cfg = BurnstickConfig::for_profile(Profile::Thorough);
        let rep = reconfigure_stick(
            &stick,
            ReconfigureOptions {
                image: Some(src_v2.to_string_lossy().to_string()),
                config: Some(new_cfg.clone()),
                ycruncher_path: Some(yc_dir.join("y-cruncher")),
                allow_non_removable: true,
                yes: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(rep.updated_burnboot && rep.updated_config && rep.updated_ycruncher);
        assert!(rep.updated_ventoy_launcher && !rep.removed_ycruncher);

        let (conf, yc_size) = inspect_burnlog(&stick).unwrap();
        let conf = conf.unwrap();
        assert!(conf.starts_with("UI_MODE=tui\n"));
        assert_eq!(BurnstickConfig::from_conf_str(&conf).unwrap(), new_cfg);
        assert_eq!(yc_size, Some(13));
        let mut dev = open_rw(&stick);
        assert_eq!(
            read_partition_file(&mut dev, "BURNLOG", "extras/Binaries/05-A64").unwrap(),
            b"\x7fELF program"
        );
        assert_eq!(
            read_partition_file(&mut dev, "BURNLOG", RUN).unwrap(),
            b"history"
        );
        drop(dev);
        with_ventoy(&stick, |volume| {
            let mut read = |path: &str| volume.read_file(path, 1 << 20).unwrap().unwrap();
            assert_eq!(read("ubuntu.iso"), b"ISO");
            assert_eq!(read("burnstick.efi"), b"BURNSTICK_EFI_V2_UPDATED");
            let json = String::from_utf8(read("ventoy/ventoy.json")).unwrap();
            assert!(json.contains("/t.txt") && json.contains("/burnstick.efi"));
        });

        let rep = reconfigure_stick(
            &stick,
            ReconfigureOptions {
                remove_ycruncher: true,
                allow_non_removable: true,
                yes: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(rep.removed_ycruncher);
        let (conf_after, yc_after) = inspect_burnlog(&stick).unwrap();
        assert_eq!(conf_after, Some(conf));
        assert!(yc_after.is_none());
    }
}
