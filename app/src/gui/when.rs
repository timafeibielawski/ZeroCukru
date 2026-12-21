//! Message times: "17:45", day lines ("Today") and the full date for a
//! tooltip. Times are Unix seconds plus the local offset.

const DAYS: [&str; 7] = [
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Whole days since 1970-01-01 in local time.
pub fn day_number(unix: u64, offset: i64) -> i64 {
    (unix as i64 + offset).div_euclid(86_400)
}

/// (year, month 1-12, day) of a day number (civil-from-days).
fn civil(days: i64) -> (i64, usize, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m as usize, d)
}

/// "17:45".
pub fn clock(unix: u64, offset: i64) -> String {
    let s = (unix as i64 + offset).rem_euclid(86_400);
    format!("{:02}:{:02}", s / 3600, s % 3600 / 60)
}

/// "21 December 2026".
fn date(day: i64) -> String {
    let (y, m, d) = civil(day);
    format!("{d} {} {y}", MONTHS[m - 1])
}

/// "Today", "Yesterday" or "21 December 2026".
pub fn day_label(unix: u64, offset: i64, now: u64, now_offset: i64) -> String {
    let day = day_number(unix, offset);
    match day_number(now, now_offset) - day {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => date(day),
    }
}

/// "Sunday, 21 December 2026, 17:45".
pub fn full(unix: u64, offset: i64) -> String {
    let day = day_number(unix, offset);
    format!(
        "{}, {}, {}",
        DAYS[day.rem_euclid(7) as usize],
        date(day),
        clock(unix, offset)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-21 16:45:00 UTC, with a zone one hour ahead: 17:45 local.
    const T: u64 = 1_797_871_500;
    const HOUR: i64 = 3600;

    #[test]
    fn times_and_dates_read_in_local_time() {
        assert_eq!(clock(T, HOUR), "17:45");
        assert_eq!(clock(T, 0), "16:45");
        assert_eq!(full(T, HOUR), "Monday, 21 December 2026, 17:45");
    }

    #[test]
    fn day_lines_say_today_yesterday_or_the_date() {
        let now = T + 600;
        assert_eq!(day_label(T, HOUR, now, HOUR), "Today");
        assert_eq!(day_label(T - 86_400, HOUR, now, HOUR), "Yesterday");
        assert_eq!(
            day_label(T - 3 * 86_400, HOUR, now, HOUR),
            "18 December 2026"
        );
        // Just before local midnight is still yesterday's day.
        let late = T + 7 * 3600 + 1800; // 00:15 next day local
        assert_eq!(day_label(T, HOUR, late, HOUR), "Yesterday");
        assert_eq!(day_label(T, 0, late, 0), "Yesterday");
    }
}
