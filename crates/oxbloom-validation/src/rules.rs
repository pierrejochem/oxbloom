//! [`HasLength`] and the rule functions the derive calls through `__private`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Display;
use std::sync::{Arc, LazyLock};

use regex::{Regex, RegexBuilder};

use crate::error::CustomError;
use crate::validator::Validator;
use crate::{PATTERN_MAX_INPUT, REGEX_SIZE_LIMIT, email};

/// A value the `length` rule can count: characters of a string or elements of a collection.
///
/// `length_up_to(limit)` returns `min(length, limit)` and does at most `limit` steps, so a long
/// string costs at most `max + 1` steps. `str` and `String` count Unicode scalar values
/// (`chars`), not bytes and not grapheme clusters. A reference, `Box`, `Arc` or `Cow` counts
/// what it holds, so `&'static str`, `Box<str>`, `Arc<str>` and `Cow<'_, str>` work too. The units
/// name what is counted in the messages.
///
/// # Examples
///
/// ```
/// use oxbloom_validation::HasLength;
///
/// assert_eq!("héllo".length_up_to(10), 5);
/// assert_eq!("héllo".length_up_to(3), 3);
/// assert_eq!(vec![1, 2, 3].length_up_to(10), 3);
/// assert_eq!(<String as HasLength>::UNIT_MANY, "characters");
/// assert_eq!(<Vec<u8> as HasLength>::UNIT_ONE, "element");
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no length for the `length` rule",
    label = "`length` needs a string or a collection",
    note = "`length` works on `str`, `String`, slices, `Vec`, `VecDeque`, sets and maps, also behind `&`, `Box`, `Arc` or `Cow`; use `range` for numbers"
)]
pub trait HasLength {
    /// The unit after the number 1, such as "character".
    const UNIT_ONE: &'static str;
    /// The unit after any other number, such as "characters".
    const UNIT_MANY: &'static str;

    /// Returns `min(length, limit)`, doing at most `limit` steps.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::HasLength;
    ///
    /// assert_eq!("e\u{301}".length_up_to(5), 2); // a letter and a combining mark
    /// ```
    fn length_up_to(&self, limit: usize) -> usize;
}

impl HasLength for str {
    const UNIT_ONE: &'static str = "character";
    const UNIT_MANY: &'static str = "characters";
    fn length_up_to(&self, limit: usize) -> usize {
        self.chars().take(limit).count()
    }
}

impl HasLength for String {
    const UNIT_ONE: &'static str = "character";
    const UNIT_MANY: &'static str = "characters";
    fn length_up_to(&self, limit: usize) -> usize {
        self.as_str().length_up_to(limit)
    }
}

/// A reference counts what it points to, as in a `&'static str` field.
///
/// # Examples
///
/// ```
/// use oxbloom_validation::HasLength;
///
/// let text: &&str = &"héllo";
/// assert_eq!(text.length_up_to(10), 5);
/// assert_eq!(<&str as HasLength>::UNIT_MANY, "characters");
/// ```
impl<T: HasLength + ?Sized> HasLength for &T {
    const UNIT_ONE: &'static str = T::UNIT_ONE;
    const UNIT_MANY: &'static str = T::UNIT_MANY;
    fn length_up_to(&self, limit: usize) -> usize {
        (**self).length_up_to(limit)
    }
}

/// A box counts what it holds, as in a `Box<str>` or `Box<[T]>` field.
///
/// # Examples
///
/// ```
/// use oxbloom_validation::HasLength;
///
/// let text: Box<str> = "héllo".into();
/// assert_eq!(text.length_up_to(3), 3);
/// let items: Box<[u8]> = Box::new([1, 2]);
/// assert_eq!(items.length_up_to(10), 2);
/// ```
impl<T: HasLength + ?Sized> HasLength for Box<T> {
    const UNIT_ONE: &'static str = T::UNIT_ONE;
    const UNIT_MANY: &'static str = T::UNIT_MANY;
    fn length_up_to(&self, limit: usize) -> usize {
        (**self).length_up_to(limit)
    }
}

