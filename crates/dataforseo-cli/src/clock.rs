//! Times as text, in UTC: the timestamps `dfs runs` shows, and the date-times the API takes.
//!
//! No time zone database is needed, because every time is written in UTC.

use std::time::{SystemTime, UNIX_EPOCH};

/// A time in seconds since the Unix epoch as a UTC timestamp, such as
/// `2026-12-15T06:07:03Z`.
pub fn timestamp(seconds: u64) -> String {
    let (year, month, day, hour, minute, second) = utc(seconds);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// A time in seconds since the Unix epoch; the epoch for a time before it.
pub fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// A time as the API's date-time parameters take it, such as `2026-12-15 06:07:03 +00:00`.
/// A time before the Unix epoch is the epoch.
pub fn api_datetime(time: SystemTime) -> String {
    let (year, month, day, hour, minute, second) = utc(unix_seconds(time));
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} +00:00")
}

/// The year, month, day, hour, minute and second of a time in seconds since the Unix epoch,
/// in UTC.
fn utc(seconds: u64) -> (u64, u64, u64, u64, u64, u64) {
    let (days, second) = (seconds / 86_400, seconds % 86_400);
    let (year, month, day) = civil_date(days);
    (
        year,
        month,
        day,
        second / 3600,
        second % 3600 / 60,
        second % 60,
    )
}

/// The year, month and day of a number of days since 1970-01-01, in the proleptic
/// Gregorian calendar (Howard Hinnant's `civil_from_days`).
fn civil_date(days: u64) -> (u64, u64, u64) {
    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let day_of_era = shifted % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn timestamps_are_utc_dates_and_times() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(timestamp(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(timestamp(1_704_067_199), "2023-12-31T23:59:59Z");
        assert_eq!(timestamp(1_797_314_823), "2026-12-15T06:07:03Z");
    }

    #[test]
    fn api_date_times_are_utc_with_their_offset() {
        let time = UNIX_EPOCH + Duration::from_secs(1_797_314_823);
        assert_eq!(api_datetime(time), "2026-12-15 06:07:03 +00:00");
        assert_eq!(api_datetime(UNIX_EPOCH), "1970-01-01 00:00:00 +00:00");
    }
}
