//! Lengths of time, as people write and read them.

use std::time::Duration;

/// `90s`, `5m`, `1.5h`.
pub fn parse(text: &str) -> Result<Duration, String> {
    let number = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let seconds = match &text[number.len()..] {
        "s" => 1.0,
        "m" => 60.0,
        "h" => 3600.0,
        "" if plain(number) => {
            return Err(format!(
                "'{number}' needs a unit: {number}s, {number}m or {number}h"
            ));
        }
        _ => return Err(not_a_duration(text)),
    };
    // Digits and a point only: parsing alone would accept "inf" and "1e3".
    let number = number.parse::<f64>().ok().filter(|_| plain(number));
    number
        .and_then(|number| Duration::try_from_secs_f64(number * seconds).ok())
        .ok_or_else(|| not_a_duration(text))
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
    format!("'{text}' is no duration; write it like 90s, 5m or 1h")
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
        let long = "99999999999999999999999h";
        for text in [
            "", "s", "soon", "-1s", "1e3s", "infs", ".s", "5min", "1h30m", long,
        ] {
            let error = parse(text).unwrap_err();
            assert!(error.contains("is no duration"), "{text}: {error}");
        }
    }
}
