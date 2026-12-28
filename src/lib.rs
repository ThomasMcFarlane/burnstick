pub mod cli;
pub mod config;
pub mod devices;
pub mod doctor;
pub mod exfat;
pub mod flash;
pub mod gpt_fat;
pub mod logs;
#[cfg(target_os = "macos")]
pub mod macos_auth;
pub(crate) mod net;
pub mod release_signing;
pub mod sector_io;
pub mod target;
pub mod updater;
pub mod ventoy;
pub mod ycruncher;

/// Runtime version reported by Burnstick CLI, desktop GUI, updater, and flasher.
///
/// Release builds set `BURNSTICK_RELEASE_VERSION` from the git tag (`${GITHUB_REF_NAME#v}`),
/// falling back to `CARGO_PKG_VERSION` for local development builds.
pub const APP_VERSION: &str = match option_env!("BURNSTICK_RELEASE_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};

#[cfg(test)]
mod version_tests {
    use super::APP_VERSION;

    #[test]
    fn app_version_is_valid_semver() {
        assert!(!APP_VERSION.is_empty());
        crate::updater::parse_semver(APP_VERSION)
            .expect("APP_VERSION must parse as valid semver");
    }
}
