//! Runs the bundled `burnstick` CLI as root on macOS without trusting the app bundle.
//!
//! See `desktop-gui/macos/README.md` for the threat model and the `SMAppService` plan.

#[cfg(any(target_os = "macos", all(test, unix)))]
mod imp {
    use std::path::Path;

    /// Bash is protected by System Integrity Protection, so a user cannot replace it.
    pub const SHELL: &str = "/bin/bash";
    pub const SCRIPT: &str = include_str!("../macos/run-verified-helper.sh");
    const REQUIREMENT: &str = include_str!("../macos/helper.requirement");

    pub fn requirement() -> &'static str {
        REQUIREMENT.trim()
    }

    /// Arguments for [`SHELL`]. The helper path and its arguments stay positional, so the
    /// shell never parses them. `-p` keeps root rights and ignores `BASH_ENV`.
    pub fn shell_args(script: &str, helper: &Path, args: &[String]) -> Vec<String> {
        let mut out = vec![
            "-p".to_string(),
            "-c".to_string(),
            script.to_string(),
            "burnstick-helper".to_string(),
            helper.to_string_lossy().into_owned(),
            requirement().to_string(),
        ];
        out.extend_from_slice(args);
        out
    }
}

/// Ask for administrator rights, then verify and run `helper` with `args` as root.
#[cfg(target_os = "macos")]
pub fn run_verified_helper(helper: &std::path::Path, args: &[String]) -> Result<String, String> {
    use std::sync::{Mutex, PoisonError};

    // `execute_privileged` waits for any child process, so two calls at once could swap results.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);

    burnstick::macos_auth::execute_privileged(
        std::path::Path::new(imp::SHELL),
        &imp::shell_args(imp::SCRIPT, helper, args),
    )
    .map_err(|e| format!("{e:#}"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::imp::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    fn write_executable(path: &Path, body: &str) {
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Run the real script as the current user, with a staging root in `dir`.
    fn run(dir: &Path, codesign: &str, helper: &Path, args: &[&str]) -> Output {
        let staging = dir.join("staging");
        fs::create_dir_all(&staging).unwrap();
        let mut script = SCRIPT
            .replace("/private/var/root", staging.to_str().unwrap())
            .replace("/usr/bin/codesign", codesign);
        if !cfg!(target_os = "macos") {
            script = script.replace("/bin/cp -X", "/bin/cp");
        }
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let out = Command::new(SHELL)
            .args(shell_args(&script, helper, &args))
            .output()
            .unwrap();
        assert_eq!(
            fs::read_dir(&staging).unwrap().count(),
            0,
            "the staged helper must be removed"
        );
        out
    }

    fn fake_helper(dir: &Path) -> (PathBuf, PathBuf) {
        let marker = dir.join("helper-ran");
        let helper = dir.join("burnstick");
        write_executable(
            &helper,
            &format!(
                "#!/bin/sh\ntouch '{}'\nprintf '%s|' \"$0\" \"$@\"\nexit 7\n",
                marker.display()
            ),
        );
        (helper, marker)
    }

    #[test]
    fn rejected_signature_never_runs_the_helper() {
        let dir = tempfile::tempdir().unwrap();
        let (helper, marker) = fake_helper(dir.path());
        let out = run(dir.path(), "/usr/bin/false", &helper, &["doctor"]);
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stdout).contains("not signed by"));
        assert!(!marker.exists());
    }

    #[test]
    fn verified_copy_runs_with_literal_arguments_and_exit_status() {
        let dir = tempfile::tempdir().unwrap();
        let (helper, marker) = fake_helper(dir.path());
        // The bundled file is swapped after the copy is verified. The copy must still run.
        let codesign = dir.path().join("codesign");
        write_executable(
            &codesign,
            &format!("#!/bin/sh\necho 'echo SWAPPED' > '{}'\n", helper.display()),
        );
        let hostile = "x'; echo INJECTED; $(id) ";
        let out = run(
            dir.path(),
            codesign.to_str().unwrap(),
            &helper,
            &["flash", hostile],
        );
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(out.status.code(), Some(7), "{stdout}");
        assert!(marker.exists());
        assert!(stdout.contains("/staging/burnstick-helper."), "{stdout}");
        assert!(stdout.ends_with(&format!("|flash|{hostile}|")), "{stdout}");
        assert!(!stdout.contains("SWAPPED"));
    }

    #[test]
    fn requirement_pins_developer_id_and_team() {
        assert!(requirement().contains("anchor apple generic"));
        assert!(requirement().contains("certificate leaf[subject.OU] = \"3HAUJ9AR87\""));
        assert!(!requirement().contains('\n'));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_codesign_rejects_other_code() {
        let dir = tempfile::tempdir().unwrap();
        let (helper, marker) = fake_helper(dir.path());
        let out = run(dir.path(), "/usr/bin/codesign", &helper, &["doctor"]);
        assert_eq!(out.status.code(), Some(1));
        assert!(!marker.exists());

        // Exit status 3 means that the requirement was parsed and did not match.
        let status = Command::new("/usr/bin/codesign")
            .args(["--verify", "-R", &format!("={}", requirement()), "/bin/ls"])
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(3));
    }
}
