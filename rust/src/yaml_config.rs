use crate::cli::{Mapping, parse_timeout};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::str::Chars;
use std::time::Duration;
use yaml_rust2::Yaml;
use yaml_rust2::parser::{Event, Parser, Tag};
use yaml_rust2::scanner::TScalarStyle;

const MAX_CONFIG_SIZE: u64 = 1 << 20;
const YAML_TAG_PREFIX: &str = "tag:yaml.org,2002:";

pub struct FileConfig {
    pub mappings: Vec<(usize, Mapping)>,
    pub timeout: Option<Duration>,
}

pub fn read(path: &OsStr) -> Result<FileConfig, String> {
    let file = File::open(path).map_err(|_| "cannot read config file")?;
    let mut data = Vec::new();
    file.take(MAX_CONFIG_SIZE + 1)
        .read_to_end(&mut data)
        .map_err(|_| "cannot read config file")?;
    if data.len() as u64 > MAX_CONFIG_SIZE {
        return Err("config file is larger than 1 MiB".into());
    }
    let text = std::str::from_utf8(&data).map_err(|_| "config file must be UTF-8")?;
    parse(text.trim_start_matches('\u{feff}'))
}

fn parse(text: &str) -> Result<FileConfig, String> {
    let mut parser = Parser::new_from_str(text);
    expect(&mut parser, Event::StreamStart, "invalid config YAML")?;
    expect(&mut parser, Event::DocumentStart, "config file is empty")?;
    expect_mapping(&mut parser, "config document must contain a mapping")?;

    let mut mappings = None;
    let mut timeout = None;
    let mut fields = HashSet::new();
    loop {
        let (key, line) = next(&mut parser)?;
        if key == Event::MappingEnd {
            break;
        }
        let key = read_string(key).ok_or_else(|| diagnostic(line, "expected a field name"))?;
        if !fields.insert(key.clone()) {
            return Err(diagnostic(line, "duplicate config field"));
        }
        match key.as_str() {
            "timeout" => {
                let (event, line) = next(&mut parser)?;
                timeout = if is_null(&event) {
                    None
                } else {
                    let text =
                        read_string(event).ok_or_else(|| diagnostic(line, "invalid timeout"))?;
                    Some(parse_timeout(&text).map_err(|message| diagnostic(line, message))?)
                };
            }
            "secrets" => mappings = Some(read_mappings(&mut parser)?),
            _ => return Err(diagnostic(line, "unknown config field")),
        }
    }
    expect(&mut parser, Event::DocumentEnd, "invalid config YAML")?;
    expect(
        &mut parser,
        Event::StreamEnd,
        "config file must contain exactly one YAML document",
    )?;
    let mappings = mappings.ok_or("config file must contain a secrets mapping")?;
    Ok(FileConfig { mappings, timeout })
}

fn read_mappings(parser: &mut Parser<Chars<'_>>) -> Result<Vec<(usize, Mapping)>, String> {
    expect_mapping(
        parser,
        "secrets must map variable names to version references",
    )?;
    let mut mappings = Vec::new();
    loop {
        let (key, line) = next(parser)?;
        if key == Event::MappingEnd {
            return Ok(mappings);
        }
        let Event::Scalar(name, _, _, _) = key else {
            return Err(diagnostic(line, "expected a variable name"));
        };
        let (value, _) = next(parser)?;
        let version =
            read_string(value).ok_or_else(|| diagnostic(line, "expected a string reference"))?;
        let mapping = Mapping::new(name, version).map_err(|message| diagnostic(line, message))?;
        mappings.push((line, mapping));
    }
}

fn expect_mapping(parser: &mut Parser<Chars<'_>>, message: &str) -> Result<(), String> {
    let (event, line) = next(parser)?;
    if matches!(event, Event::MappingStart(_, None))
        || matches!(event, Event::MappingStart(_, Some(ref tag)) if has_tag(tag, "map"))
    {
        return Ok(());
    }
    Err(diagnostic(line, message))
}

fn expect(parser: &mut Parser<Chars<'_>>, event: Event, message: &str) -> Result<(), String> {
    let (actual, line) = next(parser)?;
    if event == actual {
        return Ok(());
    }
    Err(diagnostic(line, message))
}

fn next(parser: &mut Parser<Chars<'_>>) -> Result<(Event, usize), String> {
    let (event, mark) = parser
        .next_token()
        .map_err(|error| diagnostic(error.marker().line(), "invalid config YAML"))?;
    let unsupported = match &event {
        Event::Alias(_) => true,
        Event::MappingStart(anchor, tag) | Event::SequenceStart(anchor, tag) => {
            *anchor != 0 || tag.as_ref().is_some_and(|tag| has_tag(tag, "merge"))
        }
        Event::Scalar(value, style, anchor, tag) => {
            *anchor != 0
                || tag.as_ref().is_some_and(|tag| has_tag(tag, "merge"))
                || (*style == TScalarStyle::Plain && tag.is_none() && value == "<<")
        }
        _ => false,
    };
    if unsupported {
        return Err(diagnostic(
            mark.line(),
            "YAML anchors, aliases and merge keys are unsupported",
        ));
    }
    Ok((event, mark.line()))
}

fn has_tag(tag: &Tag, kind: &str) -> bool {
    matches!(tag.handle.as_str(), YAML_TAG_PREFIX | "!!") && tag.suffix == kind
}

fn read_string(event: Event) -> Option<String> {
    let Event::Scalar(value, style, _, tag) = event else {
        return None;
    };
    match tag {
        Some(tag) if has_tag(&tag, "str") => Some(value),
        None if style != TScalarStyle::Plain
            || matches!(Yaml::from_str(&value), Yaml::String(_)) =>
        {
            Some(value)
        }
        _ => None,
    }
}

fn is_null(event: &Event) -> bool {
    let Event::Scalar(value, TScalarStyle::Plain, _, tag) = event else {
        return false;
    };
    tag.as_ref().is_some_and(|tag| has_tag(tag, "null"))
        || (tag.is_none() && (value.is_empty() || matches!(Yaml::from_str(value), Yaml::Null)))
}

fn diagnostic(line: usize, message: &str) -> String {
    format!("config line {line}: {message}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_mappings_in_order() {
        let cfg = parse("timeout: 45s\nsecrets:\n  B: 'projects/p/secrets/b/versions/2'\n  A: projects/p/secrets/a/versions/latest\n").unwrap();
        assert_eq!(cfg.timeout, Some(Duration::from_secs(45)));
        assert_eq!(cfg.mappings[0].1.name, "B");
        assert_eq!(cfg.mappings[1].1.name, "A");
    }

    #[test]
    fn rejects_unsupported_or_invalid_yaml() {
        for yaml in [
            "<<: {secrets: {A: projects/p/secrets/a/versions/1}}\nsecrets: {}",
            "timeout: &x 30s\nsecrets: {}",
            "secrets: {}\n---\nsecrets: {}",
            "secrets: {}\nsecrets: {}",
            "secrets: {A: 30}",
        ] {
            assert!(parse(yaml).is_err());
        }
    }

    #[test]
    fn diagnostics_include_line_but_redact_malformed_keys() {
        let error = parse("secrets:\n  SyntheticPrivateValue: PASSWORD\n")
            .err()
            .unwrap();
        assert_eq!(error, "config line 2: invalid secret version reference");
    }
}