/// An `Arc` counts what it shares, as in an `Arc<str>` field.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use oxbloom_validation::HasLength;
///
/// let text: Arc<str> = Arc::from("🙂🙂");
/// assert_eq!(text.length_up_to(10), 2);
/// ```
impl<T: HasLength + ?Sized> HasLength for Arc<T> {
    const UNIT_ONE: &'static str = T::UNIT_ONE;
    const UNIT_MANY: &'static str = T::UNIT_MANY;
    fn length_up_to(&self, limit: usize) -> usize {
        (**self).length_up_to(limit)
    }
}

/// A `Cow` counts what it borrows or owns, as in a `Cow<'_, str>` field.
///
/// # Examples
///
/// ```
/// use std::borrow::Cow;
/// use oxbloom_validation::HasLength;
///
/// let borrowed: Cow<'_, str> = Cow::Borrowed("héllo");
/// let owned: Cow<'_, str> = Cow::Owned(String::from("héllo"));
/// assert_eq!(borrowed.length_up_to(10), 5);
/// assert_eq!(owned.length_up_to(2), 2);
/// assert_eq!(<Cow<'_, [u8]> as HasLength>::UNIT_ONE, "element");
/// ```
impl<B: HasLength + ToOwned + ?Sized> HasLength for Cow<'_, B> {
    const UNIT_ONE: &'static str = B::UNIT_ONE;
    const UNIT_MANY: &'static str = B::UNIT_MANY;
    fn length_up_to(&self, limit: usize) -> usize {
        (**self).length_up_to(limit)
    }
}

/// Implements `HasLength` for a collection with a constant-time `len`.
macro_rules! collection_length {
    ($([$($generics:tt)*] $ty:ty),* $(,)?) => {
        $(
            impl<$($generics)*> HasLength for $ty {
                const UNIT_ONE: &'static str = "element";
                const UNIT_MANY: &'static str = "elements";
                fn length_up_to(&self, limit: usize) -> usize {
                    self.len().min(limit)
                }
            }
        )*
    };
}

collection_length!(
    [T] [T],
    [T] Vec<T>,
    [T] VecDeque<T>,
    [T] BTreeSet<T>,
    [T, S] HashSet<T, S>,
    [K, V] BTreeMap<K, V>,
    [K, V, S] HashMap<K, V, S>,
);

/// The unit for `n`: singular for 1.
fn unit<T: HasLength + ?Sized>(n: usize) -> &'static str {
    if n == 1 { T::UNIT_ONE } else { T::UNIT_MANY }
}

/// The message of a failed `length` rule.
fn length_message<T: HasLength + ?Sized>(min: Option<usize>, max: Option<usize>) -> String {
    match (min, max) {
        (Some(min), Some(max)) if min == max => {
            format!("must have exactly {min} {}", unit::<T>(min))
        }
        (Some(min), Some(max)) => {
            format!(
                "must have at least {min} and at most {max} {}",
                unit::<T>(max)
            )
        }
        (Some(min), None) => format!("must have at least {min} {}", unit::<T>(min)),
        (None, Some(max)) => format!("must have at most {max} {}", unit::<T>(max)),
        (None, None) => String::from("has an invalid length"),
    }
}

/// The message of a failed `range` rule.
fn range_message<T: Display>(min: Option<&T>, max: Option<&T>) -> String {
    match (min, max) {
        (Some(min), Some(max)) => format!("must be between {min} and {max}"),
        (Some(min), None) => format!("must be at least {min}"),
        (None, Some(max)) => format!("must be at most {max}"),
        (None, None) => String::from("is out of range"),
    }
}

/// The `length` rule: fails with code `length` when the count is below `min` or above `max`.
///
/// It counts up to `max + 1` when `max` is set, else up to `min`.
///
/// # Examples
///
/// ```
/// use oxbloom_validation::{Validate, Validator, __private};
///
/// struct Title(String);
///
/// impl Validate for Title {
///     fn validate_into(&self, v: &mut Validator<'_>) {
///         v.field("title", |v| __private::length(v, self.0.as_str(), Some(1), Some(200)));
///     }
/// }
///
/// let errors = Title(String::new()).validate().unwrap_err();
/// let error = &errors.errors()[0];
/// assert_eq!(error.code(), "length");
/// assert_eq!(error.message(), "must have at least 1 and at most 200 characters");
/// ```
pub fn length<T: HasLength + ?Sized>(
    v: &mut Validator<'_>,
    value: &T,
    min: Option<usize>,
    max: Option<usize>,
) {
    if v.stopped() {
        return;
    }
    let limit = match max {
        Some(max) => max.saturating_add(1),
        None => min.unwrap_or(0),
    };
    let n = value.length_up_to(limit);
    let too_short = min.is_some_and(|min| n < min);
    let too_long = max.is_some_and(|max| n > max);
    if too_short || too_long {
        v.push("length", Cow::Owned(length_message::<T>(min, max)));
    }
}

