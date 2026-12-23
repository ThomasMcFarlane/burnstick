//! Optional y-cruncher files for `BURNLOG`.
//!
//! The `y-cruncher` launcher starts a CPU-specific program from the `Binaries` directory beside it.
//! Without that directory it prints an error, tests nothing and still exits with 0. Burnstick
//! therefore always installs `/extras/y-cruncher` together with `/extras/Binaries/`.

use crate::gpt_fat::write_fat_file;
use anyhow::{anyhow, bail, ensure, Context, Result};
use fatfs::{Dir, ReadWriteSeek};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufReader, Cursor, ErrorKind, Read};
use std::path::{Component, Path};

/// Reviewed y-cruncher release. Change all three constants together.
pub const YCRUNCHER_VERSION: &str = "0.8.7.9547";
pub const YCRUNCHER_URL: &str =
    "https://cdn.numberworld.org/y-cruncher-downloads/y-cruncher%20v0.8.7.9547-static.tar.xz";
pub const YCRUNCHER_SHA256: &str =
    "e22ff344f42763520d2331f19ed6177f3a7c78ac5bd462e9c060c38267181490";
/// The only host that Burnstick downloads y-cruncher from.
pub const YCRUNCHER_HOST: &str = "cdn.numberworld.org";

const LAUNCHER: &str = "y-cruncher";
const BINARIES: &str = "Binaries";
/// Nesting limit for the `Binaries` tree, which has two levels.
const MAX_DEPTH: usize = 8;

/// Launcher and `Binaries` files, ready to copy to `BURNLOG/extras`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YCruncherBundle {
    launcher: Vec<u8>,
    /// Paths below `Binaries`, separated by `/`.
    binaries: Vec<(String, Vec<u8>)>,
}

fn is_elf(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x7fELF")
}

impl YCruncherBundle {
    fn new(launcher: Vec<u8>, mut binaries: Vec<(String, Vec<u8>)>) -> Result<Self> {
        ensure!(
            is_elf(&launcher),
            "the y-cruncher launcher is not a Linux ELF binary"
        );
        ensure!(
            binaries.iter().any(|(_, bytes)| is_elf(bytes)),
            "the y-cruncher '{BINARIES}' directory is missing. The launcher cannot run a test without it."
        );
        binaries.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(Self { launcher, binaries })
    }

    /// Space that the files occupy on a filesystem with `cluster` bytes per cluster.
    pub(crate) fn space_needed(&self, cluster: u64) -> u64 {
        let files = self.binaries.iter().map(|(_, bytes)| bytes.len());
        let data: u64 = files
            .chain([self.launcher.len()])
            .map(|len| (len as u64).next_multiple_of(cluster))
            .sum();
        // Allow for directories.
        data + 1024 * 1024
    }
}

/// Return an error unless `url` is an HTTPS URL on the pinned y-cruncher host.
fn check_url(url: &str) -> Result<()> {
    let host = url
        .strip_prefix("https://")
        .and_then(|rest| rest.split('/').next());
    ensure!(
        host == Some(YCRUNCHER_HOST),
        "refusing to download y-cruncher from {url}: only https://{YCRUNCHER_HOST} is allowed"
    );
    Ok(())
}

fn check_digest(actual: &str, expected: &str) -> Result<()> {
    ensure!(
        actual.eq_ignore_ascii_case(expected),
        "SHA-256 mismatch for y-cruncher {YCRUNCHER_VERSION}: expected {expected}, got {actual}"
    );
    Ok(())
}

/// Download the pinned y-cruncher release and verify its digest.
pub fn download() -> Result<YCruncherBundle> {
    check_url(YCRUNCHER_URL)?;
    println!("Downloading y-cruncher {YCRUNCHER_VERSION} from {YCRUNCHER_URL}...");
    let resp = crate::net::get(YCRUNCHER_URL)?;
    let bar = crate::flash::make_progress_bar(crate::net::content_length(&resp));
    let mut archive = Vec::new();
    let digest = crate::net::save_body(resp, &mut archive, |n| bar.inc(n))?;
    bar.finish_and_clear();
    check_digest(&digest, YCRUNCHER_SHA256)?;
    println!("SHA-256 verified: {digest}");
    from_archive(&archive)
}

