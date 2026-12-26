use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;

use super::Error;
use crate::term::escape_controls;

const DAY_SECS: f64 = 86_400.0;
const MAX_SPAN_SECS: f64 = 100_000.0 * DAY_SECS;

// Which end of the range a time expression bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Bound {
    Since,
    Until,
}

pub(super) fn parse_bound(
    raw: &str,
    bound: Bound,
    now: Timestamp,
    zone: &TimeZone,
) -> Result<Timestamp, Error> {
    let text = raw.trim();
    let shown = escape_controls(raw);

    if let Some(seconds) = duration_seconds(text.strip_prefix('-').unwrap_or(text)) {
        if text.starts_with('-') || seconds <= 0.0 {
            return Err(Error::usage(format!(
                "invalid time filter \"{shown}\": duration must be positive"
            )));
        }
        let earlier = (seconds <= MAX_SPAN_SECS)
            .then(|| return SignedDuration::try_from_secs_f64(seconds).ok())
            .flatten()
            .and_then(|span| return now.checked_sub(span).ok());
        return earlier.ok_or_else(|| {
            return Error::usage(format!(
                "invalid time filter \"{shown}\": duration is too long"
            ));
        });
    }

    return absolute(text, bound, now, zone).ok_or_else(|| {
        return Error::usage(format!(
            "invalid time filter \"{shown}\": expected a positive duration (15m, 2h, 1d, 1w), today, yesterday, or timestamp"
        ));
    });
}

fn absolute(text: &str, bound: Bound, now: Timestamp, zone: &TimeZone) -> Option<Timestamp> {
    let today = now.to_zoned_datetime(zone.clone()).date();

    if text.eq_ignore_ascii_case("today") {
        return day_bound(today, bound, zone);
    }
    if text.eq_ignore_ascii_case("yesterday") {
        return day_bound(today.yesterday().ok()?, bound, zone);
    }
    if let Ok(instant) = text.parse::<Timestamp>() {
        return Some(instant);
    }
    for format in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"] {
        if let Ok(civil) = DateTime::strptime(format, text) {
            return instant(civil, zone);
        }
    }

    if let Ok(date) = Date::strptime("%Y-%m-%d", text) {
        return day_bound(date, bound, zone);
    }
    for format in ["%H:%M:%S", "%H:%M"] {
        if let Ok(clock) = Time::strptime(format, text) {
            let candidate = instant(today.to_datetime(clock), zone)?;

            if candidate <= now {
                return Some(candidate);
            }
            return instant(today.yesterday().ok()?.to_datetime(clock), zone);
        }
    }
    return None;
}

// A local time that a clock change skips or repeats resolves as in RFC 5545.
fn instant(civil: DateTime, zone: &TimeZone) -> Option<Timestamp> {
    return Some(civil.to_zoned_datetime(zone.clone()).ok()?.timestamp());
}

fn day_start(date: Date, zone: &TimeZone) -> Option<Timestamp> {
    // Where clocks skip midnight, the day starts at the first instant after it.
    return Some(date.to_zoned_datetime(zone.clone()).ok()?.timestamp());
}

// A date stands for the whole day, so as an upper bound it is its last instant.
fn day_bound(date: Date, bound: Bound, zone: &TimeZone) -> Option<Timestamp> {
    return match bound {
        Bound::Since => day_start(date, zone),
        Bound::Until => day_start(date.tomorrow().ok()?, zone)?
            .checked_sub(SignedDuration::from_nanos(1))
            .ok(),
    };
}

// Sums a compound duration such as `1w2d3h`; `None` when `text` is something else.
fn duration_seconds(text: &str) -> Option<f64> {
    let mut rest = text;
    let mut total = 0.0;

    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let unit_start = rest.find(|ch: char| return !ch.is_ascii_digit() && ch != '.')?;
        let (number, tail) = rest.split_at_checked(unit_start)?;
        let unit_end = tail
            .find(|ch: char| return !ch.is_ascii_alphabetic())
            .unwrap_or(tail.len());
        let (unit, tail) = tail.split_at_checked(unit_end)?;
        let scale = match unit.to_ascii_lowercase().as_str() {
            "ns" => 1e-9,
            "us" => 1e-6,
            "ms" => 1e-3,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3_600.0,
            "d" => DAY_SECS,
            "w" => 7.0 * DAY_SECS,
            _ => return None,
        };
        total += number.parse::<f64>().ok()? * scale;
        rest = tail;
    }

    return Some(total);
}

// Accepts RFC 3339, `YYYY-MM-DD HH:MM:SS` in UTC, and Unix epochs in seconds,
// milliseconds, microseconds or nanoseconds.
pub(super) fn parse_record_time(value: &Value) -> Option<Timestamp> {
    if let Some(number) = value.as_i64() {
        return epoch_integer(number);
    }
    if let Some(number) = value.as_f64() {
        return epoch_float(number);
    }

    let text = value.as_str()?.trim();
    if let Ok(instant) = text.parse::<Timestamp>() {
        return Some(instant);
    }
    if text.contains(':') {
        let civil = text.parse::<DateTime>().ok()?;
        return instant(civil, &TimeZone::UTC);
    }
    if let Ok(number) = text.parse::<i64>() {
        return epoch_integer(number);
    }
    return epoch_float(text.parse::<f64>().ok()?);
}

fn epoch_integer(value: i64) -> Option<Timestamp> {
    let instant = match value {
        ..=0 => return None,
        1_000_000_000_000_000_000.. => Timestamp::from_nanosecond(i128::from(value)),
        1_000_000_000_000_000.. => Timestamp::from_microsecond(value),
        1_000_000_000_000.. => Timestamp::from_millisecond(value),
        _ => Timestamp::from_second(value),
    };
    return instant.ok();
}

fn epoch_float(value: f64) -> Option<Timestamp> {
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    let per_second = if value >= 1e18 {
        1e9
    } else if value >= 1e15 {
        1e6
    } else if value >= 1e12 {
        1e3
    } else {
        1.0
    };
    let since_epoch = SignedDuration::try_from_secs_f64(value / per_second).ok()?;
    return Timestamp::from_duration(since_epoch).ok();
}