/// The `range` rule: passes only when `value >= min` and `value <= max` for each given bound, so
/// NaN fails; fails with code `range`.
///
/// # Examples
///
/// ```
/// use oxbloom_validation::{Validate, Validator, __private};
///
/// struct Quantity(u32);
///
/// impl Validate for Quantity {
///     fn validate_into(&self, v: &mut Validator<'_>) {
///         v.field("quantity", |v| __private::range(v, &self.0, Some(&1), Some(&10)));
///     }
/// }
///
/// assert_eq!(Quantity(3).validate(), Ok(()));
/// let errors = Quantity(11).validate().unwrap_err();
/// let error = &errors.errors()[0];
/// assert_eq!(error.code(), "range");
/// assert_eq!(error.message(), "must be between 1 and 10");
/// ```
pub fn range<T: PartialOrd + Display>(
    v: &mut Validator<'_>,
    value: &T,
    min: Option<&T>,
    max: Option<&T>,
) {
    if v.stopped() {
        return;
    }
    let above_min = min.is_none_or(|min| value >= min);
    let below_max = max.is_none_or(|max| value <= max);
    if !(above_min && below_max) {
        v.push("range", Cow::Owned(range_message(min, max)));
    }
}

/// A pattern built once, on first use; `None` when it failed to build.
pub type Pattern = LazyLock<Option<Regex>>;

/// The `pattern` rule: fails with code `pattern` unless `re` matches `value`.
///
/// An input over [`PATTERN_MAX_INPUT`] bytes, or a pattern that failed to build, fails without
/// running the regex. The derive anchors the pattern as `^(?:..)$`.
///
/// # Examples
///
/// ```
/// use oxbloom_validation::{Validate, Validator, __private};
///
/// static SKU: __private::Pattern = __private::Pattern::new(|| {
///     __private::build_pattern("^(?:[A-Z]{3}-[0-9]{4})$", "Item", "sku")
/// });
///
/// struct Item(String);
///
/// impl Validate for Item {
///     fn validate_into(&self, v: &mut Validator<'_>) {
///         v.field("sku", |v| __private::pattern(v, &self.0, &SKU));
///     }
/// }
///
/// assert_eq!(Item("ABC-1234".to_owned()).validate(), Ok(()));
/// let errors = Item("abc".to_owned()).validate().unwrap_err();
/// let error = &errors.errors()[0];
/// assert_eq!(error.code(), "pattern");
/// assert_eq!(error.message(), "has an invalid format");
/// ```
pub fn pattern(v: &mut Validator<'_>, value: &str, re: &Pattern) {
    if v.stopped() {
        return;
    }
    let matches = value.len() <= PATTERN_MAX_INPUT
        && LazyLock::force(re)
            .as_ref()
            .is_some_and(|re| re.is_match(value));
    if !matches {
        v.push("pattern", Cow::Borrowed("has an invalid format"));
    }
}

/// Builds the regex of a `pattern` rule with [`REGEX_SIZE_LIMIT`] for both the compiled program
/// and the lazy DFA.
///
/// On failure it logs one `error` event at target `oxbloom::validation` with the fields
/// `type_name`, `field` and `reason` (`size limit` or `build`), never the regex error text, and
/// returns `None`, so the field fails closed.
///
/// # Examples
///
/// ```
/// use oxbloom_validation::__private;
///
/// assert!(__private::build_pattern("^(?:[a-z]+)$", "User", "name").is_some());
/// assert!(__private::build_pattern(r"^(?:\w{1000}){20}$", "User", "name").is_none());
/// ```
pub fn build_pattern(
    source: &'static str,
    type_name: &'static str,
    field: &'static str,
) -> Option<Regex> {
    match RegexBuilder::new(source)
        .size_limit(REGEX_SIZE_LIMIT)
        .dfa_size_limit(REGEX_SIZE_LIMIT)
        .build()
    {
        Ok(re) => Some(re),
        Err(error) => {
            let reason = match error {
                regex::Error::CompiledTooBig(_) => "size limit",
                _ => "build",
            };
            tracing::error!(
                target: "oxbloom::validation",
                type_name,
                field,
                reason,
                "validation pattern failed to build; the field fails closed"
            );
            None
        }
    }
}

