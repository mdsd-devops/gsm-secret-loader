use crate::yaml_config;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::time::Duration;

pub const USAGE: &str = "Usage: secret-loader [--service-account-file PATH] [--config FILE] [--secret ENV=projects/PROJECT/secrets/ID/versions/VERSION ...] [--timeout 30s] -- COMMAND [ARG...]

Use Application Default Credentials unless a service account JSON key is specified.
Pass only references. The application receives values in its environment.
The timeout covers all secret reads. An explicit --timeout overrides the YAML timeout.";

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const INVALID_FLAG: &str = "invalid flag or secret mapping (check names, versions and duplicates)";

pub struct Config {
    pub key_file: Option<OsString>,
    pub mappings: Vec<Mapping>,
    pub timeout: Duration,
    pub command: Vec<OsString>,
}

#[derive(Debug, PartialEq)]
pub struct Mapping {
    pub name: String,
    pub version: String,
}

impl Mapping {
    pub fn new(name: String, version: String) -> Result<Self, &'static str> {
        if !valid_name(&name) {
            return Err("invalid environment variable name");
        }
        if !valid_reference(&version) {
            return Err("invalid secret version reference");
        }
        Ok(Self { name, version })
    }
}

pub fn parse(args: Vec<OsString>) -> Result<Option<Config>, String> {
    let separator = args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len());
    let mut flags = args[..separator].iter();
    let mut key_file = None;
    let mut config_file = None;
    let mut timeout = None;
    let mut mappings = Vec::new();
    let mut seen = HashSet::new();
    while let Some(flag) = flags.next() {
        let flag = flag.to_str().ok_or(INVALID_FLAG)?;
        let flag = flag
            .strip_prefix("--")
            .or_else(|| flag.strip_prefix('-'))
            .ok_or(INVALID_FLAG)?;
        let (name, inline) = match flag.split_once('=') {
            Some((name, value)) => (name, Some(OsStr::new(value))),
            None => (flag, None),
        };
        if matches!(name, "h" | "help") && inline.is_none() {
            return Ok(None);
        }
        let arg = inline
            .or_else(|| flags.next().map(OsString::as_os_str))
            .ok_or(INVALID_FLAG)?;
        match name {
            "service-account-file"
                if key_file.is_none() && !arg.to_string_lossy().trim().is_empty() =>
            {
                key_file = Some(arg.to_os_string());
            }
            "config" if config_file.is_none() && !arg.is_empty() => config_file = Some(arg),
            "timeout" => timeout = Some(parse_timeout(arg.to_str().ok_or(INVALID_FLAG)?)?),
            "secret" => {
                let (name, version) = arg
                    .to_str()
                    .and_then(|text| text.split_once('='))
                    .ok_or(INVALID_FLAG)?;
                let mapping =
                    Mapping::new(name.into(), version.into()).map_err(|_| INVALID_FLAG)?;
                if !seen.insert(mapping.name.clone()) {
                    return Err(INVALID_FLAG.into());
                }
                mappings.push(mapping);
            }
            _ => return Err(INVALID_FLAG.into()),
        }
    }
    let command = args.get(separator + 1..).unwrap_or_default();
    if command.first().is_none_or(|arg| arg.is_empty()) {
        return Err("expected -- followed by a command".into());
    }

    if let Some(path) = config_file {
        let file = yaml_config::read(path)?;
        for (line, mapping) in file.mappings {
            if !seen.insert(mapping.name.clone()) {
                return Err(format!(
                    "config line {line}: duplicate environment variable"
                ));
            }
            mappings.push(mapping);
        }
        timeout = timeout.or(file.timeout);
    }
    let timeout = timeout.map_or(DEFAULT_TIMEOUT, |value| {
        Duration::from_nanos(value.max(0) as u64)
    });
    if mappings.is_empty() || timeout.is_zero() {
        return Err(
            "at least one secret (--secret or --config) and a positive timeout are required".into(),
        );
    }
    Ok(Some(Config {
        key_file,
        mappings,
        timeout,
        command: command.to_vec(),
    }))
}

pub fn parse_timeout(input: &str) -> Result<i64, &'static str> {
    let negative = input.starts_with('-');
    let input = input.strip_prefix(['+', '-']).unwrap_or(input);
    if input == "0" {
        return Ok(0);
    }

    let nanos = match go_duration_nanos(input) {
        Some(nanos) if negative => -i128::from(nanos),
        Some(nanos) => i128::from(nanos),
        // Keep the human-readable units accepted by earlier Rust releases.
        None if !negative => humantime::parse_duration(&input.replace(['µ', 'μ'], "u"))
            .map_err(|_| "invalid timeout")?
            .as_nanos() as i128,
        None => return Err("invalid timeout"),
    };
    i64::try_from(nanos).map_err(|_| "invalid timeout")
}

