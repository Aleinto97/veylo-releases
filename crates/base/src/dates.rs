//! Days, and the time as servers write it (RFC 9110, 5.6.7).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DAY: u64 = 86400;
const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// How many days after the first of January 1970 a day of our calendar is. (Months from 1; before 1970 it is
/// below nothing.)
pub fn days_since_1970(year: i64, month: u32, day: u32) -> i64 {
    // Years that begin in March: so the day that some have more is the last one.
    let (year, month) = match month {
        ..3 => (year - 1, month + 9),
        _ => (year, month - 3),
    };
    let leaps = year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400);
    let of_year = (153 * i64::from(month) + 2) / 5 + i64::from(day) - 1;
    year * 365 + leaps + of_year - 719_468
}
/// The day of our calendar so many days after the first of January 1970: its year, month and day.
pub fn day_of(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    // (Four hundred years are always as long.)
    const ERA: i64 = 146_097;
    let (era, day) = (days.div_euclid(ERA), days.rem_euclid(ERA));
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (year * 365 + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = (day - (153 * month + 2) / 5 + 1) as u32;
    let (month, next) = if month < 10 {
        (month + 3, 0)
    } else {
        (month - 9, 1)
    };
    (era * 400 + year + next, month as u32, day)
}

/// `Sun, 06 Nov 1994 08:49:37 GMT`.
pub fn told_by_http(at: SystemTime) -> String {
    let secs = at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let days = secs / DAY;
    let (year, month, day) = day_of(days as i64);
    // (The first of January 1970 was a Thursday.)
    let name = DAYS[((days + 4) % 7) as usize];
    let month = MONTHS[month as usize - 1];
    let (hour, minute, second) = (secs / 3600 % 24, secs / 60 % 60, secs % 60);
    format!("{name}, {day:02} {month} {year:04} {hour:02}:{minute:02}:{second:02} GMT")
}
/// The same read, and the two ways older servers write it: `Sunday, 06-Nov-94 08:49:37 GMT` and
/// `Sun Nov  6 08:49:37 1994`.
pub fn read_from_http(text: &str) -> Option<SystemTime> {
    let mut parts: Vec<&str> = text
        .trim()
        .split([' ', '-'])
        .filter(|part| !part.is_empty())
        .collect();
    let short = |name: &str| DAYS.contains(&name);
    let (day, month, year, time) = if parts.last() == Some(&"GMT") {
        parts.pop();
        let [name, day, month, year, time] = parts[..] else {
            return None;
        };
        let name = name.strip_suffix(',')?;
        let year = match (short(name), year.len()) {
            (true, 4) => year.parse().ok()?,
            // (Two digits are of this century or, from 70 on, of the last one.)
            (false, 2) if DAYS.iter().any(|day| name.starts_with(day)) => {
                let year: i64 = year.parse().ok()?;
                year + if year < 70 { 2000 } else { 1900 }
            }
            _ => return None,
        };
        (day, month, year, time)
    } else {
        let [name, month, day, time, year] = parts[..] else {
            return None;
        };
        if !short(name) || year.len() != 4 {
            return None;
        }
        (day, month, year.parse().ok()?, time)
    };
    let month = MONTHS.iter().position(|known| *known == month)? as u32 + 1;
    let day = day.parse().ok().filter(|day| (1..=31).contains(day))?;
    let of_time: Vec<u64> = time
        .split(':')
        .map(|part| part.parse().ok().filter(|_| part.len() == 2))
        .collect::<Option<_>>()?;
    let [hour, minute, second] = of_time[..] else {
        return None;
    };
    // (A second is put in now and then.)
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = u64::try_from(days_since_1970(year, month, day)).ok()?;
    let secs = days * DAY + hour * 3600 + minute * 60 + second;
    UNIX_EPOCH.checked_add(Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_counted_as_the_calendar_has_them() {
        assert_eq!(days_since_1970(1970, 1, 1), 0);
        assert_eq!(days_since_1970(2000, 2, 29), 11_016);
        assert_eq!(day_of(-1), (1969, 12, 31));
        let mut before = day_of(-200_000);
        for days in -199_999..400_000 {
            let day = day_of(days);
            assert_eq!(days_since_1970(day.0, day.1, day.2), days);
            let next = before.2 + 1 == day.2 && before.1 == day.1 && before.0 == day.0;
            let leap = day.0 % 4 == 0 && (day.0 % 100 != 0 || day.0 % 400 == 0);
            let long = [
                31,
                28 + u32::from(leap),
                31,
                30,
                31,
                30,
                31,
                31,
                30,
                31,
                30,
                31,
            ];
            let turned = day.2 == 1
                && before.2
                    == if day.1 == 1 {
                        31
                    } else {
                        long[day.1 as usize - 2]
                    };
            assert!(next || turned, "{before:?} {day:?}");
            before = day;
        }
    }
    #[test]
    fn a_time_is_told_and_read_as_servers_do() {
        let at = UNIX_EPOCH + Duration::from_secs(784_111_777);
        assert_eq!(told_by_http(at), "Sun, 06 Nov 1994 08:49:37 GMT");
        for text in [
            "Sun, 06 Nov 1994 08:49:37 GMT",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
            " Sun, 06 Nov 1994 08:49:37 GMT ",
        ] {
            assert_eq!(read_from_http(text), Some(at), "{text}");
        }
        for secs in (0..5_000_000_000u64).step_by(98_765_431) {
            let at = UNIX_EPOCH + Duration::from_secs(secs);
            assert_eq!(read_from_http(&told_by_http(at)), Some(at));
        }
        for bad in [
            "",
            "0",
            "Sun, 06 Nov 1994 08:49:37",
            "Sun, 06 Nov 1994 24:49:37 GMT",
            "Sun, 32 Nov 1994 08:49:37 GMT",
            "Sun, 06 Nix 1994 08:49:37 GMT",
            "Sun, 06 Nov 1964 08:49:37 GMT",
            "Xyz, 06 Nov 1994 08:49:37 GMT",
            "Sun, 06 Nov 1994 8:49:37 GMT",
            "Sun, 06 Nov 94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 94",
            "é, é é é é GMT",
        ] {
            assert_eq!(read_from_http(bad), None, "{bad}");
        }
    }
}