/// Load y-cruncher from a `.tar.xz` archive, or from a launcher that has its `Binaries` directory
/// beside it. Prints the digest, because Burnstick cannot vouch for files that the user supplies.
pub fn load(path: &Path) -> Result<YCruncherBundle> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let digest = hex::encode(Sha256::digest(&bytes));
    let note = if digest == YCRUNCHER_SHA256 {
        "matches the reviewed release"
    } else {
        "not a reviewed release: check the source yourself"
    };
    println!("y-cruncher file SHA-256: {digest} ({note})");

    if !is_elf(&bytes) {
        return from_archive(&bytes);
    }
    let dir = path.with_file_name(BINARIES);
    let mut binaries = Vec::new();
    if dir.is_dir() {
        read_host_dir(&dir, "", 0, &mut binaries)?;
    }
    YCruncherBundle::new(bytes, binaries).with_context(|| {
        format!(
            "{} needs its '{BINARIES}' directory beside it. Use the y-cruncher .tar.xz archive instead",
            path.display()
        )
    })
}

fn read_host_dir(
    dir: &Path,
    prefix: &str,
    depth: usize,
    out: &mut Vec<(String, Vec<u8>)>,
) -> Result<()> {
    ensure!(depth < MAX_DEPTH, "{} is nested too deeply", dir.display());
    for entry in fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        let rel = format!("{prefix}{name}");
        let kind = entry.file_type()?;
        if kind.is_dir() {
            read_host_dir(&entry.path(), &format!("{rel}/"), depth + 1, out)?;
        } else if kind.is_file() {
            out.push((rel, fs::read(entry.path())?));
        }
    }
    Ok(())
}

/// Extract the launcher and its `Binaries` directory from a y-cruncher `.tar.xz` archive.
fn from_archive(data: &[u8]) -> Result<YCruncherBundle> {
    ensure!(
        data.starts_with(b"\xFD7zXZ\x00"),
        "unrecognised y-cruncher file: expected a .tar.xz archive or a Linux ELF launcher"
    );
    let mut tar_bytes = Vec::new();
    lzma_rs::xz_decompress(&mut BufReader::new(Cursor::new(data)), &mut tar_bytes)
        .map_err(|e| anyhow!("decompress y-cruncher .tar.xz archive: {e:?}"))?;

    let mut launcher = None;
    let mut binaries = Vec::new();
    let mut archive = tar::Archive::new(Cursor::new(tar_bytes));
    for entry in archive.entries().context("read y-cruncher archive")? {
        let mut entry = entry?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path()?.into_owned();
        let mut parts = Vec::new();
        for part in path.components() {
            match part {
                Component::Normal(name) => parts.push(name.to_string_lossy().to_string()),
                Component::CurDir => {}
                _ => bail!("unsafe path in y-cruncher archive: {}", path.display()),
            }
        }
        // Drop the versioned top-level directory.
        let start = usize::from(parts.len() > 1 && parts[0] != BINARIES);
        match &parts[start..] {
            [name] if name == LAUNCHER => {
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes)?;
                launcher = Some(bytes);
            }
            [dir, rest @ ..] if dir == BINARIES && !rest.is_empty() => {
                ensure!(rest.len() <= MAX_DEPTH, "archive is nested too deeply");
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes)?;
                binaries.push((rest.join("/"), bytes));
            }
            _ => {}
        }
    }
    let launcher = launcher
        .ok_or_else(|| anyhow!("archive does not contain a Linux ELF 'y-cruncher' binary"))?;
    YCruncherBundle::new(launcher, binaries)
}

/// Copy the bundle to `/extras`.
pub(crate) fn install<T: ReadWriteSeek>(root: &Dir<'_, T>, bundle: &YCruncherBundle) -> Result<()> {
    let extras = root
        .create_dir("extras")
        .context("create /extras in BURNLOG")?;
    let binaries = extras.create_dir(BINARIES)?;
    for (path, bytes) in &bundle.binaries {
        if let Some((parents, _)) = path.rsplit_once('/') {
            let mut dir = binaries.clone();
            for part in parents.split('/') {
                dir = dir.create_dir(part)?;
            }
        }
        write_fat_file(&binaries, path, bytes)
            .with_context(|| format!("install y-cruncher {BINARIES}/{path}"))?;
    }
    // The launcher goes last, so an interrupted copy leaves no launcher without its programs.
    write_fat_file(&extras, LAUNCHER, &bundle.launcher)
}

