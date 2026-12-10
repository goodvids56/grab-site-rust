//! Small parsers and validators shared by the binaries.

use std::sync::LazyLock;

use regex::Regex;

static DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]+$").unwrap());

/// The value of GRAB_SITE_PORT, or "29000" if it is not set.
pub fn grab_site_port_env() -> String {
    std::env::var("GRAB_SITE_PORT").unwrap_or_else(|_| "29000".to_string())
}

/// Parse GRAB_SITE_PORT: a port or a comma-separated list of ports (default 29000).
pub fn parse_ports(value: &str) -> Result<Vec<u16>, String> {
    let mut ports = Vec::new();
    for part in value.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let port: i64 = part.parse().map_err(|_| {
            format!(
                "GRAB_SITE_PORT={value:?} is not a port number or a comma-separated list of port numbers"
            )
        })?;
        if !(1..=65535).contains(&port) {
            return Err(format!(
                "GRAB_SITE_PORT={value:?} has port {port}, which is not between 1 and 65535"
            ));
        }
        ports.push(port as u16);
    }
    if ports.is_empty() {
        return Err(format!("No ports in GRAB_SITE_PORT={value:?}"));
    }
    Ok(ports)
}

/// Parse a delay in milliseconds, "NUM" or "MIN-MAX", into (min, max).
///
/// Used by both the --delay option and the DIR/delay control file, so the two
/// accept exactly the same values.
pub fn parse_delay(value: &str) -> Result<(u64, u64), String> {
    let parts: Vec<&str> = value.split('-').collect();
    if parts.len() > 2 {
        return Err(format!("delay {value:?} has too many '-' separators"));
    }
    let mut numbers = Vec::new();
    for part in parts {
        let part = part.trim();
        if !DIGITS.is_match(part) {
            return Err(format!(
                "delay {value:?} must be NUM or MIN-MAX, non-negative"
            ));
        }
        numbers.push(
            part.parse::<u64>()
                .map_err(|_| format!("delay {value:?} is too large"))?,
        );
    }
    let low = numbers[0];
    let high = *numbers.last().unwrap();
    if low > high {
        return Err(format!("delay {value:?} has MIN greater than MAX"));
    }
    Ok((low, high))
}

/// A recursion limit such as --level: a count, or no limit at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Count(u64),
    Infinite,
}

impl Limit {
    /// True if `value` is within the limit.
    pub fn allows(self, value: u64) -> bool {
        match self {
            Limit::Infinite => true,
            Limit::Count(max) => value <= max,
        }
    }
}

impl std::fmt::Display for Limit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Limit::Infinite => write!(f, "inf"),
            Limit::Count(n) => write!(f, "{n}"),
        }
    }
}

/// Validate a count such as --level: a non-negative integer, or "inf".
pub fn parse_non_negative_or_inf(value: &str) -> Result<Limit, String> {
    let text = value.trim();
    if text == "inf" {
        return Ok(Limit::Infinite);
    }
    if !DIGITS.is_match(text) {
        return Err(format!("{value:?} must be a non-negative integer or 'inf'"));
    }
    text.parse()
        .map(Limit::Count)
        .map_err(|_| format!("{value:?} is too large"))
}

/// The level named by GRAB_SITE_LOG_LEVEL (default INFO); unknown names fall back to INFO.
pub fn log_level() -> log::LevelFilter {
    let name = std::env::var("GRAB_SITE_LOG_LEVEL").unwrap_or_else(|_| "INFO".into());
    match name.to_ascii_uppercase().as_str() {
        "DEBUG" | "NOTSET" => log::LevelFilter::Debug,
        "TRACE" => log::LevelFilter::Trace,
        "WARNING" | "WARN" => log::LevelFilter::Warn,
        "ERROR" | "CRITICAL" | "FATAL" => log::LevelFilter::Error,
        _ => log::LevelFilter::Info,
    }
}

static IGSET_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]*$").unwrap());

