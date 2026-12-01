//! When an unsuccessful response says the provider may be asked again: its
//! `Retry-After`, the rate-limit reset headers providers send, or the same
//! headers echoed in a JSON error body.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{DATE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};
use serde_json::{Map, Value};

/// The limits whose state providers report in headers: the request and
/// token limits of the `OpenAI` API, a gateway's single limit, and the
/// limits of the Anthropic API.
const LIMITS: [Limit; 7] = [
    Limit {
        form: ResetForm::Duration,
        remaining: "x-ratelimit-remaining-requests",
        reset: "x-ratelimit-reset-requests",
    },
    Limit {
        form: ResetForm::Duration,
        remaining: "x-ratelimit-remaining-tokens",
        reset: "x-ratelimit-reset-tokens",
    },
    Limit {
        form: ResetForm::Number,
        remaining: "x-ratelimit-remaining",
        reset: "x-ratelimit-reset",
    },
    Limit {
        form: ResetForm::Timestamp,
        remaining: "anthropic-ratelimit-requests-remaining",
        reset: "anthropic-ratelimit-requests-reset",
    },
    Limit {
        form: ResetForm::Timestamp,
        remaining: "anthropic-ratelimit-tokens-remaining",
        reset: "anthropic-ratelimit-tokens-reset",
    },
    Limit {
        form: ResetForm::Timestamp,
        remaining: "anthropic-ratelimit-input-tokens-remaining",
        reset: "anthropic-ratelimit-input-tokens-reset",
    },
    Limit {
        form: ResetForm::Timestamp,
        remaining: "anthropic-ratelimit-output-tokens-remaining",
        reset: "anthropic-ratelimit-output-tokens-reset",
    },
];

/// Smallest `x-ratelimit-reset` read as Unix seconds, in 2001; a smaller
/// number counts seconds from now.
const UNIX_SECONDS_FROM: f64 = 1e9;

/// Smallest `x-ratelimit-reset` read as Unix milliseconds: as seconds it
/// would lie three thousand years ahead, as milliseconds in 1973.
const UNIX_MILLIS_FROM: f64 = 1e11;

/// Returns how long from `now` the rate limit behind a `429` with `headers`
/// and `body` resets, uncapped; a reset already past reads as zero.
///
/// The response headers are read first and, when they carry no reset, the
/// first object nested in a JSON `body` that does, such as the upstream
/// headers a gateway echoes in its error metadata. In either, `Retry-After`
/// (delta-seconds or an HTTP date) wins; without it, the reset of a limit
/// in [`LIMITS`]: `x-ratelimit-reset-requests` and
/// `x-ratelimit-reset-tokens` (`OpenAI` durations), the
/// `anthropic-ratelimit-*-reset` headers (RFC 3339), and
/// `x-ratelimit-reset` (seconds from now, or Unix seconds or milliseconds,
/// told apart by magnitude).
///
/// Each limit's `remaining` header says whether it is the one that was
/// hit: the latest reset among the limits with nothing remaining is
/// returned, since the request is refused until every one of them resets.
/// When no limit reports itself spent, the soonest reset is, since a retry
/// sent too early only meets the limit again while one sent too late may
/// be given up for nothing.
///
/// Resets given as a time are read against the response's `Date` when it
/// carries one, so a local clock that runs behind or ahead of the
/// provider's does not stretch or cut the wait, and else against `now`.
pub(crate) fn reset(headers: &HeaderMap, body: &str, now: SystemTime) -> Option<Duration> {
    let now = text(headers, DATE.as_str())
        .and_then(|date| httpdate::parse_http_date(date).ok())
        .unwrap_or(now);

    header_reset(headers, now).or_else(|| {
        serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|body| echoed_reset(&body, now))
    })
}

/// Returns the `Retry-After` in `headers`, read as delta-seconds or an HTTP
/// date relative to `now`, uncapped; a date already past reads as zero, and
/// any other value as absent.
pub(crate) fn retry_after(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let value = text(headers, RETRY_AFTER.as_str())?;
    let delay = match value.parse::<u64>() {
        Ok(seconds) => Duration::from_secs(seconds),
        Err(_) => until(httpdate::parse_http_date(value).ok()?, now),
    };

    Some(delay)
}

/// Returns the reset `headers` carry, as [`reset`] reads one set of
/// headers.
fn header_reset(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    if let Some(delay) = retry_after(headers, now) {
        return Some(delay);
    }
    let resets: Vec<_> = LIMITS
        .iter()
        .filter_map(|limit| limit.reset(headers, now))
        .collect();
    let spent = resets
        .iter()
        .filter_map(|(reset, is_spent)| is_spent.then_some(*reset));

    spent
        .max()
        .or_else(|| resets.iter().map(|(reset, _)| *reset).min())
}

/// How a limit's reset header states when the limit resets.
#[derive(Clone, Copy)]
enum ResetForm {
    /// An `OpenAI` duration from now, such as `1s` or `6m0s`.
    Duration,
    /// Seconds from now, or Unix time in seconds or milliseconds.
    Number,
    /// An RFC 3339 timestamp.
    Timestamp,
}

/// The headers reporting the state of one limit of a provider.
struct Limit {
    form: ResetForm,
    /// Header carrying how much of the limit is left.
    remaining: &'static str,
    /// Header carrying when the limit resets.
    reset: &'static str,
}

