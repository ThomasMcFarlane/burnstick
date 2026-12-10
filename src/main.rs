mod cli;
mod config;
mod devices;
mod doctor;
mod flash;
mod gpt_fat;
mod logs;

use anyhow::Result;
use clap::Parser;
use cli::{Cli, Commands};
use flash::FlashOptions;

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::List => {
            let devs = devices::list_removable_devices()?;
            if devs.is_empty() {
                println!("No removable USB block devices found.");
            } else {
                println!("{:<22} {:<12} MODEL", "DEVICE", "SIZE");
                for dev in devs {
                    println!("{:<22} {:<12} {}", dev.path, dev.human_size(), dev.model);
                }
            }
            Ok(())
        }
        Commands::Flash {
            device,
            image,
            release,
            with_ycruncher,
            ycruncher_path,
            ycruncher_url,
            profile,
            memtest_passes,
            allow_non_removable,
            yes,
        } => flash::run_flash(FlashOptions {
            device,
            image,
            release,
            with_ycruncher,
            ycruncher_path,
            ycruncher_url,
            profile,
            memtest_passes,
            allow_non_removable,
            yes,
        }),
        Commands::InstallVentoy {
            device,
            image,
            release,
            with_ycruncher,
            ycruncher_path,
            ycruncher_url,
            profile,
            memtest_passes,
            allow_non_removable,
            yes,
        } => flash::run_install_ventoy(FlashOptions {
            device,
            image,
            release,
            with_ycruncher,
            ycruncher_path,
            ycruncher_url,
            profile,
            memtest_passes,
            allow_non_removable,
            yes,
        }),
        Commands::Doctor { image } => doctor::run_doctor(&image),
        Commands::Logs { path, machine } => {
            let passed = logs::run_logs_command(&path, machine.as_deref())?;
            if !passed {
                std::process::exit(1);
            }
            Ok(())
        }
    }
}