/// Fail unless name is a plain ignore set name such as "global".
pub fn check_igset_name(name: &str) -> Result<&str, String> {
    if !IGSET_NAME.is_match(name) {
        return Err(format!(
            "ignore set name {name:?} must be letters, digits, '-' or '_' only"
        ));
    }
    Ok(name)
}

/// Split a comma-separated ignore set list, dropping blank entries.
pub fn split_igsets(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// True for an absolute http:// or https:// URL with a host.
pub fn is_http_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return false;
    }
    let netloc = rest.split(['/', '?', '#']).next().unwrap_or("");
    !netloc.is_empty()
}

/// Parse a comma-separated list of HTTP status codes such as "404,410", each 100-599.
pub fn parse_status_codes(value: &str) -> Result<Vec<u16>, String> {
    let three_digits = Regex::new(r"^[0-9]{3}$").unwrap();
    let mut codes = Vec::new();
    for part in value.split(',') {
        let text = part.trim();
        let ok = three_digits.is_match(text) && (100..=599).contains(&text.parse::<u16>().unwrap());
        if !ok {
            return Err(format!(
                "--permanent-error-status-codes {value:?} must be a comma-separated list of HTTP status codes such as 404,410"
            ));
        }
        codes.push(text.parse().unwrap());
    }
    Ok(codes)
}

/// Seconds since the Unix epoch as a float, like Python's time.time().
pub fn unix_time_f64(t: std::time::SystemTime) -> f64 {
    t.duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_default_single_and_list() {
        assert_eq!(parse_ports("29000").unwrap(), vec![29000]);
        assert_eq!(parse_ports(" 1, 2 ,3,").unwrap(), vec![1, 2, 3]);
        assert_eq!(parse_ports("1,65535").unwrap(), vec![1, 65535]);
    }

    #[test]
    fn ports_errors() {
        assert!(parse_ports("").is_err());
        assert!(parse_ports(",").is_err());
        assert!(parse_ports("abc").is_err());
        assert!(parse_ports("0").is_err());
        assert!(parse_ports("65536").is_err());
    }

    #[test]
    fn delay_values() {
        assert_eq!(parse_delay("500").unwrap(), (500, 500));
        assert_eq!(parse_delay("500-1500").unwrap(), (500, 1500));
        assert_eq!(parse_delay(" 5 - 6 \n").unwrap(), (5, 6));
        for bad in ["", "-1", "1-2-3", "abc", "2-1", "1.5", "1-"] {
            assert!(parse_delay(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn non_negative_or_inf() {
        assert_eq!(parse_non_negative_or_inf("inf").unwrap(), Limit::Infinite);
        assert_eq!(parse_non_negative_or_inf("0").unwrap(), Limit::Count(0));
        assert_eq!(parse_non_negative_or_inf("5").unwrap(), Limit::Count(5));
        for bad in ["-1", "abc", "", "1.5", "infinity"] {
            assert!(parse_non_negative_or_inf(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn igset_names() {
        assert!(check_igset_name("global").is_ok());
        assert!(check_igset_name("no-thing_2").is_ok());
        for bad in ["", "../x", "a/b", ".hidden", "-x", "a b"] {
            assert!(check_igset_name(bad).is_err(), "{bad:?}");
        }
        assert_eq!(split_igsets(" a, ,b,"), vec!["a", "b"]);
    }

    #[test]
    fn http_urls() {
        assert!(is_http_url("http://example.com/"));
        assert!(is_http_url("HTTPS://example.com"));
        for bad in [
            "example.com",
            "ftp://x/",
            "http://",
            "http:///x",
            "javascript:alert(1)",
            "",
        ] {
            assert!(!is_http_url(bad), "{bad:?}");
        }
    }

    #[test]
    fn status_codes() {
        assert_eq!(parse_status_codes("404,410").unwrap(), vec![404, 410]);
        assert_eq!(parse_status_codes(" 404 ").unwrap(), vec![404]);
        for bad in ["", "40", "4040", "abc", "404,", "099", "600"] {
            assert!(parse_status_codes(bad).is_err(), "{bad:?}");
        }
    }
}