/// The `email` rule: fails with code `email` unless `value` passes the documented simple check.
///
/// The check wants exactly one `@`; a local part of 1 to 64 bytes of ASCII letters, digits and
/// ``!#$%&'*+/=?^_`{|}~-`` with single dots not at either end; a domain of 1 to 253 bytes with at
/// least two labels of 1 to 63 ASCII letters, digits or inner hyphens; and 254 bytes at most.
///
/// # Examples
///
/// ```
/// use oxbloom_validation::{Validate, Validator, __private};
///
/// struct Contact(String);
///
/// impl Validate for Contact {
///     fn validate_into(&self, v: &mut Validator<'_>) {
///         v.field("email", |v| __private::email(v, &self.0));
///     }
/// }
///
/// assert_eq!(Contact("ada@example.com".to_owned()).validate(), Ok(()));
/// let errors = Contact("ada".to_owned()).validate().unwrap_err();
/// let error = &errors.errors()[0];
/// assert_eq!(error.code(), "email");
/// assert_eq!(error.message(), "must be a valid email address");
/// ```
pub fn email(v: &mut Validator<'_>, value: &str) {
    if v.stopped() {
        return;
    }
    if !email::is_valid(value) {
        v.push("email", Cow::Borrowed("must be a valid email address"));
    }
}

/// The `required` rule: records the code `required`; the derive calls it for a `None`.
///
/// # Examples
///
/// ```
/// use oxbloom_validation::{Validate, Validator, __private};
///
/// struct Body(Option<String>);
///
/// impl Validate for Body {
///     fn validate_into(&self, v: &mut Validator<'_>) {
///         if self.0.is_none() {
///             v.field("name", |v| __private::required(v));
///         }
///     }
/// }
///
/// let errors = Body(None).validate().unwrap_err();
/// let error = &errors.errors()[0];
/// assert_eq!(error.code(), "required");
/// assert_eq!(error.message(), "must not be missing");
/// ```
pub fn required(v: &mut Validator<'_>) {
    if v.stopped() {
        return;
    }
    v.push("required", Cow::Borrowed("must not be missing"));
}

