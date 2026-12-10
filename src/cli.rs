use crate::config::Profile;
use crate::flash::DEFAULT_YCRUNCHER_URL;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "burnstick",
    version,
    about = "Flash, inspect, and read logs from the burnstick USB hardware burn-in appliance"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// List removable USB block devices on this host.
    List,

    /// Flash a burnstick image to a USB device and patch BURNLOG configuration.
    Flash {
        /// Target block device path (for example /dev/sdX, /dev/diskN, or \\.\PhysicalDriveN).
        #[arg(long)]
        device: PathBuf,

        /// Local .img/.img.zst file or HTTP(S) URL. Downloads the GitHub release if omitted.
        #[arg(long)]
        image: Option<String>,

        /// GitHub release tag to download (defaults to latest).
        #[arg(long, default_value = "latest")]
        release: String,

        /// Download y-cruncher locally and inject it into BURNLOG (/extras/y-cruncher).
        #[arg(long)]
        with_ycruncher: bool,

        /// Local y-cruncher .tar.xz archive or Linux x86_64 ELF binary to inject into BURNLOG.
        #[arg(long)]
        ycruncher_path: Option<PathBuf>,

        /// Custom download URL for y-cruncher when --with-ycruncher is set.
        #[arg(long, default_value = DEFAULT_YCRUNCHER_URL)]
        ycruncher_url: String,

        /// Burn-in duration profile to write into /burnstick.conf.
        #[arg(long, value_enum, default_value_t = Profile::Standard)]
        profile: Profile,

        /// Override the number of MemTest86+ passes before auto-reboot.
        #[arg(long)]
        memtest_passes: Option<u32>,

        /// Allow writing to a non-removable drive or regular file.
        #[arg(long)]
        allow_non_removable: bool,

        /// Skip the interactive confirmation prompt.
        #[arg(long, short = 'y')]
        yes: bool,
    },

    /// Install BURNBOOT and BURNLOG into a Ventoy USB drive's trailing reserved space without touching Ventoy partitions.
    InstallVentoy {
        /// Target Ventoy block device path (for example /dev/sdX, /dev/diskN, or \\.\PhysicalDriveN).
        #[arg(long)]
        device: PathBuf,

        /// Local .img/.img.zst file or HTTP(S) URL. Downloads the GitHub release if omitted.
        #[arg(long)]
        image: Option<String>,

        /// GitHub release tag to download (defaults to latest).
        #[arg(long, default_value = "latest")]
        release: String,

        /// Download y-cruncher locally and inject it into BURNLOG (/extras/y-cruncher).
        #[arg(long)]
        with_ycruncher: bool,

        /// Local y-cruncher .tar.xz archive or Linux x86_64 ELF binary to inject into BURNLOG.
        #[arg(long)]
        ycruncher_path: Option<PathBuf>,

        /// Custom download URL for y-cruncher when --with-ycruncher is set.
        #[arg(long, default_value = DEFAULT_YCRUNCHER_URL)]
        ycruncher_url: String,

        /// Burn-in duration profile to write into /burnstick.conf.
        #[arg(long, value_enum, default_value_t = Profile::Standard)]
        profile: Profile,

        /// Override the number of MemTest86+ passes before auto-reboot.
        #[arg(long)]
        memtest_passes: Option<u32>,

        /// Allow writing to a non-removable drive or regular file.
        #[arg(long)]
        allow_non_removable: bool,

        /// Skip the interactive confirmation prompt.
        #[arg(long, short = 'y')]
        yes: bool,
    },

    /// Inspect a burnstick .img file and validate GPT, BURNBOOT, and BURNLOG.
    Doctor {
        /// Path to the raw .img file to inspect.
        image: PathBuf,
    },

    /// Read burn-in logs and print a PASS/FAIL and fault-isolation summary.
    Logs {
        /// Path to a mounted BURNLOG directory or a raw .img file.
        #[arg(long)]
        path: PathBuf,

        /// Filter output to a specific machine hash prefix.
        #[arg(long)]
        machine: Option<String>,
    },
}
