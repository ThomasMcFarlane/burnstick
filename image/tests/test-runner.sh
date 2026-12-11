#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RUNNER="${SCRIPT_DIR}/../rootfs/usr/local/bin/burnstick-runner"

export BURNSTICK_TEST_MODE=1
export BURNSTICK_SKIP_HOST_PROBES=1
# shellcheck disable=SC1090,SC1091
source "$RUNNER"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

# 1. Test burnstick.conf loading
cat > "${TMP_DIR}/burnstick.conf" <<'EOF'
# Test config
PROFILE=quick
MEMTEST_PASSES=2
STRESSAPPTEST_SECS=45
YCRUNCHER_SECS=30
STRESS_NG_MEM_SECS=40
CPU_STRESS_SECS=50
PER_CORE_SECS=10
AUTO_REBOOT_AFTER_MEMTEST=1
POWEROFF_ON_COMPLETE=1
EOF

load_burnstick_conf "${TMP_DIR}/burnstick.conf"
test "$PROFILE" = "quick"
test "$MEMTEST_PASSES" -eq 2
test "$STRESSAPPTEST_SECS" -eq 45
test "$POWEROFF_ON_COMPLETE" -eq 1

# 2. Test fault-isolation classifier
test "$(classify_fault_domain PASS 0 0 0 0 0 0)" = "NONE (Hardware Healthy)"
test "$(classify_fault_domain FAIL 1 0 0 0 2 0)" = "RAM DIMM / Memory Stick"
test "$(classify_fault_domain FAIL 0 0 0 1 0 0)" = "Single CPU Core"
test "$(classify_fault_domain FAIL 0 1 0 0 0 1)" = "CPU IMC / Motherboard / Power"

# 3. Test deterministic hardware fingerprint and machine.json
DMI_DIR="${TMP_DIR}/dmi-a"
mkdir -p "$DMI_DIR"
printf '11111111-2222-3333-4444-555555555555\n' > "${DMI_DIR}/product_uuid"
printf 'TestServer-1\n' > "${DMI_DIR}/product_name"
printf 'ACME Corp\n' > "${DMI_DIR}/board_vendor"
printf 'X670E-TEST\n' > "${DMI_DIR}/board_name"
printf 'SN-BOARD-001\n' > "${DMI_DIR}/board_serial"
printf '1904\n' > "${DMI_DIR}/bios_version"

collect_hardware_fingerprint
HASH_A1="$MACHINE_HASH"
test "${#HASH_A1}" -eq 12
collect_hardware_fingerprint
HASH_A2="$MACHINE_HASH"
test "$HASH_A1" = "$HASH_A2"

write_machine_json "${TMP_DIR}/machines/${HASH_A1}"
test -f "${TMP_DIR}/machines/${HASH_A1}/machine.json"
grep -q "\"machine_hash\": \"${HASH_A1}\"" "${TMP_DIR}/machines/${HASH_A1}/machine.json"
grep -q '"board_name": "X670E-TEST"' "${TMP_DIR}/machines/${HASH_A1}/machine.json"
if command -v python3 >/dev/null 2>&1; then
    python3 -m json.tool "${TMP_DIR}/machines/${HASH_A1}/machine.json" >/dev/null
fi

# Changing board serial must change the fingerprint hash.
printf 'SN-BOARD-002\n' > "${DMI_DIR}/board_serial"
collect_hardware_fingerprint
test "$MACHINE_HASH" != "$HASH_A1"

# 3b. Test detailed dmidecode DIMM + processor serials and slot-move hash change
cat > "${TMP_DIR}/dmi-proc.txt" <<'EOF'
Handle 0x0004, DMI type 4, 48 bytes
Processor Information
	Socket Designation: AM5
	Type: Central Processor
	ID: 40 0F B4 00 FF FB 8B 17
	Version: AMD Ryzen 9 9950X 16-Core Processor
	Status: Populated, Enabled
	Serial Number: CPU-SN-9950
EOF

