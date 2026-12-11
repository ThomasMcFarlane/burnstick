use std::time::{SystemTime, UNIX_EPOCH};

/// Return current UTC timestamp formatted as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn utc_iso8601_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_utc_iso8601(secs)
}

/// Return current UTC timestamp formatted as `YYYYMMDDTHHMMSSZ` for run directories.
pub fn utc_run_id_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_utc_run_id(secs)
}

pub fn format_utc_iso8601(unix_secs: u64) -> String {
    let (year, month, day, hour, min, sec) = decompose_unix_secs(unix_secs);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
}

pub fn format_utc_run_id(unix_secs: u64) -> String {
    let (year, month, day, hour, min, sec) = decompose_unix_secs(unix_secs);
    format!("{year:04}{month:02}{day:02}T{hour:02}{min:02}{sec:02}Z")
}

fn decompose_unix_secs(unix_secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (unix_secs / 86_400) as i64;
    let rem = (unix_secs % 86_400) as u32;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let (year, month, day) = civil_from_days(days);
    (year, month, day, hour, min, sec)
}

/// Howard Hinnant's algorithm for converting days since 1970-01-01 to civil (Y, M, D).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_known_epoch_timestamps() {
        assert_eq!(format_utc_iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc_run_id(0), "19700101T000000Z");
        // 2026-12-10T03:00:00Z = 1796871600
        assert_eq!(format_utc_iso8601(1_796_871_600), "2026-12-10T03:00:00Z");
        assert_eq!(format_utc_run_id(1_796_871_600), "20261210T030000Z");
    }
}
