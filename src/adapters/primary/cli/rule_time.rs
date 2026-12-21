//! RFC3339 timestamps for opensnitchd rule files.
//!
//! Rule files store `created` and `updated` as RFC3339 strings with a
//! nanosecond fraction and a numeric offset (Go's `encoding/json` output for
//! `time.Time`); the wire DTO and the domain use unix seconds. Only whole
//! seconds are kept: nothing else in the program needs sub-second precision.

use thiserror::Error;

/// Text that is not an RFC3339 timestamp.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{text:?} is not an RFC3339 timestamp ({reason})")]
pub struct TimestampError {
    /// The rejected input.
    pub text: String,
    /// Which part was wrong.
    pub reason: &'static str,
}

/// Parse `text` to unix seconds, dropping fractional seconds.
///
/// Accepts `YYYY-MM-DDTHH:MM:SS[.fraction](Z|±HH:MM)`.
///
/// # Errors
/// Returns [`TimestampError`] when a field is missing, out of range, or not a
/// number.
pub fn parse_unix_seconds(text: &str) -> Result<i64, TimestampError> {
    parse(text).map_err(|reason| TimestampError {
        text: text.to_owned(),
        reason,
    })
}

fn parse(text: &str) -> Result<i64, &'static str> {
    if !text.is_ascii() {
        return Err("non-ASCII byte");
    }
    let bytes = text.as_bytes();
    if bytes.len() < 20 {
        return Err("too short");
    }
    let year = digits(bytes, 0, 4).ok_or("bad year")?;
    if bytes.get(4) != Some(&b'-') {
        return Err("missing '-' after year");
    }
    let month = digits(bytes, 5, 2).ok_or("bad month")?;
    if bytes.get(7) != Some(&b'-') {
        return Err("missing '-' after month");
    }
    let day = digits(bytes, 8, 2).ok_or("bad day")?;
    if !matches!(bytes.get(10).copied(), Some(b'T' | b't')) {
        return Err("missing 'T' between date and time");
    }
    let hour = digits(bytes, 11, 2).ok_or("bad hour")?;
    if bytes.get(13) != Some(&b':') {
        return Err("missing ':' after hour");
    }
    let minute = digits(bytes, 14, 2).ok_or("bad minute")?;
    if bytes.get(16) != Some(&b':') {
        return Err("missing ':' after minute");
    }
    let second = digits(bytes, 17, 2).ok_or("bad second")?;
    let mut at = 19;
    if bytes.get(at) == Some(&b'.') {
        at += 1;
        let start = at;
        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        if at == start {
            return Err("empty fraction");
        }
    }
    let offset = match bytes.get(at).copied() {
        Some(b'Z' | b'z') => {
            if at + 1 != bytes.len() {
                return Err("trailing text after 'Z'");
            }
            0_i64
        }
        Some(sign @ (b'+' | b'-')) => {
            if at + 6 != bytes.len() {
                return Err("offset must be ±HH:MM");
            }
            let hours = digits(bytes, at + 1, 2).ok_or("bad offset hour")?;
            if bytes.get(at + 3) != Some(&b':') {
                return Err("missing ':' in offset");
            }
            let minutes = digits(bytes, at + 4, 2).ok_or("bad offset minute")?;
            if hours > 23 || minutes > 59 {
                return Err("offset out of range");
            }
            let magnitude = i64::from(hours) * 3600 + i64::from(minutes) * 60;
            if sign == b'-' { -magnitude } else { magnitude }
        }
        _ => return Err("missing timezone"),
    };
    if !(1..=12).contains(&month) {
        return Err("month out of range");
    }
    if day == 0 || day > days_in_month(year, month) {
        return Err("day out of range");
    }
    if hour > 23 {
        return Err("hour out of range");
    }
    if minute > 59 {
        return Err("minute out of range");
    }
    if second > 59 {
        return Err("second out of range");
    }
    let days = days_from_civil(i64::from(year), i64::from(month), i64::from(day));
    Ok(
        days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second)
            - offset,
    )
}

fn digits(bytes: &[u8], start: usize, len: usize) -> Option<u32> {
    let end = start.checked_add(len)?;
    let mut value = 0_u32;
    for byte in bytes.get(start..end)? {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value
            .checked_mul(10)?
            .checked_add(u32::from(byte.saturating_sub(b'0')))?;
    }
    Some(value)
}

const fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

const fn is_leap(year: u32) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

/// Days since 1970-01-01 (Howard Hinnant's civil-date algorithm).
const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn parses_offsets_fractions_and_utc() -> R {
        // The §7.1 example timestamp with a 9-digit fraction and +01:00.
        assert_eq!(
            parse_unix_seconds("2020-12-13T18:06:52.209804547+01:00")?,
            1_607_879_212
        );
        assert_eq!(parse_unix_seconds("2020-12-13T17:06:52Z")?, 1_607_879_212);
        assert_eq!(parse_unix_seconds("2023-11-14T22:13:20Z")?, 1_700_000_000);
        assert_eq!(
            parse_unix_seconds("2023-11-14T23:13:20.123456789+01:00")?,
            1_700_000_000
        );
        assert_eq!(
            parse_unix_seconds("2023-11-14T17:13:20-05:00")?,
            1_700_000_000
        );
        assert_eq!(parse_unix_seconds("1970-01-01T00:00:00Z")?, 0);
        assert_eq!(parse_unix_seconds("2024-02-29T00:00:00Z")?, 1_709_164_800);
        Ok(())
    }

    #[test]
    fn refuses_anything_else() -> R {
        for bad in [
            "1700000000",
            "",
            "2020-12-13",
            "2020-12-13T18:06:52",
            "2020-13-01T00:00:00Z",
            "2023-02-29T00:00:00Z",
            "2020-12-13T24:00:00Z",
            "2020-12-13T18:06:61Z",
            "2020-12-13T18:06:52.Z",
            "2020-12-13T18:06:52+0100",
            "2020-12-13T18:06:52Zjunk",
            "2020-12-13T18:06:52+25:00",
        ] {
            let err = parse_unix_seconds(bad).err().ok_or("accepted")?;
            assert!(!err.to_string().is_empty(), "{bad}");
        }
        Ok(())
    }
}
