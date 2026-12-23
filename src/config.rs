use anyhow::{bail, Context, Result};
use std::fmt;

/// GRUB rejects an environment block without this exact first line.
const GRUBENV_HEADER: &str = "# GRUB Environment Block\n";
const GRUBENV_LEN: usize = 1024;
/// The variables that `image/grub/grub.cfg` loads.
const GRUBENV_KEYS: [&str; 2] = ["next_boot", "MEMTEST_PASSES"];

/// Burn-in duration profile written to `burnstick.conf`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// Short verification run (~5 minutes total).
    Quick,
    /// Default burn-in profile (~2 hours plus MemTest86+ passes).
    Standard,
    /// Overnight burn-in profile.
    Thorough,
    /// Minimal CI smoke profile (~15 seconds total).
    Smoke,
}

impl Profile {
    pub fn as_str(&self) -> &'static str {
        match self {
            Profile::Quick => "quick",
            Profile::Standard => "standard",
            Profile::Thorough => "thorough",
            Profile::Smoke => "smoke",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "quick" => Ok(Profile::Quick),
            "standard" => Ok(Profile::Standard),
            "thorough" => Ok(Profile::Thorough),
            "smoke" => Ok(Profile::Smoke),
            other => bail!("unknown burnstick profile: {other}"),
        }
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Configuration persisted at `/burnstick.conf` on the `BURNLOG` partition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BurnstickConfig {
    pub profile: Profile,
    pub memtest_passes: u32,
    pub stressapptest_secs: u64,
    pub ycruncher_secs: u64,
    pub stress_ng_mem_secs: u64,
    pub cpu_stress_secs: u64,
    pub per_core_secs: u64,
    pub auto_reboot_after_memtest: bool,
    pub poweroff_on_complete: bool,
}

impl BurnstickConfig {
    /// Build default timings for the selected profile.
    pub fn for_profile(profile: Profile) -> Self {
        match profile {
            Profile::Quick => Self {
                profile,
                memtest_passes: 1,
                stressapptest_secs: 60,
                ycruncher_secs: 60,
                stress_ng_mem_secs: 60,
                cpu_stress_secs: 60,
                per_core_secs: 15,
                auto_reboot_after_memtest: true,
                poweroff_on_complete: false,
            },
            Profile::Standard => Self {
                profile,
                memtest_passes: 4,
                stressapptest_secs: 1800,
                ycruncher_secs: 1800,
                stress_ng_mem_secs: 1800,
                cpu_stress_secs: 1200,
                per_core_secs: 60,
                auto_reboot_after_memtest: true,
                poweroff_on_complete: false,
            },
            Profile::Thorough => Self {
                profile,
                memtest_passes: 8,
                stressapptest_secs: 7200,
                ycruncher_secs: 7200,
                stress_ng_mem_secs: 7200,
                cpu_stress_secs: 3600,
                per_core_secs: 180,
                auto_reboot_after_memtest: true,
                poweroff_on_complete: false,
            },
            Profile::Smoke => Self {
                profile,
                memtest_passes: 0,
                stressapptest_secs: 5,
                ycruncher_secs: 5,
                stress_ng_mem_secs: 5,
                cpu_stress_secs: 5,
                per_core_secs: 2,
                auto_reboot_after_memtest: true,
                poweroff_on_complete: true,
            },
        }
    }

    /// Render the shell-sourceable `burnstick.conf` file.
    pub fn to_conf_string(&self) -> String {
        let auto_reboot = if self.auto_reboot_after_memtest { 1 } else { 0 };
        let poweroff = if self.poweroff_on_complete { 1 } else { 0 };
        format!(
            "# Burnstick configuration\n\
             PROFILE={}\n\
             MEMTEST_PASSES={}\n\
             STRESSAPPTEST_SECS={}\n\
             YCRUNCHER_SECS={}\n\
             STRESS_NG_MEM_SECS={}\n\
             CPU_STRESS_SECS={}\n\
             PER_CORE_SECS={}\n\
             AUTO_REBOOT_AFTER_MEMTEST={}\n\
             POWEROFF_ON_COMPLETE={}\n",
            self.profile.as_str(),
            self.memtest_passes,
            self.stressapptest_secs,
            self.ycruncher_secs,
            self.stress_ng_mem_secs,
            self.cpu_stress_secs,
            self.per_core_secs,
            auto_reboot,
            poweroff,
        )
    }

