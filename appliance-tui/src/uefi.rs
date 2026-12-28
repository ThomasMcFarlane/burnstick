use crate::config::write_grubenv_linux;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::Command;

pub const MEMTEST_RESULT_VAR_NAME: &str =
    "BurnstickMemtestResult-b7e3c914-5a2d-4f88-9c12-6e4b8a7d3f01";
pub const OS_INDICATIONS_VAR_NAME: &str = "OsIndications-8be4df61-93ca-11d2-aa0d-00e098032b8c";
pub const BOOT_CURRENT_VAR_NAME: &str = "BootCurrent-8be4df61-93ca-11d2-aa0d-00e098032b8c";
pub const BOOT_NEXT_VAR_NAME: &str = "BootNext-8be4df61-93ca-11d2-aa0d-00e098032b8c";

const MEMTEST_MAGIC: u32 = 0x4253_4D54; // "BSMT"
const MEMTEST_FLAG_STARTED: u32 = 0x0000_0001;
const MEMTEST_FLAG_RUNTIME_OK: u32 = 0x0000_0002;
const MEMTEST_FLAG_COMPLETED: u32 = 0x0000_0004;
const EFI_VAR_ATTRS_NV_BS_RT: u32 = 0x0000_0007;
const EFI_OS_INDICATIONS_BOOT_TO_FW_UI: u64 = 0x0000_0000_0000_0001;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemtestResult {
    pub status: String,
    pub passes_completed: u32,
    pub error_count: u64,
    pub elapsed_secs: u64,
    pub first_err_addr: String,
    pub last_err_addr: String,
    pub source: String,
    pub detail: String,
}

impl MemtestResult {
    #[cfg(test)]
    pub fn missing_nvram() -> Self {
        Self::missing_nvram_with_reason(
            "MemTest86+ did not record a UEFI NVRAM result (possible crash/lockup or non-persistent NVRAM)",
        )
    }

    pub fn missing_nvram_with_reason(reason: impl Into<String>) -> Self {
        Self {
            status: "INCONCLUSIVE".to_string(),
            passes_completed: 0,
            error_count: 0,
            elapsed_secs: 0,
            first_err_addr: "0x0".to_string(),
            last_err_addr: "0x0".to_string(),
            source: "missing_nvram_result".to_string(),
            detail: reason.into(),
        }
    }

    pub fn passed(&self) -> bool {
        self.status.eq_ignore_ascii_case("PASS") && self.error_count == 0
    }

