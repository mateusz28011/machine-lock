//! Lengths of time, as people write and read them.

use std::time::Duration;

/// A year. The clocks of the systems cannot count to every number that can be written.
const LONGEST: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// `90s`, `5m`, `1.5h`, and also what `show` writes: `2h 5m`.
pub fn parse(text: &str) -> Result<Duration, String> {
    if plain(text) {
        return Err(format!(
            "'{text}' needs a unit: {text}s, {text}m or {text}h"
        ));
    }
    let mut seconds = 0.0;
    let mut last_unit = f64::INFINITY;
    let mut rest = text;
    while !rest.is_empty() || last_unit.is_infinite() {
        let part = part(rest).filter(|(_, unit, _)| *unit < last_unit);
        let (number, unit, after) = part.ok_or_else(|| not_a_duration(text))?;
        seconds += number * unit;
        last_unit = unit;
        rest = after;
    }
    let time = Duration::try_from_secs_f64(seconds).ok();
    time.filter(|time| *time <= LONGEST).ok_or_else(|| {
        let longest = show_limit(Some(LONGEST));
        format!("'{text}' is too long: at most {longest}")
    })
}

/// The number that `text` begins with, the seconds of its unit, and what comes after them.
fn part(text: &str) -> Option<(f64, f64, &str)> {
    let (number, rest) = text.split_at(text.find(|c: char| c.is_ascii_alphabetic())?);
    let unit = match rest.as_bytes()[0] {
        b's' => 1.0,
        b'm' => 60.0,
        b'h' => 3600.0,
        _ => return None,
    };
    // Digits and a point only: parsing alone would accept "inf" and "1e3".
    let number = number.parse().ok().filter(|_| plain(number))?;
    Some((number, unit, rest[1..].trim_start()))
}

/// The same, or `none` for no limit.
pub fn parse_limit(text: &str) -> Result<Option<Duration>, String> {
    match text {
        "none" => Ok(None),
        _ => parse(text).map(Some),
    }
}

fn plain(number: &str) -> bool {
    !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

fn not_a_duration(text: &str) -> String {
    format!("'{text}' is no duration; write it like 90s, 5m or 1h30m")
}

/// `46s`, `3m 18s`, `2h 5m`.
pub fn show(time: Duration) -> String {
    let seconds = time.as_secs();
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// As `parse` reads it.
pub fn show_limit(limit: Option<Duration>) -> String {
    let Some(limit) = limit else {
        return "none".to_owned();
    };
    let seconds = limit.as_secs_f64();
    match limit.as_secs() {
        whole if whole > 0 && seconds % 3600.0 == 0.0 => format!("{}h", whole / 3600),
        whole if whole > 0 && seconds % 60.0 == 0.0 => format!("{}m", whole / 60),
        _ => format!("{seconds}s"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_read_and_shown() {
        for (text, seconds, shown) in [
            ("90s", 90.0, "1m 30s"),
            ("5m", 300.0, "5m 0s"),
            ("1h", 3600.0, "1h 0m"),
            ("1.5h", 5400.0, "1h 30m"),
            ("9m30s", 570.0, "9m 30s"),
            ("3m 18s", 198.0, "3m 18s"),
            ("1h 2m 3s", 3723.0, "1h 2m"),
            ("0.25s", 0.25, "0s"),
            ("0s", 0.0, "0s"),
        ] {
            let time = parse(text).unwrap();
            assert_eq!(time.as_secs_f64(), seconds, "{text}");
            assert_eq!(show(time), shown, "{text}");
            assert_eq!(parse(&show_limit(Some(time))), Ok(time), "{text}");
        }
        assert_eq!(parse_limit("none"), Ok(None));
        assert_eq!(show_limit(None), "none");
    }

    #[test]
    fn a_bare_number_is_refused_with_a_hint() {
        assert_eq!(
            parse("90").unwrap_err(),
            "'90' needs a unit: 90s, 90m or 90h"
        );
        for text in [
            "", " ", "s", "soon", "-1s", "1e3s", "infs", ".s", "5min", "1h30", "30m1h", "1m1m",
            "1h,5m",
        ] {
            let error = parse(text).unwrap_err();
            assert!(error.contains("is no duration"), "{text}: {error}");
        }
    }

    #[test]
    fn what_no_clock_can_count_is_refused() {
        assert!(parse("8760h").is_ok());
        for text in ["8761h", "4000000000000h", "99999999999999999999999h"] {
            let expected = format!("'{text}' is too long: at most 8760h");
            assert_eq!(parse(text).unwrap_err(), expected);
        }
    }
}
