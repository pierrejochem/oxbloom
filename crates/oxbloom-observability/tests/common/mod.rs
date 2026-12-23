//! A small parser for the Prometheus text format 0.0.4, shared by the integration tests.

#![allow(dead_code)]

/// One sample line: the metric name, its labels in the order written, and the value.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub name: String,
    pub labels: Vec<(String, String)>,
    pub value: f64,
}

impl Sample {
    /// The value of the label with the given key, if present.
    pub fn label(&self, key: &str) -> Option<&str> {
        self.labels
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// Parses an exposition. Every line must be a `# HELP`, a `# TYPE` or a sample line; anything else
/// panics, and so does a family that has its HELP or TYPE line twice.
pub fn parse_exposition(text: &str) -> Vec<Sample> {
    let mut samples = Vec::new();
    let mut helps = std::collections::HashSet::new();
    let mut types = std::collections::HashSet::new();
    assert!(
        text.is_empty() || text.ends_with('\n'),
        "missing final line feed"
    );
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# HELP ") {
            let name = rest.split(' ').next().unwrap();
            assert!(valid_metric_name(name), "bad HELP name in {line:?}");
            assert!(helps.insert(name.to_owned()), "HELP twice for {name}");
            let doc = rest[name.len()..].strip_prefix(' ').unwrap_or("");
            check_help_escapes(doc);
        } else if let Some(rest) = line.strip_prefix("# TYPE ") {
            let (name, kind) = rest.split_once(' ').expect("TYPE needs a kind");
            assert!(valid_metric_name(name), "bad TYPE name in {line:?}");
            assert!(
                ["counter", "gauge", "histogram"].contains(&kind),
                "bad kind in {line:?}"
            );
            assert!(types.insert(name.to_owned()), "TYPE twice for {name}");
        } else {
            assert!(!line.starts_with('#'), "unknown comment line {line:?}");
            samples.push(parse_sample(line));
        }
    }
    samples
}

fn valid_metric_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == ':')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
}

fn check_help_escapes(doc: &str) {
    let mut chars = doc.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            assert!(
                matches!(chars.next(), Some('\\' | 'n')),
                "bad escape in HELP"
            );
        }
    }
}

fn parse_sample(line: &str) -> Sample {
    let name_end = line
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':'))
        .unwrap_or(line.len());
    let name = &line[..name_end];
    assert!(valid_metric_name(name), "bad sample name in {line:?}");
    let mut rest = &line[name_end..];
    let mut labels = Vec::new();
    if let Some(after) = rest.strip_prefix('{') {
        rest = after;
        loop {
            if let Some(after) = rest.strip_prefix('}') {
                rest = after;
                break;
            }
            let eq = rest.find('=').unwrap_or_else(|| panic!("no = in {line:?}"));
            let key = &rest[..eq];
            assert!(
                !key.is_empty()
                    && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    && !key.starts_with(|c: char| c.is_ascii_digit()),
                "bad label key in {line:?}"
            );
            rest = rest[eq + 1..]
                .strip_prefix('"')
                .unwrap_or_else(|| panic!("label value not quoted in {line:?}"));
            let mut value = String::new();
            let mut chars = rest.char_indices();
            let end = loop {
                let (i, c) = chars
                    .next()
                    .unwrap_or_else(|| panic!("unterminated label value in {line:?}"));
                match c {
                    '"' => break i,
                    '\\' => match chars.next() {
                        Some((_, '\\')) => value.push('\\'),
                        Some((_, '"')) => value.push('"'),
                        Some((_, 'n')) => value.push('\n'),
                        other => panic!("bad escape {other:?} in {line:?}"),
                    },
                    other => value.push(other),
                }
            };
            labels.push((key.to_owned(), value));
            rest = &rest[end + 1..];
            if let Some(after) = rest.strip_prefix(',') {
                rest = after;
            } else {
                assert!(rest.starts_with('}'), "junk after label in {line:?}");
            }
        }
    }
    let value = rest
        .strip_prefix(' ')
        .unwrap_or_else(|| panic!("no space before the value in {line:?}"));
    assert!(!value.contains(' '), "junk after the value in {line:?}");
    let value = match value {
        "+Inf" => f64::INFINITY,
        "-Inf" => f64::NEG_INFINITY,
        "NaN" => f64::NAN,
        other => other
            .parse::<f64>()
            .unwrap_or_else(|_| panic!("bad value in {line:?}")),
    };
    Sample {
        name: name.to_owned(),
        labels,
        value,
    }
}