    /// No result reached Linux, so MemTest86+ says nothing about the RAM.
    pub fn inconclusive(&self) -> bool {
        self.status.eq_ignore_ascii_case("INCONCLUSIVE") && self.error_count == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerAction {
    ShutDown,
    RebootToBios,
    RebootToVentoy,
    RebootNormally,
    RebootToMemtest,
}

/// Parse a 52-byte efivarfs payload (4-byte attributes + 48-byte `burnstick_memtest_result_t`).
pub fn parse_memtest_nvram_bytes(bytes: &[u8]) -> Result<MemtestResult, String> {
    if bytes.len() < 52 {
        return Err(format!(
            "BurnstickMemtestResult too small ({} bytes, need >= 52)",
            bytes.len()
        ));
    }

    let magic = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    if magic != MEMTEST_MAGIC {
        return Err(format!("invalid MemTest86+ NVRAM magic: 0x{magic:08x}"));
    }

    let version = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    if version != 1 {
        return Err(format!("unsupported MemTest86+ NVRAM version: {version}"));
    }

    let passes = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
    let flags = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
    let errors = u64::from_le_bytes(bytes[20..28].try_into().unwrap());
    let elapsed = u64::from_le_bytes(bytes[28..36].try_into().unwrap());
    let first_addr = u64::from_le_bytes(bytes[36..44].try_into().unwrap());
    let last_addr = u64::from_le_bytes(bytes[44..52].try_into().unwrap());

    if passes == 0 && errors == 0 && (flags & MEMTEST_FLAG_COMPLETED) == 0 && flags != 0 {
        let detail = if (flags & MEMTEST_FLAG_RUNTIME_OK) != 0 {
            format!(
                "MemTest86+ started and runtime UEFI NVRAM succeeded (flags=0x{flags:x}), but completion was not recorded (test interrupted or post-test SetVariable failed)"
            )
        } else if (flags & MEMTEST_FLAG_STARTED) != 0 {
            format!(
                "MemTest86+ started (pre-ExitBootServices NVRAM OK, flags=0x{flags:x}), but runtime UEFI SetVariable failed after ExitBootServices"
            )
        } else {
            format!("MemTest86+ did not record completion (flags=0x{flags:x})")
        };
        return Ok(MemtestResult {
            status: "INCONCLUSIVE".to_string(),
            passes_completed: 0,
            error_count: 0,
            elapsed_secs: elapsed,
            first_err_addr: format!("0x{first_addr:x}"),
            last_err_addr: format!("0x{last_addr:x}"),
            source: "uefi_nvram_incomplete".to_string(),
            detail,
        });
    }

    let status = if errors > 0 || passes == 0 {
        "FAIL"
    } else {
        "PASS"
    };

    Ok(MemtestResult {
        status: status.to_string(),
        passes_completed: passes,
        error_count: errors,
        elapsed_secs: elapsed,
        first_err_addr: format!("0x{first_addr:x}"),
        last_err_addr: format!("0x{last_addr:x}"),
        source: "uefi_nvram".to_string(),
        detail: String::new(),
    })
}

pub fn parse_memtest_nvram_file(efivars_dir: &Path) -> Result<MemtestResult, String> {
    let path = efivars_dir.join(MEMTEST_RESULT_VAR_NAME);
    let bytes = fs::read(&path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    parse_memtest_nvram_bytes(&bytes)
}

fn clear_immutable_flag(path: &Path) {
    if path.exists() {
        let _ = Command::new("chattr").arg("-i").arg(path).status();
    }
}

pub fn clear_memtest_nvram_var(efivars_dir: &Path) -> Result<(), String> {
    let path = efivars_dir.join(MEMTEST_RESULT_VAR_NAME);
    clear_immutable_flag(&path);
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("could not clear the old MemTest86+ result: {e}"))
        }
        _ => Ok(()),
    }
}

pub fn set_bootnext_to_current(efivars_dir: &Path) -> Result<u16, String> {
    let cur_path = efivars_dir.join(BOOT_CURRENT_VAR_NAME);
    let next_path = efivars_dir.join(BOOT_NEXT_VAR_NAME);

    let cur_bytes = fs::read(&cur_path)
        .map_err(|e| format!("BootCurrent unavailable at {}: {e}", cur_path.display()))?;
    if cur_bytes.len() < 6 {
        return Err(format!("BootCurrent too small ({} bytes)", cur_bytes.len()));
    }

    let boot_num = u16::from_le_bytes([cur_bytes[4], cur_bytes[5]]);
    let mut payload = [0u8; 6];
    payload[0..4].copy_from_slice(&EFI_VAR_ATTRS_NV_BS_RT.to_le_bytes());
    payload[4..6].copy_from_slice(&boot_num.to_le_bytes());

    clear_immutable_flag(&next_path);
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&next_path)
        .map_err(|e| format!("open BootNext failed: {e}"))?;
    file.write_all(&payload)
        .map_err(|e| format!("write BootNext failed: {e}"))?;
    Ok(boot_num)
}

pub fn clear_bootnext(efivars_dir: &Path) {
    let next_path = efivars_dir.join(BOOT_NEXT_VAR_NAME);
    clear_immutable_flag(&next_path);
    let _ = fs::remove_file(next_path);
}

/// Build the 12-byte efivarfs payload for `OsIndications` bit 0 (Reboot to Firmware UI).
/// Format: 4-byte attributes (NV|BS|RT = 0x00000007 LE) + 8-byte value (0x0000000000000001 LE).
pub fn build_os_indications_bios_payload() -> [u8; 12] {
    let mut payload = [0u8; 12];
    payload[0..4].copy_from_slice(&EFI_VAR_ATTRS_NV_BS_RT.to_le_bytes());
    payload[4..12].copy_from_slice(&EFI_OS_INDICATIONS_BOOT_TO_FW_UI.to_le_bytes());
    payload
}