cat > "${TMP_DIR}/dmi-mem-a.txt" <<'EOF'
Handle 0x0010, DMI type 17, 92 bytes
Memory Device
	Size: 32 GB
	Locator: DIMM_A2
	Bank Locator: P0 CHANNEL A
	Speed: 6000 MT/s
	Manufacturer: Corsair
	Serial Number: DIMM-SN-001
	Part Number: CMK64GX5M2B6000Z30

Handle 0x0011, DMI type 17, 92 bytes
Memory Device
	Size: No Module Installed
	Locator: DIMM_B1
	Serial Number: Not Specified

Handle 0x0012, DMI type 17, 92 bytes
Memory Device
	Size: 32 GB
	Locator: DIMM_B2
	Bank Locator: P0 CHANNEL B
	Speed: 6000 MT/s
	Manufacturer: Corsair
	Serial Number: DIMM-SN-002
	Part Number: CMK64GX5M2B6000Z30
EOF

cat > "${TMP_DIR}/dmi-mem-moved.txt" <<'EOF'
Handle 0x0010, DMI type 17, 92 bytes
Memory Device
	Size: 32 GB
	Locator: DIMM_A1
	Bank Locator: P0 CHANNEL A
	Speed: 6000 MT/s
	Manufacturer: Corsair
	Serial Number: DIMM-SN-001
	Part Number: CMK64GX5M2B6000Z30

Handle 0x0012, DMI type 17, 92 bytes
Memory Device
	Size: 32 GB
	Locator: DIMM_B2
	Bank Locator: P0 CHANNEL B
	Speed: 6000 MT/s
	Manufacturer: Corsair
	Serial Number: DIMM-SN-002
	Part Number: CMK64GX5M2B6000Z30
EOF

BURNSTICK_DMIDECODE_PROC_FILE="${TMP_DIR}/dmi-proc.txt" \
BURNSTICK_DMIDECODE_MEM_FILE="${TMP_DIR}/dmi-mem-a.txt" \
    collect_hardware_fingerprint
HASH_MEM_A="$MACHINE_HASH"
test "$HW_DIMM_COUNT" -eq 2
test "$HW_CPU_SERIAL" = "CPU-SN-9950"
test "$HW_CPU_PROCESSOR_ID" = "40 0F B4 00 FF FB 8B 17"

write_machine_json "${TMP_DIR}/machines/${HASH_MEM_A}"
grep -q '"components":' "${TMP_DIR}/machines/${HASH_MEM_A}/machine.json"
grep -q '"serial":"DIMM-SN-001"' "${TMP_DIR}/machines/${HASH_MEM_A}/machine.json"
grep -q '"serial":"CPU-SN-9950"' "${TMP_DIR}/machines/${HASH_MEM_A}/machine.json"
if command -v python3 >/dev/null 2>&1; then
    python3 -m json.tool "${TMP_DIR}/machines/${HASH_MEM_A}/machine.json" >/dev/null
fi

RUN_COMP="${TMP_DIR}/machines/${HASH_MEM_A}/runs/20261211T050000Z"
mkdir -p "$RUN_COMP"
STAGE_JSON_ITEMS=()
FAILED_CORES=()
write_summary_files "$RUN_COMP" "20261211T050000Z" "PASS" "false" 0 0 0 0 "NONE (Hardware Healthy)"
grep -q '"components":' "${RUN_COMP}/summary.json"
grep -q '"serial":"DIMM-SN-002"' "${RUN_COMP}/summary.json"
grep -q '=== COMPONENT SERIALS ===' "${RUN_COMP}/REPORT.txt"
grep -q 'DIMM-SN-001' "${RUN_COMP}/REPORT.txt"
grep -q 'CPU-SN-9950' "${RUN_COMP}/REPORT.txt"
if command -v python3 >/dev/null 2>&1; then
    python3 -m json.tool "${RUN_COMP}/summary.json" >/dev/null
fi

BURNSTICK_DMIDECODE_PROC_FILE="${TMP_DIR}/dmi-proc.txt" \
BURNSTICK_DMIDECODE_MEM_FILE="${TMP_DIR}/dmi-mem-moved.txt" \
    collect_hardware_fingerprint
test "$MACHINE_HASH" != "$HASH_MEM_A"