impl Limit {
    /// Returns how long from `now` this limit resets according to
    /// `headers`, and whether they report it spent; `None` when they carry
    /// no reset of it.
    fn reset(&self, headers: &HeaderMap, now: SystemTime) -> Option<(Duration, bool)> {
        let value = text(headers, self.reset)?;
        let reset = match self.form {
            ResetForm::Duration => duration(value),
            ResetForm::Number => number_reset(value, now),
            ResetForm::Timestamp => rfc3339(value).map(|time| until(time, now)),
        }?;
        let is_spent = text(headers, self.remaining)
            .and_then(|remaining| remaining.parse::<f64>().ok())
            .is_some_and(|remaining| remaining <= 0.0);

        Some((reset, is_spent))
    }
}

/// Returns the reset of the first object in `value`, searched depth-first,
/// whose members read as headers carrying one.
fn echoed_reset(value: &Value, now: SystemTime) -> Option<Duration> {
    let object = value.as_object()?;

    header_reset(&echoed_headers(object), now)
        .or_else(|| object.values().find_map(|nested| echoed_reset(nested, now)))
}

/// Returns the string and number members of `object` that form valid
/// headers.
fn echoed_headers(object: &Map<String, Value>) -> HeaderMap {
    object
        .iter()
        .filter_map(|(name, value)| {
            let value = match value {
                Value::String(text) => text.clone(),
                Value::Number(number) => number.to_string(),
                _ => return None,
            };

            Some((
                HeaderName::from_bytes(name.as_bytes()).ok()?,
                HeaderValue::from_str(&value).ok()?,
            ))
        })
        .collect()
}

/// Returns the trimmed text of header `name`, or `None` when it is absent
/// or not text.
fn text<'headers>(headers: &'headers HeaderMap, name: &str) -> Option<&'headers str> {
    headers.get(name)?.to_str().ok().map(str::trim)
}

/// Returns the time from `now` until `time`, or zero once it has passed.
fn until(time: SystemTime, now: SystemTime) -> Duration {
    time.duration_since(now).unwrap_or_default()
}

/// Reads an `OpenAI` duration: decimal numbers each followed by `h`, `m`,
/// `s`, or `ms`, such as `6m0s` or `7.66s`.
fn duration(value: &str) -> Option<Duration> {
    let mut seconds = 0.0;
    let mut rest = value;
    while !rest.is_empty() {
        let (number, tail) = rest.split_at(rest.find(|symbol: char| symbol.is_ascii_alphabetic())?);
        let (unit, tail) = tail.split_at(
            tail.find(|symbol: char| !symbol.is_ascii_alphabetic())
                .unwrap_or(tail.len()),
        );
        let scale = match unit {
            "h" => 3_600.0,
            "m" => 60.0,
            "s" => 1.0,
            "ms" => 0.001,
            _ => return None,
        };
        seconds += number.parse::<f64>().ok()? * scale;
        rest = tail;
    }

    Duration::try_from_secs_f64(seconds).ok()
}

/// Reads a numeric `x-ratelimit-reset` relative to `now`: seconds from now
/// below [`UNIX_SECONDS_FROM`], Unix seconds below [`UNIX_MILLIS_FROM`],
/// and Unix milliseconds from there.
fn number_reset(value: &str, now: SystemTime) -> Option<Duration> {
    let number = value.parse::<f64>().ok()?;
    if number < UNIX_SECONDS_FROM {
        return Duration::try_from_secs_f64(number).ok();
    }
    let unix_seconds = if number < UNIX_MILLIS_FROM {
        number
    } else {
        number / 1_000.0
    };
    let since_epoch = Duration::try_from_secs_f64(unix_seconds).ok()?;

    Some(until(UNIX_EPOCH.checked_add(since_epoch)?, now))
}

/// Reads an RFC 3339 timestamp from 1970 on, to the second, with a `Z` or
/// `±hh:mm` offset. Every field is parsed into a small integer and checked
/// against its calendar range, so no value overflows the arithmetic.
fn rfc3339(value: &str) -> Option<SystemTime> {
    let (date, time) = value.split_once(['T', 't', ' '])?;
    let (clock, zone) = time.split_at(time.find(['Z', 'z', '+', '-'])?);
    let mut date = date
        .split('-')
        .map(|part| part.parse::<u16>().ok().map(i64::from));
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let mut clock = clock
        .split('.')
        .next()?
        .split(':')
        .map(|part| part.parse::<u8>().ok().map(i64::from));
    let (hour, minute, second) = (clock.next()??, clock.next()??, clock.next()??);
    let offset = if zone.eq_ignore_ascii_case("z") {
        0
    } else {
        let (hours, minutes) = zone.split_once(':')?;
        let sign = if zone.starts_with('-') { -1 } else { 1 };

        i64::from(hours.parse::<i8>().ok()?) * 3_600
            + sign * i64::from(minutes.parse::<u8>().ok()?) * 60
    };
    let is_calendar_time = (1970..=9999).contains(&year)
        && (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour < 24
        && minute < 60
        && second <= 60
        && offset.abs() < 86_400;
    if !is_calendar_time {
        return None;
    }

    // Days since the Unix epoch of a proleptic Gregorian date, counting
    // years from March so a leap day ends its year.
    let march_year = year - i64::from(month <= 2);
    let year_of_era = march_year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = march_year.div_euclid(400) * 146_097 + day_of_era - 719_468;
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second - offset;

    UNIX_EPOCH.checked_add(Duration::from_secs(u64::try_from(seconds).ok()?))
}

#[cfg(test)]
#[path = "rate_limit_test.rs"]
mod tests;