/// The `custom` rule: calls `check` and records its error. `check` is not called once the result
/// is truncated.
///
/// # Examples
///
/// ```
/// use oxbloom_validation::{CustomError, Validate, Validator, __private};
///
/// fn not_blank(value: &str) -> Result<(), CustomError> {
///     if value.trim().is_empty() {
///         return Err(CustomError::with_code("blank", "must not be blank"));
///     }
///     Ok(())
/// }
///
/// struct Title(String);
///
/// impl Validate for Title {
///     fn validate_into(&self, v: &mut Validator<'_>) {
///         v.field("title", |v| __private::custom(v, || not_blank(&self.0)));
///     }
/// }
///
/// assert_eq!(Title(" ".to_owned()).validate().unwrap_err().errors()[0].code(), "blank");
/// ```
pub fn custom(v: &mut Validator<'_>, check: impl FnOnce() -> Result<(), CustomError>) {
    if v.stopped() {
        return;
    }
    if let Err(error) = check() {
        v.error(error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Limits, Validate, ValidationErrors};

    /// Runs `f` as the body of a `Validate` impl.
    fn run(f: impl Fn(&mut Validator<'_>)) -> Result<(), ValidationErrors> {
        struct Body<F>(F);
        impl<F: Fn(&mut Validator<'_>)> Validate for Body<F> {
            fn validate_into(&self, v: &mut Validator<'_>) {
                (self.0)(v);
            }
        }
        Body(f).validate()
    }

    /// The single error of `f`, as code and message.
    fn single(f: impl Fn(&mut Validator<'_>)) -> (&'static str, String) {
        let errors = run(f).expect_err("the rule fails");
        assert_eq!(errors.len(), 1);
        let error = &errors.errors()[0];
        (error.code(), error.message().to_owned())
    }

    fn length_message_of<T: HasLength + ?Sized>(
        value: &T,
        min: Option<usize>,
        max: Option<usize>,
    ) -> String {
        let (code, message) = single(|v| length(v, value, min, max));
        assert_eq!(code, "length");
        message
    }

    #[test]
    fn length_messages_use_the_bounds_and_the_unit() {
        assert_eq!(
            length_message_of("", Some(1), Some(200)),
            "must have at least 1 and at most 200 characters"
        );
        assert_eq!(
            length_message_of("abc", Some(0), Some(1)),
            "must have at least 0 and at most 1 character"
        );
        assert_eq!(
            length_message_of("", Some(3), None),
            "must have at least 3 characters"
        );
        assert_eq!(
            length_message_of("", Some(1), None),
            "must have at least 1 character"
        );
        assert_eq!(
            length_message_of("abc", None, Some(2)),
            "must have at most 2 characters"
        );
        assert_eq!(
            length_message_of(&[1, 2][..], None, Some(1)),
            "must have at most 1 element"
        );
        assert_eq!(
            length_message_of(&vec![1], Some(2), Some(2)),
            "must have exactly 2 elements"
        );
        assert_eq!(
            length_message_of("", Some(1), Some(1)),
            "must have exactly 1 character"
        );
        assert_eq!(
            length_message_of(&BTreeSet::from([1, 2, 3]), Some(5), Some(9)),
            "must have at least 5 and at most 9 elements"
        );
        assert_eq!(run(|v| length(v, "abc", Some(1), Some(3))), Ok(()));
        assert_eq!(run(|v| length(v, "abc", Some(3), Some(3))), Ok(()));
        assert_eq!(run(|v| length(v, "", None, Some(0))), Ok(()));
    }

    #[test]
    fn str_length_counts_chars_not_bytes() {
        assert_eq!("é".length_up_to(10), 1);
        assert_eq!("e\u{301}".length_up_to(10), 2);
        assert_eq!("🙂".length_up_to(10), 1);
        assert_eq!(String::from("🙂🙂").length_up_to(10), 2);
        assert_eq!("abcdef".length_up_to(4), 4);
        assert_eq!(run(|v| length(v, "🙂", Some(1), Some(1))), Ok(()));
    }

    #[test]
    fn wrappers_count_what_they_hold_up_to_the_limit() {
        let text: &str = "héllo";
        assert_eq!((&text).length_up_to(3), 3);
        assert_eq!(Box::<str>::from("héllo").length_up_to(10), 5);
        assert_eq!(Arc::<str>::from("héllo").length_up_to(4), 4);
        assert_eq!(Cow::<str>::Borrowed("héllo").length_up_to(10), 5);
        assert_eq!(Cow::<[u8]>::Owned(vec![1, 2, 3]).length_up_to(2), 2);
        assert_eq!(<Box<str> as HasLength>::UNIT_ONE, "character");
        assert_eq!(<Arc<[u8]> as HasLength>::UNIT_MANY, "elements");
        assert_eq!(
            length_message_of(&Arc::<str>::from(""), Some(1), Some(2)),
            "must have at least 1 and at most 2 characters"
        );
    }

    #[test]
    fn collection_lengths_are_capped_at_the_limit() {
        let items = vec![0u8; 10];
        assert_eq!(items.length_up_to(3), 3);
        assert_eq!(VecDeque::from(items.clone()).length_up_to(20), 10);
        assert_eq!(HashSet::<u8>::from([1, 2]).length_up_to(5), 2);
        assert_eq!(BTreeMap::from([(1, 2)]).length_up_to(5), 1);
        assert_eq!(HashMap::<u8, u8>::from([(1, 2)]).length_up_to(0), 0);
    }

    #[test]
    fn nan_fails_every_range() {
        let bounds: [(Option<f64>, Option<f64>); 3] =
            [(Some(0.0), None), (None, Some(1.0)), (Some(0.0), Some(1.0))];
        for (min, max) in bounds {
            assert!(run(|v| range(v, &f64::NAN, min.as_ref(), max.as_ref())).is_err());
            let (min32, max32) = (min.map(|m| m as f32), max.map(|m| m as f32));
            assert!(run(|v| range(v, &f32::NAN, min32.as_ref(), max32.as_ref())).is_err());
        }
        assert_eq!(run(|v| range(v, &-0.0f64, Some(&0.0), None)), Ok(()));
        assert!(run(|v| range(v, &f64::INFINITY, None, Some(&1e308))).is_err());
        assert_eq!(run(|v| range(v, &f64::INFINITY, Some(&0.0), None)), Ok(()));
        assert!(run(|v| range(v, &f64::NEG_INFINITY, Some(&-1e308), None)).is_err());
        assert_eq!(
            run(|v| range(v, &f64::NEG_INFINITY, None, Some(&0.0))),
            Ok(())
        );
    }

    #[test]
    fn range_messages_use_the_bounds() {
        assert_eq!(
            single(|v| range(v, &0, Some(&1), Some(&10))),
            ("range", "must be between 1 and 10".to_owned())
        );
        assert_eq!(
            single(|v| range(v, &-5i64, Some(&-3), None)),
            ("range", "must be at least -3".to_owned())
        );
        assert_eq!(
            single(|v| range(v, &2.5f64, None, Some(&1.5))),
            ("range", "must be at most 1.5".to_owned())
        );
        assert_eq!(
            single(|v| range(v, &u128::MAX, None, Some(&(u128::MAX - 1)))).0,
            "range"
        );
        assert_eq!(run(|v| range(v, &10, Some(&1), Some(&10))), Ok(()));
        assert_eq!(run(|v| range(v, &1, Some(&1), Some(&10))), Ok(()));
    }

    #[test]
    fn pattern_skips_input_over_4096_bytes() {
        static ANY: Pattern = Pattern::new(|| build_pattern("^(?:.*)$", "Body", "text"));
        let fits = "a".repeat(PATTERN_MAX_INPUT);
        assert_eq!(run(|v| pattern(v, &fits, &ANY)), Ok(()));
        let over = "a".repeat(PATTERN_MAX_INPUT + 1);
        assert_eq!(
            single(|v| pattern(v, &over, &ANY)),
            ("pattern", "has an invalid format".to_owned())
        );
    }

    #[test]
    fn oversized_regex_fails_closed() {
        const SOURCE: &str = r"^(?:\w{1000}){20}$";
        assert!(regex_syntax::Parser::new().parse(SOURCE).is_ok());
        assert!(build_pattern(SOURCE, "Body", "text").is_none());
        static HUGE: Pattern = Pattern::new(|| build_pattern(SOURCE, "Body", "text"));
        assert_eq!(single(|v| pattern(v, "abc", &HUGE)).0, "pattern");
        assert_eq!(single(|v| pattern(v, "", &HUGE)).0, "pattern");
    }

    #[test]
    fn required_records_the_fixed_message() {
        assert_eq!(
            single(required),
            ("required", "must not be missing".to_owned())
        );
    }

    #[test]
    fn email_records_the_fixed_message() {
        assert_eq!(
            single(|v| email(v, "nope")),
            ("email", "must be a valid email address".to_owned())
        );
        assert_eq!(run(|v| email(v, "a@b.co")), Ok(()));
    }

    #[test]
    fn rules_return_at_once_after_truncation() {
        static ANY: Pattern = Pattern::new(|| build_pattern("^(?:x)$", "Body", "text"));
        struct Body;
        impl Validate for Body {
            fn validate_into(&self, v: &mut Validator<'_>) {
                required(v);
                required(v);
                assert!(v.stopped());
                length(v, "", Some(1), None);
                range(v, &0, Some(&1), None);
                pattern(v, "y", &ANY);
                email(v, "");
                custom(v, || unreachable!("custom runs after truncation"));
                v.field("never", |_| unreachable!("field runs after truncation"));
            }
        }
        let errors = Body
            .validate_with(Limits::default().max_errors(1))
            .unwrap_err();
        assert_eq!(errors.len(), 1);
        assert!(errors.is_truncated());
        // The pattern was never forced, since `pattern` returned before it.
        assert!(LazyLock::get(&ANY).is_none());
    }
}