/// Remove the launcher and `Binaries` from `/extras`. Returns `true` when a launcher was removed.
pub(crate) fn remove<T: ReadWriteSeek>(root: &Dir<'_, T>) -> Result<bool> {
    let extras = match root.open_dir("extras") {
        Ok(dir) => dir,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err).context("open /extras in BURNLOG"),
    };
    let removed = match extras.remove(LAUNCHER) {
        Ok(()) => true,
        Err(err) if err.kind() == ErrorKind::NotFound => false,
        Err(err) => return Err(err).context("remove /extras/y-cruncher"),
    };
    match extras.open_dir(BINARIES) {
        Ok(dir) => {
            clear_dir(&dir, 0)?;
            extras.remove(BINARIES)?;
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err).context("open /extras/Binaries"),
    }
    Ok(removed)
}

fn clear_dir<T: ReadWriteSeek>(dir: &Dir<'_, T>, depth: usize) -> Result<()> {
    ensure!(depth < MAX_DEPTH, "/extras/{BINARIES} is nested too deeply");
    let entries = dir
        .iter()
        .take(4096)
        .map(|e| e.map(|e| (e.file_name(), e.is_dir())))
        .collect::<std::io::Result<Vec<_>>>()?;
    for (name, is_dir) in entries {
        if name == "." || name == ".." {
            continue;
        }
        if is_dir {
            clear_dir(&dir.open_dir(&name)?, depth + 1)?;
        }
        dir.remove(&name)
            .with_context(|| format!("remove old y-cruncher file {name}"))?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn fake_bundle() -> YCruncherBundle {
        from_archive(&archive(&[
            ("y-cruncher v1/y-cruncher", b"\x7fELF launcher"),
            ("y-cruncher v1/Binaries/05-A64 ~ Kasumi", b"\x7fELF kasumi"),
            (
                "y-cruncher v1/Binaries/Digits/Gamma(\u{2153}).txt",
                b"digits",
            ),
            ("y-cruncher v1/Read Me.txt", b"ignored"),
        ]))
        .unwrap()
    }

    fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, bytes) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            builder.append_data(&mut header, path, *bytes).unwrap();
        }
        let tar = builder.into_inner().unwrap();
        let mut xz = Vec::new();
        lzma_rs::xz_compress(&mut Cursor::new(tar), &mut xz).unwrap();
        xz
    }

    #[test]
    fn archive_keeps_the_binaries_beside_the_launcher() {
        let bundle = fake_bundle();
        assert_eq!(bundle.launcher, b"\x7fELF launcher");
        let names: Vec<_> = bundle.binaries.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["05-A64 ~ Kasumi", "Digits/Gamma(\u{2153}).txt"]);
    }

    #[test]
    fn a_launcher_without_binaries_is_refused() {
        let err = from_archive(&archive(&[("y/y-cruncher", b"\x7fELF")])).unwrap_err();
        assert!(err.to_string().contains("Binaries"));

        let dir = tempfile::tempdir().unwrap();
        let launcher = dir.path().join("y-cruncher");
        fs::write(&launcher, b"\x7fELF launcher").unwrap();
        assert!(load(&launcher).is_err());

        fs::create_dir_all(dir.path().join("Binaries/Digits")).unwrap();
        fs::write(dir.path().join("Binaries/05-A64"), b"\x7fELF").unwrap();
        fs::write(dir.path().join("Binaries/Digits/Pi.txt"), b"3.14").unwrap();
        assert_eq!(load(&launcher).unwrap().binaries.len(), 2);
        assert!(from_archive(b"plain text").is_err());
    }

    #[test]
    fn only_the_pinned_host_and_digest_are_accepted() {
        check_url(YCRUNCHER_URL).unwrap();
        for url in [
            "https://evil.example/y-cruncher-static.tar.xz",
            "https://cdn.numberworld.org.evil.example/y-cruncher-static.tar.xz",
            "https://cdn.numberworld.org@evil.example/y-cruncher-static.tar.xz",
            "http://cdn.numberworld.org/y-cruncher-static.tar.xz",
        ] {
            assert!(check_url(url).is_err(), "{url} was accepted");
        }
        check_digest(YCRUNCHER_SHA256, YCRUNCHER_SHA256).unwrap();
        assert!(check_digest(&"0".repeat(64), YCRUNCHER_SHA256).is_err());
    }
}
