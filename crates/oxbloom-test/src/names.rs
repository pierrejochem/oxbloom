//! Unique names and TOML strings for the test servers.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// A name part that is unique in this process and, with the clock and the process id, across
/// processes: the process id, the nanoseconds of the clock and a counter, in hex, separated by `_`.
pub(crate) fn unique_suffix() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{:x}_{:x}_{:x}", std::process::id(), nanos, count)
}

/// The text as a TOML basic string, with the quotes: `\` and `"` escaped.
pub(crate) fn toml_basic_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_basic_string_escapes_backslash_and_quote() {
        let url = "sqlite:file:a\\b\"c?mode=memory";
        let quoted = toml_basic_string(url);
        assert_eq!(quoted, "\"sqlite:file:a\\\\b\\\"c?mode=memory\"");
        let config = oxbloom_config::Config::from_str(&format!("url = {quoted}")).unwrap();
        assert_eq!(config.get::<String>("url").unwrap(), url);
    }

    #[test]
    fn the_unique_suffix_separates_its_parts_and_never_repeats() {
        let a = unique_suffix();
        let b = unique_suffix();
        assert_ne!(a, b);
        assert_eq!(a.matches('_').count(), 2);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit() || c == b'_'));
    }
}
