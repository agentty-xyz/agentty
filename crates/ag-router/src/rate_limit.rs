//! When an unsuccessful response says the provider may be asked again: its
//! `Retry-After`, the rate-limit reset headers providers send, or the same
//! headers echoed in a JSON error body.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};
use serde_json::{Map, Value};

/// Headers carrying the time until a limit resets as an `OpenAI` duration,
/// such as `1s` or `6m0s`.
const DURATION_HEADERS: [&str; 2] = ["x-ratelimit-reset-requests", "x-ratelimit-reset-tokens"];

/// Header carrying a reset as a number: seconds from now, or Unix time in
/// seconds or milliseconds.
const NUMBER_HEADER: &str = "x-ratelimit-reset";

/// Anthropic headers carrying the time a limit resets as an RFC 3339
/// timestamp.
const TIMESTAMP_HEADERS: [&str; 4] = [
    "anthropic-ratelimit-requests-reset",
    "anthropic-ratelimit-tokens-reset",
    "anthropic-ratelimit-input-tokens-reset",
    "anthropic-ratelimit-output-tokens-reset",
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
/// (delta-seconds or an HTTP date) wins; without it, the soonest of
/// `x-ratelimit-reset-requests` and `x-ratelimit-reset-tokens` (`OpenAI`
/// durations), the `anthropic-ratelimit-*-reset` headers (RFC 3339), and
/// `x-ratelimit-reset` (seconds from now, or Unix seconds or milliseconds,
/// told apart by magnitude). The soonest is used because these headers do
/// not say which limit was hit, and a retry sent too early only meets the
/// limit again.
pub(crate) fn reset(headers: &HeaderMap, body: &str, now: SystemTime) -> Option<Duration> {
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
    let durations = DURATION_HEADERS
        .iter()
        .filter_map(|name| duration(text(headers, name)?));
    let timestamps = TIMESTAMP_HEADERS
        .iter()
        .filter_map(|name| Some(until(rfc3339(text(headers, name)?)?, now)));
    let number = text(headers, NUMBER_HEADER).and_then(|value| number_reset(value, now));

    retry_after(headers, now).or_else(|| durations.chain(timestamps).chain(number).min())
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
/// `±hh:mm` offset.
fn rfc3339(value: &str) -> Option<SystemTime> {
    let (date, time) = value.split_once(['T', 't', ' '])?;
    let (clock, zone) = time.split_at(time.find(['Z', 'z', '+', '-'])?);
    let mut date = date.split('-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let mut clock = clock
        .split('.')
        .next()?
        .split(':')
        .map(|part| part.parse::<i64>().ok());
    let (hour, minute, second) = (clock.next()??, clock.next()??, clock.next()??);
    let offset = if zone.eq_ignore_ascii_case("z") {
        0
    } else {
        let (hours, minutes) = zone.split_once(':')?;
        let sign = if zone.starts_with('-') { -1 } else { 1 };

        hours.parse::<i64>().ok()? * 3_600 + sign * minutes.parse::<i64>().ok()? * 60
    };
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) {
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
