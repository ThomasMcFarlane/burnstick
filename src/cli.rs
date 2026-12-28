use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "burnstick",
    version = crate::APP_VERSION,
    about = "Flash, inspect, and read logs from the burnstick USB hardware burn-in appliance"
)]
pub struct Cli {
    /// Mirror fatal errors to stdout so macOS Security.framework pipe capture receives them.
    #[arg(long, global = true, hide = true)]
    pub errors_to_stdout: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// List removable USB block devices on this host.
    List,

    /// Flash a burnstick image to a USB device, or append into free trailing GPT space.
    Flash {
        /// Target block device path (for example /dev/sdX, /dev/diskN, or \\.\PhysicalDriveN).
        #[arg(long)]
        device: PathBuf,

        /// Local .img/.img.zst file or HTTPS URL. Downloads the latest GitHub release if omitted.
        #[arg(long)]
        image: Option<String>,

        /// Expected SHA-256 digest of the --image file. Required for a URL.
        #[arg(long, requires = "image")]
        image_sha256: Option<String>,

        /// Download y-cruncher locally and inject it into BURNLOG (/extras/y-cruncher).
        #[arg(long)]
        with_ycruncher: bool,

        /// Local y-cruncher .tar.xz archive, or a launcher with its Binaries directory beside it.
        #[arg(long)]
        ycruncher_path: Option<PathBuf>,

        /// Erase the whole disk. Without this flag, Burnstick refuses to erase a disk that holds data.
        #[arg(long)]
        wipe: bool,

        /// Allow writing to a non-removable drive or regular file.
        #[arg(long)]
        allow_non_removable: bool,

        /// Skip the interactive confirmation prompt.
        #[arg(long, short = 'y')]
        yes: bool,

        /// Write the headless CI smoke profile into BURNLOG/burnstick.conf.
        #[arg(long, hide = true)]
        smoke: bool,

        /// Disable unified Ventoy installation and flash a dedicated 2-partition Burnstick image.
        #[arg(long)]
        no_ventoy: bool,

        /// Local Ventoy Linux .tar.gz release archive of the reviewed version (downloaded if omitted).
        #[arg(long)]
        ventoy_path: Option<PathBuf>,
    },

    /// Update BURNBOOT, burnstick.conf, or y-cruncher on an existing stick without touching Ventoy ISOs or BURNLOG history.
    Reconfigure {
        /// Target block device or disk image path.
        #[arg(long)]
        device: PathBuf,

        /// Optional local .img/.img.zst file or HTTPS URL to update BURNBOOT in place.
        #[arg(long)]
        image: Option<String>,

        /// Expected SHA-256 digest of the --image file. Required for a URL.
        #[arg(long, requires = "image")]
        image_sha256: Option<String>,

        /// Update burnstick.conf to a specific profile (quick, standard, thorough, smoke).
        #[arg(long)]
        profile: Option<String>,

        /// Download y-cruncher locally and inject it into BURNLOG (/extras/y-cruncher).
        #[arg(long)]
        with_ycruncher: bool,

        /// Local y-cruncher .tar.xz archive, or a launcher with its Binaries directory beside it.
        #[arg(long)]
        ycruncher_path: Option<PathBuf>,

        /// Remove /extras/y-cruncher from BURNLOG if present.
        #[arg(long)]
        remove_ycruncher: bool,

        /// Allow modifying a non-removable drive or regular file.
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

        /// Filter output to a specific component serial prefix (RAM DIMM, CPU, or motherboard).
        #[arg(long)]
        serial: Option<String>,
    },

    /// Check for or install the latest Burnstick CLI release from GitHub.
    Update {
        /// Check for updates without downloading or installing.
        #[arg(long)]
        check: bool,

        /// Release channel to query (`stable` or `canary`). Defaults to the running build's channel.
        #[arg(long, value_parser = ["stable", "canary"])]
        channel: Option<String>,

        /// Install the latest release even if it is older than this version.
        #[arg(long)]
        allow_downgrade: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_simplified_flash_flags() {
        let cli = Cli::try_parse_from([
            "burnstick",
            "flash",
            "--device",
            "/dev/sdb",
            "--image",
            "burnstick.img",
            "--image-sha256",
            "abc",
            "--with-ycruncher",
            "--wipe",
            "--allow-non-removable",
            "-y",
            "--smoke",
        ])
        .expect("parse flash flags");

        match cli.command {
            Commands::Flash {
                device,
                image,
                image_sha256,
                with_ycruncher,
                ycruncher_path,
                wipe,
                allow_non_removable,
                yes,
                smoke,
                no_ventoy,
                ventoy_path,
            } => {
                assert_eq!(device, PathBuf::from("/dev/sdb"));
                assert_eq!(image.as_deref(), Some("burnstick.img"));
                assert_eq!(image_sha256.as_deref(), Some("abc"));
                assert!(with_ycruncher);
                assert!(ycruncher_path.is_none());
                assert!(wipe);
                assert!(allow_non_removable);
                assert!(yes);
                assert!(smoke);
                assert!(!no_ventoy);
                assert!(ventoy_path.is_none());
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn rejects_removed_flags_and_subcommands() {
        assert!(
            Cli::try_parse_from(["burnstick", "install-ventoy", "--device", "/dev/sdb"]).is_err()
        );
        assert!(Cli::try_parse_from([
            "burnstick",
            "flash",
            "--device",
            "/dev/sdb",
            "--profile",
            "quick"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "burnstick",
            "flash",
            "--device",
            "/dev/sdb",
            "--memtest-passes",
            "2"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "burnstick",
            "flash",
            "--device",
            "/dev/sdb",
            "--release",
            "v0.2.0"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "burnstick",
            "flash",
            "--device",
            "/dev/sdb",
            "--ycruncher-url",
            "https://example.com/yc.tar.xz"
        ])
        .is_err());
    }

    #[test]
    fn parses_logs_serial_filter_flag() {
        let cli = Cli::try_parse_from([
            "burnstick",
            "logs",
            "--path",
            "/mnt/burnlog",
            "--machine",
            "deadbeef",
            "--serial",
            "DIMM-SN",
        ])
        .expect("parse logs flags");

        match cli.command {
            Commands::Logs {
                path,
                machine,
                serial,
            } => {
                assert_eq!(path, PathBuf::from("/mnt/burnlog"));
                assert_eq!(machine.as_deref(), Some("deadbeef"));
                assert_eq!(serial.as_deref(), Some("DIMM-SN"));
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parses_update_subcommand_flags() {
        let cli = Cli::try_parse_from(["burnstick", "update"]).expect("parse update");
        match cli.command {
            Commands::Update {
                check,
                channel,
                allow_downgrade,
            } => {
                assert!(!check);
                assert!(!allow_downgrade);
                assert!(channel.is_none());
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let cli_check =
            Cli::try_parse_from(["burnstick", "update", "--check", "--channel", "canary"])
                .expect("parse update --check --channel canary");
        match cli_check.command {
            Commands::Update { check, channel, .. } => {
                assert!(check);
                assert_eq!(channel.as_deref(), Some("canary"));
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }
}
