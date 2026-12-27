use crate::cli::{Mapping, parse_timeout};
use std::borrow::Cow;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::str::Chars;
use yaml_rust2::Yaml;
use yaml_rust2::parser::{Event, Parser, Tag};
use yaml_rust2::scanner::TScalarStyle;

const MAX_CONFIG_SIZE: u64 = 1 << 20;
const YAML_TAG_PREFIX: &str = "tag:yaml.org,2002:";

pub struct FileConfig {
    pub mappings: Vec<(usize, Mapping)>,
    pub timeout: Option<i64>,
}

pub fn read(path: &OsStr) -> Result<FileConfig, String> {
    let file = File::open(path).map_err(|_| "cannot read config file")?;
    read_config(file)
}

fn read_config(reader: impl Read) -> Result<FileConfig, String> {
    let mut data = Vec::new();
    reader
        .take(MAX_CONFIG_SIZE + 1)
        .read_to_end(&mut data)
        .map_err(|_| "cannot read config file")?;
    if data.len() as u64 > MAX_CONFIG_SIZE {
        return Err("config file is larger than 1 MiB".into());
    }
    let text = decode_config(&data)?;
    if text.contains('\0') {
        return Err("config file contains a NUL byte".into());
    }
    parse(text.trim_start_matches('\u{feff}'))
}

fn decode_config(data: &[u8]) -> Result<Cow<'_, str>, &'static str> {
    let (bytes, decode_unit): (&[u8], fn([u8; 2]) -> u16) =
        if let Some(bytes) = data.strip_prefix(&[0xff, 0xfe]) {
            (bytes, u16::from_le_bytes)
        } else if let Some(bytes) = data.strip_prefix(&[0xfe, 0xff]) {
            (bytes, u16::from_be_bytes)
        } else {
            return std::str::from_utf8(data)
                .map(Cow::Borrowed)
                .map_err(|_| "config file must be UTF-8 or BOM-marked UTF-16");
        };

    let (units, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err("invalid UTF-16 config file");
    }
    char::decode_utf16(units.iter().copied().map(decode_unit))
        .collect::<Result<String, _>>()
        .map(Cow::Owned)
        .map_err(|_| "invalid UTF-16 config file")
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
        || (tag.is_none() && matches!(value.as_str(), "" | "~" | "null" | "Null" | "NULL"))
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
        assert_eq!(cfg.timeout, Some(45_000_000_000));
        assert_eq!(cfg.mappings[0].1.name, "B");
        assert_eq!(cfg.mappings[1].1.name, "A");
    }

    #[test]
    fn accepts_utf16_yaml_with_either_byte_order() {
        let yaml = "timeout: .5s\n# café 🎉\nsecrets:\n  A: projects/p/secrets/a/versions/1\n";
        for (bom, encode_unit) in [
            ([0xff, 0xfe], u16::to_le_bytes as fn(u16) -> [u8; 2]),
            ([0xfe, 0xff], u16::to_be_bytes as fn(u16) -> [u8; 2]),
        ] {
            let bytes: Vec<_> = bom
                .into_iter()
                .chain(yaml.encode_utf16().flat_map(encode_unit))
                .collect();
            let cfg = read_config(bytes.as_slice()).unwrap();
            assert_eq!(cfg.timeout, Some(500_000_000));
            assert_eq!(cfg.mappings[0].1.name, "A");
        }
    }

    #[test]
    fn rejects_malformed_or_oversized_utf16_yaml() {
        for bytes in [&[0xff, 0xfe, 0x41][..], &[0xfe, 0xff, 0xd8, 0x00]] {
            assert_eq!(
                read_config(bytes).err().unwrap(),
                "invalid UTF-16 config file"
            );
        }
        let too_large = [0xff, 0xfe]
            .as_slice()
            .chain(std::io::repeat(0).take(MAX_CONFIG_SIZE));
        assert_eq!(
            read_config(too_large).err().unwrap(),
            "config file is larger than 1 MiB"
        );
    }

    #[test]
    fn rejects_nul_in_either_encoding_before_parsing() {
        let yaml = "secrets: {A: projects/p/secrets/a/versions/1}\n\0---\nsecrets: {}\n";
        let utf16: Vec<_> = [0xff, 0xfe]
            .into_iter()
            .chain(yaml.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        for bytes in [yaml.as_bytes(), utf16.as_slice()] {
            assert_eq!(
                read_config(bytes).err().unwrap(),
                "config file contains a NUL byte"
            );
        }
    }

    #[test]
    fn treats_only_plain_yaml_null_spellings_as_omitted() {
        for spelling in ["", "~", "null", "Null", "NULL"] {
            let cfg = parse(&format!("timeout: {spelling}\nsecrets: {{}}\n")).unwrap();
            assert_eq!(cfg.timeout, None);
        }
        for spelling in ["'null'", "\"Null\"", "!!str NULL"] {
            assert!(parse(&format!("timeout: {spelling}\nsecrets: {{}}\n")).is_err());
        }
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
