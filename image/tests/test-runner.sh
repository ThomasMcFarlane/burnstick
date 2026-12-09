#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RUNNER="${SCRIPT_DIR}/../rootfs/usr/local/bin/burnstick-runner"

export BURNSTICK_TEST_MODE=1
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

# 3. Test summary.json and REPORT.txt generation
# shellcheck disable=SC2034
STAGE_JSON_ITEMS=()
# shellcheck disable=SC2034
FAILED_CORES=()
# shellcheck disable=SC2034
ANY_STAGE_FAILED=0
record_stage "stressapptest" "PASS" 0 5 "512 MiB tested"
record_stage "y-cruncher-vt3" "SKIPPED" 0 0 "optional binary absent"
write_summary_files "$TMP_DIR" "20261210T030000Z" "PASS" "true" 0 0 0 0 "NONE (Hardware Healthy)"

test -f "${TMP_DIR}/summary.json"
test -f "${TMP_DIR}/REPORT.txt"
grep -q '"status": "PASS"' "${TMP_DIR}/summary.json"
grep -q '"after_memtest": true' "${TMP_DIR}/summary.json"
grep -q 'Overall Status:  PASS' "${TMP_DIR}/REPORT.txt"

# Validate JSON syntax using python3 if available.
if command -v python3 >/dev/null 2>&1; then
    python3 -m json.tool "${TMP_DIR}/summary.json" >/dev/null
fi

echo "PASS: burnstick-runner unit tests succeeded."
