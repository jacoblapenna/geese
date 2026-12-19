//! The time, as a record says it.

use std::time::{SystemTime, UNIX_EPOCH};

/// Now, as a record's `createdAt`: UTC, to the millisecond.
#[must_use]
pub fn now() -> String {
    datetime(SystemTime::now())
}

/// Now, in microseconds since 1970: how FastATP counts time.
#[must_use]
pub fn micros_now() -> i64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since.as_micros()).unwrap_or(i64::MAX)
}

/// A moment as a record says it. A moment before 1970 is said as 1970.
#[must_use]
pub fn datetime(moment: SystemTime) -> String {
    let since = moment.duration_since(UNIX_EPOCH).unwrap_or_default();
    let (seconds, millis) = (since.as_secs(), since.subsec_millis());
    let (days, of_day) = (seconds / 86_400, seconds % 86_400);
    let (year, month, day) = civil(days);
    let (hour, minute, second) = (of_day / 3600, of_day % 3600 / 60, of_day % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// The date of a day counted from 1970-01-01, in the Gregorian calendar.
/// (Howard Hinnant's `civil_from_days`, for days that are not negative.)
fn civil(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn at(seconds: u64, millis: u64) -> String {
        datetime(UNIX_EPOCH + Duration::from_secs(seconds) + Duration::from_millis(millis))
    }

    #[test]
    fn known_moments_are_said_right() {
        assert_eq!(at(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(at(951_782_399, 999), "2000-02-28T23:59:59.999Z");
        // a leap day, and the day after it
        assert_eq!(at(951_782_400, 0), "2000-02-29T00:00:00.000Z");
        assert_eq!(at(951_868_800, 7), "2000-03-01T00:00:00.007Z");
        assert_eq!(at(1_797_638_400, 0), "2026-12-19T00:00:00.000Z");
        // 2100 is not a leap year
        assert_eq!(at(4_107_542_400, 0), "2100-03-01T00:00:00.000Z");
        assert_eq!(at(4_102_444_799, 0), "2099-12-31T23:59:59.000Z");
    }

    #[test]
    fn a_moment_before_1970_is_said_as_1970() {
        let before = UNIX_EPOCH - Duration::from_secs(5);

        assert_eq!(datetime(before), "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn micros_count_up_from_1970() {
        // 2026-01-01T00:00:00Z: the clock of any machine that builds this
        assert!(micros_now() > 1_767_225_600_000_000);
    }

    #[test]
    fn now_is_a_datetime_a_record_takes() {
        let said = now();

        assert_eq!(said.len(), 24);
        assert!(said.ends_with('Z'));
        assert_eq!(&said[4..5], "-");
        assert_eq!(&said[10..11], "T");
    }
}