fn go_duration_nanos(mut input: &str) -> Option<u64> {
    if input.is_empty() {
        return None;
    }

    let mut total = 0u64;
    while !input.is_empty() {
        let (whole, rest) = leading_digits(input);
        let (fraction, rest) = rest.strip_prefix('.').map_or(("", rest), leading_digits);
        if whole.is_empty() && fraction.is_empty() {
            return None;
        }

        let unit_end = rest
            .find(|ch: char| ch == '.' || ch.is_ascii_digit())
            .unwrap_or(rest.len());
        let (unit, remaining) = rest.split_at(unit_end);
        let unit_nanos = match unit {
            "ns" => 1,
            "us" | "µs" | "μs" => 1_000,
            "ms" => 1_000_000,
            "s" => 1_000_000_000,
            "m" => 60_000_000_000,
            "h" => 3_600_000_000_000,
            _ => return None,
        };
        let whole_nanos = if whole.is_empty() {
            0
        } else {
            whole.parse::<u64>().ok()?.checked_mul(unit_nanos)?
        };
        total = total
            .checked_add(whole_nanos)?
            .checked_add(fractional_nanos(fraction, unit_nanos))?;
        input = remaining;
    }
    Some(total)
}

fn leading_digits(input: &str) -> (&str, &str) {
    input.split_at(input.bytes().take_while(u8::is_ascii_digit).count())
}

fn fractional_nanos(digits: &str, unit_nanos: u64) -> u64 {
    // Match Go's fractional conversion, including its prefix limit and
    // truncation to whole nanoseconds.
    let mut value = 0u64;
    let mut scale = 1.0;
    for digit in digits.bytes() {
        if value > i64::MAX as u64 / 10 {
            break;
        }
        let next = 10 * value + u64::from(digit - b'0');
        if next > (1 << 63) {
            break;
        }
        value = next;
        scale *= 10.0;
    }
    (value as f64 * (unit_nanos as f64 / scale)) as u64
}

fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn valid_reference(version: &str) -> bool {
    let parts: Vec<_> = version.split('/').collect();
    let ["projects", project, "secrets", secret, "versions", version] = parts.as_slice() else {
        return false;
    };
    !project.is_empty()
        && project
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".:-".contains(&b))
        && !secret.is_empty()
        && secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        && (*version == "latest"
            || (version
                .as_bytes()
                .first()
                .is_some_and(|b| (b'1'..=b'9').contains(b))
                && version.bytes().all(|b| b.is_ascii_digit())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(input: &[&str]) -> Vec<OsString> {
        input.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_flags_and_preserves_application_arguments() {
        let config = parse(args(&[
            "--timeout",
            "1m.5s",
            "--secret=TEST=projects/p/secrets/a/versions/latest",
            "--service-account-file",
            "/run/credential",
            "--",
            "app",
            "--",
            "--timeout",
            "unused",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(config.timeout, Duration::from_millis(60_500));
        assert_eq!(config.command, ["app", "--", "--timeout", "unused"]);
        assert_eq!(config.key_file, Some("/run/credential".into()));
        assert_eq!(config.mappings[0].name, "TEST");
    }

    #[test]
    fn accepts_go_durations_and_existing_rust_units() {
        assert_eq!(parse_timeout(".5s"), Ok(500_000_000));
        assert_eq!(parse_timeout("+1.m2µs3μs"), Ok(60_000_005_000));
        assert_eq!(parse_timeout("1s.5ns"), Ok(1_000_000_000));
        assert_eq!(parse_timeout("-.5s"), Ok(-500_000_000));
        assert_eq!(parse_timeout("-0"), Ok(0));
        assert_eq!(parse_timeout("2 seconds"), Ok(2_000_000_000));
        assert_eq!(parse_timeout("9223372036854775807ns"), Ok(i64::MAX));
        assert!(parse_timeout("9223372036854775808ns").is_err());
        assert!(parse_timeout(".s").is_err());
    }

    #[test]
    fn rejects_malformed_mappings_without_quoting_the_input() {
        let error = parse(args(&[
            "--secret",
            "SYNTHETIC_VALUE=DB_PASSWORD",
            "--",
            "app",
        ]))
        .err()
        .unwrap();
        assert_eq!(error, INVALID_FLAG);
        assert!(
            parse(args(&[
                "--secret",
                "A=projects/p/secrets/a/versions/01",
                "--",
                "app"
            ]))
            .is_err()
        );
    }
}