# 4. Test UEFI BootNext one-shot self-pin (and graceful fallback)
EFIVARS_DIR="${TMP_DIR}/efivars-missing"
if set_uefi_bootnext_to_current >/dev/null 2>&1; then
    echo "ERROR: expected BootNext to return non-zero when efivars are missing"
    exit 1
fi

EFIVARS_DIR="${TMP_DIR}/efivars"
mkdir -p "$EFIVARS_DIR"
# BootCurrent = 0x0007 (4-byte attrs 0x00000006 + 2-byte BootNum 0x07 0x00)
printf '\x06\x00\x00\x00\x07\x00' > "${EFIVARS_DIR}/BootCurrent-${EFI_GLOBAL_GUID}"
set_uefi_bootnext_to_current >/dev/null
BOOTNEXT_FILE="${EFIVARS_DIR}/BootNext-${EFI_GLOBAL_GUID}"
test -f "$BOOTNEXT_FILE"
test "$(wc -c < "$BOOTNEXT_FILE")" -eq 6
BOOTNEXT_HEX="$(od -An -tx1 "$BOOTNEXT_FILE" | tr -d ' \n')"
test "$BOOTNEXT_HEX" = "070000000700"

# 5. Test grubenv 1024-byte next_boot writer
write_grubenv_next_boot "${TMP_DIR}/grubenv" "memtest"
test "$(wc -c < "${TMP_DIR}/grubenv")" -eq 1024
grep -q '^next_boot=memtest$' "${TMP_DIR}/grubenv"

# 6. Test MemTest86+ UEFI NVRAM parsing (PASS + FAIL) and merge_memtest_into_run
if command -v python3 >/dev/null 2>&1; then
    # Construct a valid 52-byte efivarfs file (4-byte attrs + 48-byte struct):
    # magic=0x42534d54, version=1, passes=4, reserved=0, errors=0, elapsed=312, first=0, last=0
    python3 - "${EFIVARS_DIR}/${MEMTEST_RESULT_VAR_NAME}" <<'PY'
import struct, sys
attrs = struct.pack("<I", 7)
payload = struct.pack("<IIIIQQQQ", 0x42534D54, 1, 4, 0, 0, 312, 0, 0)
with open(sys.argv[1], "wb") as f:
    f.write(attrs + payload)
PY

    RUN_OUT="${TMP_DIR}/machines/${HASH_A1}/runs/20261210T030000Z"
    mkdir -p "$RUN_OUT"
    # shellcheck disable=SC2034
    MACHINE_HASH="$HASH_A1"
    # shellcheck disable=SC2034
    STAGE_JSON_ITEMS=()
    # shellcheck disable=SC2034
    FAILED_CORES=()
    # shellcheck disable=SC2034
    ANY_STAGE_FAILED=0
    record_stage "stressapptest" "PASS" 0 5 "512 MiB tested"
    record_stage "y-cruncher-vt3" "SKIPPED" 0 0 "optional binary absent"
    write_summary_files "$RUN_OUT" "20261210T030000Z" "PASS" "false" 0 0 0 0 "NONE (Hardware Healthy)"
    python3 -m json.tool "${RUN_OUT}/summary.json" >/dev/null

    parse_memtest_nvram_var "${RUN_OUT}/memtest86plus.json"
    python3 -m json.tool "${RUN_OUT}/memtest86plus.json" >/dev/null
    grep -q '"status": "PASS"' "${RUN_OUT}/memtest86plus.json"
    grep -q '"passes_completed": 4' "${RUN_OUT}/memtest86plus.json"
    grep -q '"elapsed_secs": 312' "${RUN_OUT}/memtest86plus.json"

    COMBINED="$(merge_memtest_into_run "$RUN_OUT" "${RUN_OUT}/memtest86plus.json")"
    test "$COMBINED" = "PASS"
    python3 -m json.tool "${RUN_OUT}/summary.json" >/dev/null
    grep -q '"after_memtest": true' "${RUN_OUT}/summary.json"
    grep -q '"memtest86plus":' "${RUN_OUT}/summary.json"

    clear_memtest_nvram_var
    test ! -e "${EFIVARS_DIR}/${MEMTEST_RESULT_VAR_NAME}"

    # Also test a failing MemTest86+ NVRAM result flips combined status to FAIL.
    python3 - "${EFIVARS_DIR}/${MEMTEST_RESULT_VAR_NAME}" <<'PY'
