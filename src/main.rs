use anyhow::Result;
use burnstick::cli::{Cli, Commands};
use burnstick::config::{BurnstickConfig, Profile};
use burnstick::flash::{FlashOptions, ReconfigureOptions};
use burnstick::{devices, doctor, flash, logs};
use clap::Parser;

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
            with_ycruncher,
            ycruncher_path,
            wipe,
            allow_non_removable,
            yes,
            smoke,
            no_ventoy,
            ventoy_path,
        } => flash::run_flash(FlashOptions {
            device,
            image,
            with_ycruncher,
            ycruncher_path,
            wipe,
            allow_non_removable,
            yes,
            smoke,
            no_ventoy,
            ventoy_path,
        }),
        Commands::Reconfigure {
            device,
            image,
            profile,
            with_ycruncher,
            ycruncher_path,
            remove_ycruncher,
            allow_non_removable,
            yes,
        } => {
            let config = match profile {
                Some(p) => Some(BurnstickConfig::for_profile(Profile::parse(&p)?)),
                None => None,
            };
            let report = flash::reconfigure_stick(
                &device,
                ReconfigureOptions {
                    image,
                    config,
                    with_ycruncher,
                    ycruncher_path,
                    remove_ycruncher,
                    allow_non_removable,
                    yes,
                },
            )?;
            println!("Reconfigure complete on {}:", device.display());
            println!("  BURNBOOT updated: {}", report.updated_burnboot);
            println!(
                "  Ventoy launcher updated: {}",
                report.updated_ventoy_launcher
            );
            println!("  burnstick.conf updated: {}", report.updated_config);
            println!("  y-cruncher injected: {}", report.updated_ycruncher);
            println!("  y-cruncher removed: {}", report.removed_ycruncher);
            Ok(())
        }
        Commands::Doctor { image } => doctor::run_doctor(&image),
        Commands::Logs {
            path,
            machine,
            serial,
        } => {
            let passed = logs::run_logs_command(&path, machine.as_deref(), serial.as_deref())?;
            if !passed {
                std::process::exit(1);
            }
            Ok(())
        }
    }
}
