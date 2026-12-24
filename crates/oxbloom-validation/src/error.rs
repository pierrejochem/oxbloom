//! The value-free error types: [`FieldError`], [`ValidationErrors`] and [`CustomError`].

use std::borrow::Cow;
use std::fmt;

/// One failed rule: the path of the field, a stable code and a fixed message.
///
/// A `FieldError` never holds the value that failed: the path is built from field names and
/// positions, the code is one of the rule codes or a checked custom code, and the message is fixed
/// text that may only contain the bounds of the rule, which come from code.
///
/// # Examples
///
/// ```
/// use oxbloom_validation::{CustomError, Validate, Validator};
///
/// struct Title(String);
///
/// impl Validate for Title {
///     fn validate_into(&self, v: &mut Validator<'_>) {
///         if self.0.trim().is_empty() {
///             v.field("title", |v| v.error(CustomError::with_code("blank", "must not be blank")));
///         }
///     }
/// }
///
/// let errors = Title(" ".to_owned()).validate().unwrap_err();
/// let error = &errors.errors()[0];
/// assert_eq!(error.path(), "title");
/// assert_eq!(error.code(), "blank");
/// assert_eq!(error.message(), "must not be blank");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    path: String,
    code: &'static str,
    message: Cow<'static, str>,
}

impl FieldError {
    /// Builds an error; only the collector does this.
    pub(crate) fn new(path: String, code: &'static str, message: Cow<'static, str>) -> FieldError {
        FieldError {
            path,
            code,
            message,
        }
    }

    /// Returns the path of the failing field, such as `items[2].name`, or `""` for the root value.
    ///
    /// A path longer than [`Limits::max_path_bytes`](crate::Limits) is cut at a segment boundary
    /// and ends in `...`.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::{CustomError, Validate, Validator};
    ///
    /// struct Order;
    ///
    /// impl Validate for Order {
    ///     fn validate_into(&self, v: &mut Validator<'_>) {
    ///         v.field("items", |v| v.index(2, |v| v.field("name", |v| {
    ///             v.error(CustomError::new("is not sold here"))
    ///         })));
    ///     }
    /// }
    ///
    /// let errors = Order.validate().unwrap_err();
    /// assert_eq!(errors.errors()[0].path(), "items[2].name");
    /// ```
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Returns the code of the failed rule: `length`, `range`, `pattern`, `email`, `required`,
    /// `custom`, `depth` or the code of a [`CustomError::with_code`].
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::{CustomError, Validate, Validator};
    ///
    /// struct Body;
    ///
    /// impl Validate for Body {
    ///     fn validate_into(&self, v: &mut Validator<'_>) {
    ///         v.error(CustomError::new("is not allowed"));
    ///     }
    /// }
    ///
    /// assert_eq!(Body.validate().unwrap_err().errors()[0].code(), "custom");
    /// ```
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// Returns the fixed English message of the failed rule, such as
    /// "must have at most 200 characters".
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::{CustomError, Validate, Validator};
    ///
    /// struct Body;
    ///
    /// impl Validate for Body {
    ///     fn validate_into(&self, v: &mut Validator<'_>) {
    ///         v.error(CustomError::new("is not allowed"));
    ///     }
    /// }
    ///
    /// assert_eq!(Body.validate().unwrap_err().errors()[0].message(), "is not allowed");
    /// ```
    pub fn message(&self) -> &str {
        &self.message
    }
}

/// Every error of one validation run, in validation order.
///
/// The list holds at most [`Limits::max_errors`](crate::Limits) errors; when a further error was
/// dropped, [`is_truncated`](ValidationErrors::is_truncated) is `true`. It displays as
/// "validation failed: N errors" and never shows a value.
///
/// # Examples
///
/// ```
/// use oxbloom_validation::{CustomError, Validate, Validator};
///
/// struct Body;
///
/// impl Validate for Body {
///     fn validate_into(&self, v: &mut Validator<'_>) {
///         v.field("name", |v| v.error(CustomError::new("is taken")));
///     }
/// }
///
/// let errors = Body.validate().unwrap_err();
/// assert_eq!(errors.to_string(), "validation failed: 1 error");
/// assert_eq!(errors.len(), 1);
/// assert!(!errors.is_empty());
/// assert!(!errors.is_truncated());
/// ```
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationErrors {
    errors: Vec<FieldError>,
    truncated: bool,
}

impl ValidationErrors {
    /// Builds the result of a run; only the collector does this.
    pub(crate) fn new(errors: Vec<FieldError>, truncated: bool) -> ValidationErrors {
        ValidationErrors { errors, truncated }
    }

    /// Returns the errors in validation order.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::{CustomError, Validate, Validator};
    ///
    /// struct Body;
    ///
    /// impl Validate for Body {
    ///     fn validate_into(&self, v: &mut Validator<'_>) {
    ///         v.field("first", |v| v.error(CustomError::new("is wrong")));
    ///         v.field("second", |v| v.error(CustomError::new("is wrong too")));
    ///     }
    /// }
    ///
    /// let errors = Body.validate().unwrap_err();
    /// let paths: Vec<_> = errors.errors().iter().map(|e| e.path()).collect();
    /// assert_eq!(paths, ["first", "second"]);
    /// ```
    pub fn errors(&self) -> &[FieldError] {
        &self.errors
    }