pub fn set_os_indications_bios(efivars_dir: &Path) -> Result<(), String> {
    let path = efivars_dir.join(OS_INDICATIONS_VAR_NAME);
    let payload = build_os_indications_bios_payload();
    clear_immutable_flag(&path);
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .map_err(|e| format!("open OsIndications failed: {e}"))?;
    file.write_all(&payload)
        .map_err(|e| format!("write OsIndications failed: {e}"))?;
    Ok(())
}

pub fn ensure_efivarfs_mounted(efivars_dir: &Path) {
    if efivars_dir != Path::new("/sys/firmware/efi/efivars") || !efivars_dir.is_dir() {
        return;
    }
    let mounted = fs::read_to_string("/proc/mounts")
        .map(|m| m.contains(" /sys/firmware/efi/efivars efivarfs "))
        .unwrap_or(false);
    if !mounted {
        let _ = Command::new("mount")
            .args(["-t", "efivarfs", "efivarfs", "/sys/firmware/efi/efivars"])
            .status();
    }
}

/// Set the firmware and GRUB state that `action` needs, before BURNLOG is unmounted.
fn prepare_power_action(
    action: PowerAction,
    burnlog_dir: &Path,
    efivars_dir: &Path,
) -> Result<(), String> {
    match action {
        // `App::start_run` already armed GRUB and BootNext for MemTest86+.
        PowerAction::ShutDown | PowerAction::RebootToMemtest => Ok(()),
        PowerAction::RebootToBios => {
            clear_bootnext(efivars_dir);
            let _ = write_grubenv_linux(burnlog_dir);
            set_os_indications_bios(efivars_dir)
        }
        PowerAction::RebootToVentoy => {
            let _ = write_grubenv_linux(burnlog_dir);
            // Boot this stick again: the firmware default can be the internal disk.
            set_bootnext_to_current(efivars_dir).map(|_| ())
        }
        PowerAction::RebootNormally => {
            clear_bootnext(efivars_dir);
            let _ = write_grubenv_linux(burnlog_dir);
            Ok(())
        }
    }
}

pub fn execute_power_action(action: PowerAction, burnlog_dir: &Path, efivars_dir: &Path) {
    if let Err(e) = prepare_power_action(action, burnlog_dir, efivars_dir) {
        eprintln!("[burnstick] {e}. Continuing with the firmware boot order.");
    }
    sync_and_umount(burnlog_dir);
    let (command, sysrq) = match action {
        PowerAction::ShutDown => ("poweroff", "o"),
        _ => ("reboot", "b"),
    };
    let _ = Command::new(command).arg("-f").status();
    let _ = fs::write("/proc/sysrq-trigger", sysrq);
    std::thread::sleep(std::time::Duration::from_secs(5));
}