    /// Render `BURNLOG/grubenv`, the 1024-byte environment block that GRUB reads with `load_env`.
    ///
    /// The next boot always opens Linux, which then arms MemTest86+ itself. Other variables of
    /// `existing` stay, unless they no longer fit in the block.
    pub fn to_grubenv(&self, existing: &str) -> Vec<u8> {
        let mut block = format!(
            "{GRUBENV_HEADER}next_boot=linux\nMEMTEST_PASSES={}\n",
            self.memtest_passes
        );
        for line in existing.lines() {
            let keep = line_key(line).is_some_and(|key| !GRUBENV_KEYS.contains(&key));
            if keep && block.len() + line.len() < GRUBENV_LEN {
                block.push_str(line);
                block.push('\n');
            }
        }
        let mut block = block.into_bytes();
        block.resize(GRUBENV_LEN, b'#');
        block
    }

    /// Parse a `burnstick.conf` string into a typed configuration.
    pub fn from_conf_str(input: &str) -> Result<Self> {
        let mut cfg = Self::for_profile(Profile::Standard);
        for raw_line in input.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, val)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let val = val.trim().trim_matches('"').trim_matches('\'');
            match key {
                "PROFILE" => cfg.profile = Profile::parse(val)?,
                "MEMTEST_PASSES" => {
                    cfg.memtest_passes = val.parse().context("invalid MEMTEST_PASSES")?
                }
                "STRESSAPPTEST_SECS" => {
                    cfg.stressapptest_secs = val.parse().context("invalid STRESSAPPTEST_SECS")?
                }
                "YCRUNCHER_SECS" => {
                    cfg.ycruncher_secs = val.parse().context("invalid YCRUNCHER_SECS")?
                }
                "STRESS_NG_MEM_SECS" => {
                    cfg.stress_ng_mem_secs = val.parse().context("invalid STRESS_NG_MEM_SECS")?
                }
                "CPU_STRESS_SECS" => {
                    cfg.cpu_stress_secs = val.parse().context("invalid CPU_STRESS_SECS")?
                }
                "PER_CORE_SECS" => {
                    cfg.per_core_secs = val.parse().context("invalid PER_CORE_SECS")?
                }
                "AUTO_REBOOT_AFTER_MEMTEST" => {
                    cfg.auto_reboot_after_memtest = parse_bool(val)?;
                }
                "POWEROFF_ON_COMPLETE" => {
                    cfg.poweroff_on_complete = parse_bool(val)?;
                }
                _ => {}
            }
        }
        Ok(cfg)
    }
}

/// Return the key of a `KEY=value` line.
fn line_key(line: &str) -> Option<&str> {
    let line = line.trim();
    if line.starts_with('#') {
        return None;
    }
    line.split_once('=').map(|(key, _)| key.trim())
}