    /// Returns `true` when at least one error was dropped because the list held
    /// [`Limits::max_errors`](crate::Limits) errors already.
    ///
    /// A run with exactly `max_errors` failures is not truncated.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::{CustomError, Limits, Validate, Validator};
    ///
    /// struct Body;
    ///
    /// impl Validate for Body {
    ///     fn validate_into(&self, v: &mut Validator<'_>) {
    ///         for _ in 0..3 {
    ///             v.error(CustomError::new("is wrong"));
    ///         }
    ///     }
    /// }
    ///
    /// let errors = Body.validate_with(Limits::default().max_errors(2)).unwrap_err();
    /// assert_eq!(errors.len(), 2);
    /// assert!(errors.is_truncated());
    /// ```
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    /// Returns the number of errors held.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::{CustomError, Validate, Validator};
    ///
    /// struct Body;
    ///
    /// impl Validate for Body {
    ///     fn validate_into(&self, v: &mut Validator<'_>) {
    ///         v.error(CustomError::new("is wrong"));
    ///     }
    /// }
    ///
    /// assert_eq!(Body.validate().unwrap_err().len(), 1);
    /// ```
    pub fn len(&self) -> usize {
        self.errors.len()
    }

    /// Returns `true` when no error is held. This happens only when
    /// [`Limits::max_errors`](crate::Limits) is 0 and the run was truncated.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::{CustomError, Limits, Validate, Validator};
    ///
    /// struct Body;
    ///
    /// impl Validate for Body {
    ///     fn validate_into(&self, v: &mut Validator<'_>) {
    ///         v.error(CustomError::new("is wrong"));
    ///     }
    /// }
    ///
    /// let errors = Body.validate_with(Limits::default().max_errors(0)).unwrap_err();
    /// assert!(errors.is_empty());
    /// assert!(errors.is_truncated());
    /// ```
    pub fn is_empty(&self) -> bool {
        self.errors.is_empty()
    }
}

impl fmt::Display for ValidationErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.errors.len() {
            1 => f.write_str("validation failed: 1 error"),
            n => write!(f, "validation failed: {n} errors"),
        }
    }
}

impl std::error::Error for ValidationErrors {}

/// The error of a custom rule: a code and a fixed message, both `&'static str`.
///
/// Only static text is accepted, so a value cannot be formatted into a message by accident.
///
/// # Examples
///
/// ```
/// use oxbloom_validation::CustomError;
///
/// fn not_blank(value: &str) -> Result<(), CustomError> {
///     if value.trim().is_empty() {
///         return Err(CustomError::with_code("blank", "must not be blank"));
///     }
///     Ok(())
/// }
///
/// assert_eq!(not_blank("tea"), Ok(()));
/// assert_eq!(not_blank(" ").unwrap_err().code(), "blank");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CustomError {
    code: &'static str,
    message: &'static str,
}

impl CustomError {
    /// Builds an error with the code `custom`.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::CustomError;
    ///
    /// let error = CustomError::new("must be a weekday");
    /// assert_eq!(error.code(), "custom");
    /// assert_eq!(error.message(), "must be a weekday");
    /// ```
    pub const fn new(message: &'static str) -> CustomError {
        CustomError {
            code: "custom",
            message,
        }
    }

    /// Builds an error with its own code. A code that does not match `[a-z][a-z0-9_]{0,31}`
    /// becomes `custom`.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::CustomError;
    ///
    /// assert_eq!(CustomError::with_code("blank", "must not be blank").code(), "blank");
    /// assert_eq!(CustomError::with_code("Not-Valid", "must not be blank").code(), "custom");
    /// ```
    pub const fn with_code(code: &'static str, message: &'static str) -> CustomError {
        let code = if is_valid_code(code) { code } else { "custom" };
        CustomError { code, message }
    }

    /// Returns the code.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::CustomError;
    ///
    /// assert_eq!(CustomError::with_code("taken", "is taken").code(), "taken");
    /// ```
    pub const fn code(&self) -> &'static str {
        self.code
    }

    /// Returns the message.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::CustomError;
    ///
    /// assert_eq!(CustomError::new("is taken").message(), "is taken");
    /// ```
    pub const fn message(&self) -> &'static str {
        self.message
    }
}

/// Returns `true` when `code` matches `[a-z][a-z0-9_]{0,31}`.
const fn is_valid_code(code: &str) -> bool {
    let bytes = code.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 || !bytes[0].is_ascii_lowercase() {
        return false;
    }
    let mut i = 1;
    while i < bytes.len() {
        let b = bytes[i];
        if !(b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') {
            return false;
        }
        i += 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_codes_follow_the_pattern() {
        const KEPT_32: &str = "abcdefghijklmnopqrstuvwxyz_01234";
        const TOO_LONG_33: &str = "abcdefghijklmnopqrstuvwxyz_012345";
        assert_eq!(KEPT_32.len(), 32);
        assert_eq!(TOO_LONG_33.len(), 33);
        for code in ["blank", "a", "a_1", KEPT_32] {
            assert_eq!(CustomError::with_code(code, "m").code(), code);
        }
        for code in ["", "Blank", "1a", "a-b", TOO_LONG_33, "é"] {
            assert_eq!(CustomError::with_code(code, "m").code(), "custom", "{code}");
        }
        assert_eq!(CustomError::new("m").code(), "custom");
        assert_eq!(CustomError::with_code("blank", "m").message(), "m");
    }

    #[test]
    fn display_counts_the_errors() {
        let one = FieldError::new(String::new(), "custom", Cow::Borrowed("m"));
        let errors = ValidationErrors::new(vec![one.clone()], false);
        assert_eq!(errors.to_string(), "validation failed: 1 error");
        let errors = ValidationErrors::new(vec![one.clone(), one.clone(), one], true);
        assert_eq!(errors.to_string(), "validation failed: 3 errors");
        assert_eq!(
            ValidationErrors::new(Vec::new(), true).to_string(),
            "validation failed: 0 errors"
        );
    }
}
