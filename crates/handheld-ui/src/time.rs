//! Calendar maths (UTC unix seconds ↔ dates) and the phone's time zone.

use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicI32, Ordering};

/// 2026-01-01T00:00:00Z: study day 0.
pub const EPOCH_2026: i64 = 1_767_225_600;
/// A study day starts at 04:00 local time.
const DAY_START_S: i64 = 4 * 3600;

/// The phone's UTC offset in seconds (sent with its clock); CET until known.
static UTC_OFFSET: AtomicI32 = AtomicI32::new(3600);

/// A believable clock reading (2023 to 2100): anything else, such as
/// milliseconds or an unset phone clock, must not reach the RTC.
pub fn plausible(unix: i64) -> bool {
    (1_700_000_000..4_102_444_800).contains(&unix)
}

pub fn utc_offset_s() -> i32 {
    UTC_OFFSET.load(Ordering::Relaxed)
}

pub fn set_utc_offset(seconds: i32) {
    UTC_OFFSET.store(seconds, Ordering::Relaxed);
}

/// Study day (days since 2026-01-01, rolling over at 04:00 local) of `unix`.
pub fn study_day(unix: i64, utc_offset_s: i32) -> u16 {
    let local = unix + utc_offset_s as i64 - DAY_START_S;
    (local - EPOCH_2026).div_euclid(86_400).clamp(0, u16::MAX as i64) as u16
}

/// Days since 1970-01-01 for a proleptic Gregorian date (H. Hinnant).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp as i64 + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Days since 1970-01-01 → (year, month, day) (H. Hinnant).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (era * 400 + yoe + (m <= 2) as i64, m, d)
}

/// "HH:MM" local time, with "dd.mm " in front if not on the day of `now_unix`.
pub fn format_time(unix: u32, now_unix: i64, utc_offset_s: i32) -> String {
    let off = utc_offset_s as i64;
    let local = unix as i64 + off;
    let (day, secs) = (local.div_euclid(86_400), local.rem_euclid(86_400));
    let hm = format!("{:02}:{:02}", secs / 3600, secs % 3600 / 60);
    if day == (now_unix + off).div_euclid(86_400) {
        return hm;
    }
    let (_, m, d) = civil_from_days(day);
    format!("{d:02}.{m:02} {hm}")
}

/// "20.10.2026" (or "20.10" without the year), local time.
pub fn format_date(unix: u32, year: bool, utc_offset_s: i32) -> String {
    let (y, m, d) = civil_from_days((unix as i64 + utc_offset_s as i64).div_euclid(86_400));
    if year { format!("{d:02}.{m:02}.{y}") } else { format!("{d:02}.{m:02}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_roundtrip_and_format() {
        for z in [-1, 0, 11_016, 20_454, 60_000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
        assert_eq!(days_from_civil(2026, 1, 1) * 86_400, EPOCH_2026);
        // 2026-10-14 10:30 UTC = 12:30 CEST
        let t = 1_791_973_800u32;
        assert_eq!(format_time(t, t as i64 + 60, 7200), "12:30");
        assert_eq!(format_time(t, t as i64 + 86_400, 7200), "14.10 12:30");
        assert_eq!(format_date(t, true, 7200), "14.10.2026");
        assert_eq!(format_date(t, false, 7200), "14.10");
    }

    #[test]
    fn study_day_rolls_over_at_4_local_in_summer_and_winter() {
        // 2026-07-01 03:59 / 04:00 CEST (UTC+2).
        let july = days_from_civil(2026, 7, 1) * 86_400;
        let day = study_day(july + 4 * 3600 - 2 * 3600, 7200);
        assert_eq!(study_day(july + 4 * 3600 - 2 * 3600 - 60, 7200), day - 1);
        assert_eq!(day as i64, days_from_civil(2026, 7, 1) - days_from_civil(2026, 1, 1));
        // 2026-01-02 04:00 CET (UTC+1) is study day 1.
        let jan2 = days_from_civil(2026, 1, 2) * 86_400 + 3 * 3600;
        assert_eq!((study_day(jan2 - 1, 3600), study_day(jan2, 3600)), (0, 1));
        assert_eq!(study_day(0, 3600), 0, "before 2026 clamps");
    }
}
