use anyhow::Result;
use burnstick::cli::{Cli, Commands};
use burnstick::config::{BurnstickConfig, Profile};
use burnstick::flash::{FlashOptions, ReconfigureOptions};
use burnstick::updater::TargetKind;
use burnstick::{devices, doctor, flash, logs, updater};
use clap::Parser;

fn main() -> Result<()> {
    let cli = Cli::parse();
    let errors_to_stdout = cli.errors_to_stdout;
    if let Err(err) = run(cli) {
        if errors_to_stdout {
            println!("Error: {err:?}");
            std::process::exit(1);
        }
        return Err(err);
    }
    Ok(())
}

fn run(cli: Cli) -> Result<()> {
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
        Commands::Update { check, channel } => {
            let selected_channel = match channel.as_deref() {
                Some("stable") => updater::ReleaseChannel::Stable,
                Some("canary") => updater::ReleaseChannel::Canary,
                _ => updater::ReleaseChannel::default_for_version(env!("CARGO_PKG_VERSION")),
            };
            let info = updater::check_for_updates_on_channel(TargetKind::Cli, selected_channel)?;
            println!("Current version: {}", info.current_version);
            println!("Channel:         {}", selected_channel.label());
            println!(
                "Latest release:  {} ({})",
                info.latest_version, info.tag_name
            );
            if !info.release_url.is_empty() {
                println!("Release URL:     {}", info.release_url);
            }

            if !info.can_install() {
                println!("Burnstick is already up to date.");
                return Ok(());
            }

            if check {
                if info.update_available {
                    println!(
                        "Update available: {} -> {} ({}).",
                        info.current_version, info.latest_version, info.asset_name
                    );
                } else {
                    println!(
                        "Channel switch available: {} -> {} ({}).",
                        info.current_version, info.latest_version, info.asset_name
                    );
                }
                if !info.release_notes.trim().is_empty() {
                    println!("\nRelease notes:\n{}", info.release_notes.trim());
                }
                return Ok(());
            }

            let staging_dir = tempfile::tempdir()?;
            println!("Downloading {}...", info.asset_name);
            let downloaded = updater::download_and_verify_update(&info, staging_dir.path())?;
            if info.checksums_url.is_some() {
                println!("SHA-256 checksum verified.");
            }
            let status = updater::apply_update(&info, &downloaded, TargetKind::Cli)?;
            println!("{status}");
            Ok(())
        }
    }
}
