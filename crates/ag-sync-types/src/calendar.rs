//! Dates as Sync's texts name them, which every reader of a time computes
//! alike, and the times a caller writes.

/// One minute, in milliseconds.
const MINUTE_MS: u64 = 60 * 1_000;

/// One day, in milliseconds.
const DAY_MS: u64 = 24 * 60 * MINUTE_MS;

/// Returns the UTC calendar date of `ms`, in Unix epoch milliseconds, as
/// `YYYY-MM-DD`.
pub fn date(ms: u64) -> String {
    // Days since 1970-01-01 shifted to 0000-03-01, so a leap day ends a year.
    let shifted = ms / DAY_MS + 719_468;
    let era = shifted / 146_097;
    let day_of_era = shifted % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);

    format!("{year:04}-{month:02}-{day:02}")
}

/// Returns the time `value` names, in Unix epoch milliseconds, to the
/// second: an RFC 3339 time, such as `2026-12-24T09:00:00Z`, or a date as
/// `YYYY-MM-DD`, which is the start of that day in UTC. Any other text, and a
/// time before 1970, is `None`.
pub fn instant(value: &str) -> Option<u64> {
    let value = value.trim();
    let (day, time) = value.split_at_checked("YYYY-MM-DD".len())?;
    let day_ms = start_of(day)?;
    if time.is_empty() {
        return Some(day_ms);
    }
    let (clock, zone) = time
        .strip_prefix(['T', 't', ' '])?
        .split_at_checked("HH:MM:SS".len())?;
    let (hours_and_minutes, seconds) = clock.rsplit_once(':')?;
    let ms = day_ms + minutes(hours_and_minutes)? * MINUTE_MS + two_digits(seconds, 59)? * 1_000;

    match zone_of(zone)? {
        Zone::Utc => Some(ms),
        Zone::Ahead(offset) => ms.checked_sub(offset * MINUTE_MS),
        Zone::Behind(offset) => Some(ms + offset * MINUTE_MS),
    }
}

/// How far a time's clock is from UTC, in minutes.
enum Zone {
    Ahead(u64),
    Behind(u64),
    Utc,
}

/// Returns the zone that ends a time, after the fraction of a second it may
/// start with.
fn zone_of(text: &str) -> Option<Zone> {
    let zone = match text.strip_prefix('.') {
        Some(fraction) => {
            let zone = fraction.trim_start_matches(|digit: char| digit.is_ascii_digit());
            if zone.len() == fraction.len() {
                return None;
            }

            zone
        }
        None => text,
    };
    if zone.eq_ignore_ascii_case("Z") {
        return Some(Zone::Utc);
    }

    zone.strip_prefix('+')
        .and_then(minutes)
        .map(Zone::Ahead)
        .or_else(|| zone.strip_prefix('-').and_then(minutes).map(Zone::Behind))
}

/// Returns the minutes of `HH:MM`.
fn minutes(text: &str) -> Option<u64> {
    let (hours, minutes) = text.split_once(':')?;

    Some(two_digits(hours, 23)? * 60 + two_digits(minutes, 59)?)
}

/// Returns the number that `text`, two ASCII digits, writes, when it is at
/// most `max`.
fn two_digits(text: &str, max: u64) -> Option<u64> {
    (text.len() == 2)
        .then(|| number(text))
        .flatten()
        .filter(|value| *value <= max)
}

/// Returns the number that `text`, ASCII digits alone, writes.
fn number(text: &str) -> Option<u64> {
    text.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| text.parse().ok())
        .flatten()
}

/// Returns the start in UTC of the day `text` names as `YYYY-MM-DD`, in Unix
/// epoch milliseconds, or `None` for a day no calendar has.
fn start_of(text: &str) -> Option<u64> {
    let mut parts = text.splitn(3, '-').map(number);
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    // The inverse of `date`: a year starts on 1 March, so a leap day ends it.
    let year = year.checked_sub(u64::from(month <= 2))?;
    let month_index = (month + 9) % 12;
    let days =
        (year * 365 + year / 4 - year / 100 + year / 400) + (153 * month_index + 2) / 5 + day;
    let ms = days.checked_sub(719_469)? * DAY_MS;

    // A day that does not exist, such as 30 February, reads as another one.
    (date(ms) == text).then_some(ms)
}

#[cfg(test)]
#[path = "calendar_test.rs"]
mod tests;