/// Replace the keys of `updates` in `existing`. Comments, unknown keys and their order stay.
pub fn merge_keys(existing: &str, updates: &str) -> String {
    let mut pending: Vec<(&str, &str)> = updates
        .lines()
        .filter_map(|line| Some((line_key(line)?, line)))
        .collect();
    if existing.trim().is_empty() {
        return updates.to_string();
    }
    let known: Vec<&str> = pending.iter().map(|(key, _)| *key).collect();
    let mut out = String::new();
    for line in existing.lines() {
        match line_key(line).filter(|key| known.contains(key)) {
            // A repeated key would override the new value, so only the first one stays.
            Some(key) => {
                if let Some(at) = pending.iter().position(|(k, _)| *k == key) {
                    out.push_str(pending.remove(at).1);
                    out.push('\n');
                }
            }
            None => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    for (_, line) in pending {
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Add the keys of `defaults` that `existing` does not set.
pub fn fill_missing_keys(existing: &str, defaults: &str) -> String {
    let present: Vec<&str> = existing.lines().filter_map(line_key).collect();
    let missing: String = defaults
        .lines()
        .filter(|line| match line_key(line) {
            Some(key) => !present.contains(&key),
            None => existing.trim().is_empty(),
        })
        .map(|line| format!("{line}\n"))
        .collect();
    merge_keys(existing, &missing)
}

fn parse_bool(val: &str) -> Result<bool> {
    match val.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" => Ok(true),
        "0" | "false" | "no" => Ok(false),
        other => bail!("invalid boolean value: {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_round_trip_all_profiles() {
        for profile in [
            Profile::Quick,
            Profile::Standard,
            Profile::Thorough,
            Profile::Smoke,
        ] {
            let cfg = BurnstickConfig::for_profile(profile);
            let rendered = cfg.to_conf_string();
            let parsed = BurnstickConfig::from_conf_str(&rendered).expect("parse config");
            assert_eq!(parsed, cfg);
        }
    }

    #[test]
    fn standard_profile_has_expected_defaults() {
        let cfg = BurnstickConfig::for_profile(Profile::Standard);
        assert_eq!(cfg.memtest_passes, 4);
        assert_eq!(cfg.stressapptest_secs, 1800);
        assert_eq!(cfg.ycruncher_secs, 1800);
        assert_eq!(cfg.stress_ng_mem_secs, 1800);
        assert_eq!(cfg.cpu_stress_secs, 1200);
        assert_eq!(cfg.per_core_secs, 60);
        assert!(cfg.auto_reboot_after_memtest);
        assert!(!cfg.poweroff_on_complete);
    }

    #[test]
    fn quick_and_thorough_profiles_differ_as_expected() {
        let quick = BurnstickConfig::for_profile(Profile::Quick);
        let thorough = BurnstickConfig::for_profile(Profile::Thorough);
        assert!(quick.stressapptest_secs < thorough.stressapptest_secs);
        assert!(quick.memtest_passes < thorough.memtest_passes);
        assert_eq!(quick.profile, Profile::Quick);
        assert_eq!(thorough.profile, Profile::Thorough);
    }

    #[test]
    fn merging_keeps_unknown_keys_comments_and_order() {
        let existing = "# my notes\r\nPROFILE=quick\nUI_MODE=tui\nMEMTEST_PASSES=9\nDISPLAY_ROTATION=90\nPROFILE=smoke\n";
        let cfg = BurnstickConfig::for_profile(Profile::Thorough);
        let merged = merge_keys(existing, &cfg.to_conf_string());
        assert!(merged.starts_with(
            "# my notes\nPROFILE=thorough\nUI_MODE=tui\nMEMTEST_PASSES=8\nDISPLAY_ROTATION=90\n"
        ));
        assert_eq!(merged.matches("PROFILE=").count(), 1);
        assert_eq!(BurnstickConfig::from_conf_str(&merged).unwrap(), cfg);
        // Merging the same values again changes nothing.
        assert_eq!(merge_keys(&merged, &cfg.to_conf_string()), merged);

        let filled = fill_missing_keys(existing, &cfg.to_conf_string());
        assert!(filled.contains("MEMTEST_PASSES=9\n"));
        assert!(!filled.contains("MEMTEST_PASSES=8"));
        assert!(filled.contains("STRESSAPPTEST_SECS=7200\n"));
        assert_eq!(
            fill_missing_keys("", &cfg.to_conf_string()),
            cfg.to_conf_string()
        );
    }

    #[test]
    fn grubenv_is_an_exact_grub_environment_block() {
        let cfg = BurnstickConfig::for_profile(Profile::Thorough);
        let fresh = cfg.to_grubenv("");
        assert_eq!(fresh.len(), 1024);
        let vars = b"# GRUB Environment Block\nnext_boot=linux\nMEMTEST_PASSES=8\n";
        assert!(fresh.starts_with(vars));
        assert!(fresh[vars.len()..].iter().all(|b| *b == b'#'));
        // Writing the same values again changes nothing.
        assert_eq!(cfg.to_grubenv(std::str::from_utf8(&fresh).unwrap()), fresh);
    }

    #[test]
    fn grubenv_keeps_other_variables_that_fit() {
        let cfg = BurnstickConfig::for_profile(Profile::Quick);
        let env = "# GRUB Environment Block\n# WARNING: Do not edit\nsaved_entry=linux\n\
                   next_boot=memtest\nMEMTEST_PASSES=9\nMEMTEST_PASSES=7\n####";
        let block = String::from_utf8(cfg.to_grubenv(env)).unwrap();
        assert_eq!(block.len(), 1024);
        assert_eq!(
            block.trim_end_matches('#'),
            "# GRUB Environment Block\nnext_boot=linux\nMEMTEST_PASSES=1\nsaved_entry=linux\n"
        );

        // The block never grows. Variables that fill it exactly stay, longer ones do not.
        let vars_len = "# GRUB Environment Block\nnext_boot=linux\nMEMTEST_PASSES=1\n".len();
        let exact = format!("a={}", "x".repeat(1024 - vars_len - 3));
        let block = cfg.to_grubenv(&exact);
        assert_eq!(block.len(), 1024);
        assert!(block.ends_with(b"x\n"));
        assert_eq!(cfg.to_grubenv(&format!("{exact}x")), cfg.to_grubenv(""));
    }
}
