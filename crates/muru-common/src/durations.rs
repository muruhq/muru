//! Durations as the configuration, the command line and the entries of a
//! list of request filters write them.

use std::time::Duration;

/// Parse a duration such as 250ms, 1.5s, 2m, 1h or 2 (seconds), as the
/// configuration and the command line write them.
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let text = text.trim();

    let (number, scale) = if let Some(number) = text.strip_suffix("ms") {
        (number, 0.001)
    } else if let Some(number) = text.strip_suffix('y') {
        (number, 365.0 * 86400.0)
    } else if let Some(number) = text.strip_suffix('d') {
        (number, 86400.0)
    } else if let Some(number) = text.strip_suffix('h') {
        (number, 3600.0)
    } else if let Some(number) = text.strip_suffix('m') {
        (number, 60.0)
    } else if let Some(number) = text.strip_suffix('s') {
        (number, 1.0)
    } else {
        (text, 1.0)
    };

    let value: f64 = number
        .trim()
        .parse()
        .map_err(|_| format!("{text:?} is not a duration, for example 250ms, 1.5s or 2m"))?;

    if value < 0.0 || !value.is_finite() {
        return Err(format!("{text:?} is not a duration"));
    }

    Ok(Duration::from_secs_f64(value * scale))
}

/// Write a duration the way the configuration accepts it: whole seconds
/// as `5s`, otherwise milliseconds as `250ms`.
pub fn format_duration(duration: Duration) -> String {
    let millis = duration.as_millis();

    if millis != 0 && millis.is_multiple_of(1000) {
        format!("{}s", millis / 1000)
    } else {
        format!("{millis}ms")
    }
}

/// Parse a GIL switch interval, a duration such as 2ms or 0.5ms, in the
/// whole microseconds `sys.setswitchinterval` keeps. One under a
/// microsecond is refused, since Python would keep it as zero.
pub fn parse_switch_interval(text: &str) -> Result<u64, String> {
    let micros = parse_duration(text)?.as_micros() as u64;

    if micros == 0 {
        return Err(format!("{text:?} is less than a microsecond"));
    }

    Ok(micros)
}

/// Write a GIL switch interval in microseconds the way the configuration
/// accepts it, with a fraction of a millisecond where it has one: `2ms`,
/// `0.5ms`.
pub fn format_switch_interval(micros: u64) -> String {
    if micros.is_multiple_of(1000) {
        format_duration(Duration::from_micros(micros))
    } else {
        format!("{}ms", micros as f64 / 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_switch_interval_keeps_parts_of_a_millisecond() {
        for (text, micros) in [
            ("2ms", 2_000),
            ("0.5ms", 500),
            ("0.001ms", 1),
            ("1.234ms", 1_234),
            ("1s", 1_000_000),
        ] {
            assert_eq!(parse_switch_interval(text), Ok(micros), "{text}");
            assert_eq!(format_switch_interval(micros), text);
        }

        assert_eq!(parse_switch_interval("0.005"), Ok(5_000));
        assert!(parse_switch_interval("0").is_err());
        assert!(parse_switch_interval("0.0001ms").is_err());
        assert!(parse_switch_interval("soon").is_err());
    }
}