import struct, sys
attrs = struct.pack("<I", 7)
payload = struct.pack("<IIIIQQQQ", 0x42534D54, 1, 2, 0, 7, 180, 0x10004000, 0x10008ff0)
with open(sys.argv[1], "wb") as f:
    f.write(attrs + payload)
PY

    RUN_FAIL="${TMP_DIR}/machines/${HASH_A1}/runs/20261210T040000Z"
    mkdir -p "$RUN_FAIL"
    write_summary_files "$RUN_FAIL" "20261210T040000Z" "PASS" "false" 0 0 0 0 "NONE (Hardware Healthy)"
    parse_memtest_nvram_var "${RUN_FAIL}/memtest86plus.json"
    grep -q '"status": "FAIL"' "${RUN_FAIL}/memtest86plus.json"
    grep -q '"error_count": 7' "${RUN_FAIL}/memtest86plus.json"
    grep -q '"first_err_addr": "0x10004000"' "${RUN_FAIL}/memtest86plus.json"
    grep -q '"last_err_addr": "0x10008ff0"' "${RUN_FAIL}/memtest86plus.json"

    COMBINED_FAIL="$(merge_memtest_into_run "$RUN_FAIL" "${RUN_FAIL}/memtest86plus.json")"
    test "$COMBINED_FAIL" = "FAIL"
    python3 -m json.tool "${RUN_FAIL}/summary.json" >/dev/null
    grep -q '"status": "FAIL"' "${RUN_FAIL}/summary.json"
fi

# 7. Test boot-time profile selector (Quick, Standard default, Thorough, Custom) and grub-override.cfg
BURNSTICK_MENU_TIMEOUT=1 select_boot_profile <<< "1" >/dev/null
test "$PROFILE" = "quick"
test "$MEMTEST_PASSES" -eq 1
test "$STRESSAPPTEST_SECS" -eq 60
test "$PER_CORE_SECS" -eq 15

BURNSTICK_MENU_TIMEOUT=1 select_boot_profile <<< "" >/dev/null
test "$PROFILE" = "standard"
test "$MEMTEST_PASSES" -eq 4
test "$STRESSAPPTEST_SECS" -eq 1800
test "$CPU_STRESS_SECS" -eq 1200
test "$PER_CORE_SECS" -eq 60

BURNSTICK_MENU_TIMEOUT=1 select_boot_profile <<< "3" >/dev/null
test "$PROFILE" = "thorough"
test "$MEMTEST_PASSES" -eq 8
test "$STRESSAPPTEST_SECS" -eq 7200
test "$CPU_STRESS_SECS" -eq 3600
test "$PER_CORE_SECS" -eq 180

# Custom editor: start from Standard defaults, reject invalid non-integer input, keep defaults on Enter,
# and override selected fields.
apply_profile_override "standard"
BURNSTICK_MENU_TIMEOUT=1 select_boot_profile <<'EOF' >/dev/null
4
notanumber
0
120

300
0
25
EOF
test "$PROFILE" = "custom"
test "$MEMTEST_PASSES" -eq 0
test "$STRESSAPPTEST_SECS" -eq 120
test "$YCRUNCHER_SECS" -eq 1800
test "$STRESS_NG_MEM_SECS" -eq 300
test "$CPU_STRESS_SECS" -eq 0
test "$PER_CORE_SECS" -eq 25
test "$AUTO_REBOOT_AFTER_MEMTEST" -eq 1

write_grub_override_cfg "${TMP_DIR}/grub-override.cfg"
grep -q '^set MEMTEST_PASSES=0$' "${TMP_DIR}/grub-override.cfg"
grep -q '^set AUTO_REBOOT_AFTER_MEMTEST=1$' "${TMP_DIR}/grub-override.cfg"

echo "PASS: burnstick-runner unit tests succeeded."
