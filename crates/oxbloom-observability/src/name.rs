//! The rules for meter names, tag keys and tag values, and the `Tags` type.

use crate::MeterError;

/// The longest meter name, in characters.
pub(crate) const MAX_NAME_LEN: usize = 100;
/// The most tags one meter may have.
pub(crate) const MAX_TAGS: usize = 10;
/// The longest tag value, in bytes. A longer value is cut at a character boundary.
pub(crate) const MAX_VALUE_LEN: usize = 128;

/// Checks a meter name against `[a-z][a-z0-9]*(\.[a-z][a-z0-9]*)*` and the length limit.
pub(crate) fn validate_name(name: &str) -> Result<(), MeterError> {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(MeterError::InvalidName);
    }
    for segment in name.split('.') {
        let mut bytes = segment.bytes();
        match bytes.next() {
            Some(b'a'..=b'z') => {}
            _ => return Err(MeterError::InvalidName),
        }
        if !bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9')) {
            return Err(MeterError::InvalidName);
        }
    }
    Ok(())
}

/// Checks a tag key against `[a-z][a-z0-9_]*`.
pub(crate) fn validate_key(key: &str) -> Result<(), MeterError> {
    let mut bytes = key.bytes();
    match bytes.next() {
        Some(b'a'..=b'z') => {}
        _ => return Err(MeterError::InvalidTag),
    }
    if bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_')) {
        Ok(())
    } else {
        Err(MeterError::InvalidTag)
    }
}

/// Cuts a tag value to at most 128 bytes without splitting a character.
fn cut_value(value: &str) -> &str {
    &value[..value.floor_char_boundary(MAX_VALUE_LEN)]
}

/// The tags of a meter: pairs of a key and a value, kept sorted by key.
///
/// Building tags never fails. A value longer than 128 bytes is cut at a character boundary here;
/// the keys and the number of tags are checked when the tags are given to the registry.
///
/// ```
/// use oxbloom_observability::{MeterRegistry, Tags};
///
/// let registry = MeterRegistry::default();
/// let tags = Tags::of([("method", "GET"), ("uri", "/users/{id}")]);
/// registry.counter("http.calls", tags)?.increment();
/// # Ok::<(), oxbloom_observability::MeterError>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Tags {
    entries: Vec<(String, String)>,
}

impl Tags {
    /// Builds tags from pairs of a key and a value. The order of the pairs does not matter.
    ///
    /// ```
    /// use oxbloom_observability::Tags;
    ///
    /// let a = Tags::of([("b", "2"), ("a", "1")]);
    /// let b = Tags::of([("a", "1"), ("b", "2")]);
    /// assert_eq!(a, b);
    ///
    /// let long = "x".repeat(200);
    /// let cut = Tags::of([("name", long.as_str())]);
    /// assert_eq!(cut.iter().next().unwrap().1.len(), 128);
    /// ```
    pub fn of<const N: usize>(pairs: [(&str, &str); N]) -> Tags {
        let mut entries: Vec<(String, String)> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), cut_value(value).to_owned()))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Tags { entries }
    }

    /// Returns tags with no entries, for a meter without tags.
    ///
    /// ```
    /// use oxbloom_observability::Tags;
    ///
    /// assert!(Tags::none().is_empty());
    /// ```
    pub fn none() -> Tags {
        Tags::default()
    }

    /// Iterates over the pairs of a key and a value, sorted by key.
    ///
    /// ```
    /// use oxbloom_observability::Tags;
    ///
    /// let tags = Tags::of([("uri", "/"), ("method", "GET")]);
    /// let keys: Vec<&str> = tags.iter().map(|(key, _)| key).collect();
    /// assert_eq!(keys, ["method", "uri"]);
    /// ```
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// Returns the number of tags.
    ///
    /// ```
    /// use oxbloom_observability::Tags;
    ///
    /// assert_eq!(Tags::of([("method", "GET")]).len(), 1);
    /// ```
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns whether there are no tags.
    ///
    /// ```
    /// use oxbloom_observability::Tags;
    ///
    /// assert!(!Tags::of([("method", "GET")]).is_empty());
    /// ```
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Checks the keys and the number of tags. The keys are sorted, so a key given twice sits
    /// next to itself.
    pub(crate) fn validate(&self) -> Result<(), MeterError> {
        if self.entries.len() > MAX_TAGS {
            return Err(MeterError::TooManyTags);
        }
        for (key, _) in &self.entries {
            validate_key(key)?;
        }
        if self.entries.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(MeterError::InvalidTag);
        }
        Ok(())
    }

    /// Splits the tags into their keys and their values, both in key order.
    pub(crate) fn split(self) -> (Vec<String>, Vec<String>) {
        self.entries.into_iter().unzip()
    }
}