fn sync_and_umount(burnlog_dir: &Path) {
    let _ = Command::new("sync").status();
    let _ = Command::new("umount").arg(burnlog_dir).status();
    let _ = Command::new("sync").status();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(prefix: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("burnstick-uefi-{prefix}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn build_nvram_payload(
        magic: u32,
        version: u32,
        passes: u32,
        errors: u64,
        elapsed: u64,
        first_addr: u64,
        last_addr: u64,
    ) -> Vec<u8> {
        let mut buf = Vec::with_capacity(52);
        buf.extend_from_slice(&EFI_VAR_ATTRS_NV_BS_RT.to_le_bytes());
        buf.extend_from_slice(&magic.to_le_bytes());
        buf.extend_from_slice(&version.to_le_bytes());
        buf.extend_from_slice(&passes.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes()); // reserved
        buf.extend_from_slice(&errors.to_le_bytes());
        buf.extend_from_slice(&elapsed.to_le_bytes());
        buf.extend_from_slice(&first_addr.to_le_bytes());
        buf.extend_from_slice(&last_addr.to_le_bytes());
        buf
    }

    #[test]
    fn parses_pass_and_fail_memtest_nvram() {
        let pass_bytes = build_nvram_payload(MEMTEST_MAGIC, 1, 4, 0, 312, 0, 0);
        let res = parse_memtest_nvram_bytes(&pass_bytes).unwrap();
        assert_eq!(res.status, "PASS");
        assert_eq!(res.passes_completed, 4);
        assert_eq!(res.error_count, 0);
        assert_eq!(res.elapsed_secs, 312);
        assert!(res.passed());

        let fail_bytes = build_nvram_payload(MEMTEST_MAGIC, 1, 2, 7, 180, 0x1000_4000, 0x1000_8ff0);
        let fail_res = parse_memtest_nvram_bytes(&fail_bytes).unwrap();
        assert_eq!(fail_res.status, "FAIL");
        assert_eq!(fail_res.error_count, 7);
        assert_eq!(fail_res.first_err_addr, "0x10004000");
        assert_eq!(fail_res.last_err_addr, "0x10008ff0");
        assert!(!fail_res.passed());

        assert!(!fail_res.inconclusive());

        let missing = MemtestResult::missing_nvram();
        assert_eq!(missing.status, "INCONCLUSIVE");
        assert!(missing.inconclusive() && !missing.passed());

        let bad_magic = build_nvram_payload(0xDEADBEEF, 1, 1, 0, 10, 0, 0);
        assert!(parse_memtest_nvram_bytes(&bad_magic).is_err());

        // Incomplete sentinel written before ExitBootServices (flags = STARTED)
        let mut started_only = build_nvram_payload(MEMTEST_MAGIC, 1, 0, 0, 0, 0, 0);
        started_only[16..20].copy_from_slice(&MEMTEST_FLAG_STARTED.to_le_bytes());
        let started_res = parse_memtest_nvram_bytes(&started_only).unwrap();
        assert_eq!(started_res.status, "INCONCLUSIVE");
        assert!(started_res.inconclusive());
        assert_eq!(started_res.source, "uefi_nvram_incomplete");
        assert!(started_res.detail.contains("pre-ExitBootServices"));

        // Incomplete sentinel written after SetVirtualAddressMap (flags = STARTED | RUNTIME_OK)
        let mut runtime_ok = build_nvram_payload(MEMTEST_MAGIC, 1, 0, 0, 0, 0, 0);
        runtime_ok[16..20]
            .copy_from_slice(&(MEMTEST_FLAG_STARTED | MEMTEST_FLAG_RUNTIME_OK).to_le_bytes());
        let runtime_res = parse_memtest_nvram_bytes(&runtime_ok).unwrap();
        assert_eq!(runtime_res.status, "INCONCLUSIVE");
        assert!(runtime_res.inconclusive());
        assert!(runtime_res.detail.contains("runtime UEFI NVRAM succeeded"));
    }

    #[test]
    fn os_indications_bios_payload_matches_uefi_spec() {
        let payload = build_os_indications_bios_payload();
        assert_eq!(payload.len(), 12);
        assert_eq!(&payload[0..4], &[0x07, 0x00, 0x00, 0x00]);
        assert_eq!(
            &payload[4..12],
            &[0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]
        );

        let dir = temp_dir("os-ind");
        set_os_indications_bios(&dir).unwrap();
        let written = fs::read(dir.join(OS_INDICATIONS_VAR_NAME)).unwrap();
        assert_eq!(written, payload);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn bootnext_pin_and_clear() {
        let dir = temp_dir("bootnext");
        fs::write(
            dir.join(BOOT_CURRENT_VAR_NAME),
            [0x06, 0x00, 0x00, 0x00, 0x07, 0x00],
        )
        .unwrap();
        let boot_num = set_bootnext_to_current(&dir).unwrap();
        assert_eq!(boot_num, 0x0007);
        let next = fs::read(dir.join(BOOT_NEXT_VAR_NAME)).unwrap();
        assert_eq!(next, [0x07, 0x00, 0x00, 0x00, 0x07, 0x00]);

        clear_bootnext(&dir);
        assert!(!dir.join(BOOT_NEXT_VAR_NAME).exists());

        // Ventoy lives on this stick, so its reboot must come back to the current entry.
        prepare_power_action(PowerAction::RebootToVentoy, &dir, &dir).unwrap();
        let next = fs::read(dir.join(BOOT_NEXT_VAR_NAME)).unwrap();
        assert_eq!(next, [0x07, 0x00, 0x00, 0x00, 0x07, 0x00]);

        // A normal reboot follows the firmware boot order.
        prepare_power_action(PowerAction::RebootNormally, &dir, &dir).unwrap();
        assert!(!dir.join(BOOT_NEXT_VAR_NAME).exists());
        let _ = fs::remove_dir_all(dir);
    }
}
