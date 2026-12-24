//! Validation for Oxbloom applications: the [`Validate`] trait, the collector [`Validator`] and
//! value-free errors.
//!
//! A type implements [`Validate::validate_into`] and records every failing rule in the
//! [`Validator`], which tracks the path of the current field, such as `items[2].name`. The result
//! is a [`ValidationErrors`] list of [`FieldError`]s, each with a path, a stable code and a fixed
//! English message. No error, message, `Display`, `Debug` or log line ever holds the value that
//! failed: not a string, a number, a length of the input or a map key.
//!
//! The work of one run is bounded by [`Limits`]: at most 100 errors (later failures only mark the
//! result truncated), 32 nesting levels and 256 bytes per path by default. The `pattern` rule
//! skips inputs over [`PATTERN_MAX_INPUT`] bytes and builds each regex with
//! [`REGEX_SIZE_LIMIT`]; the regex engines run in linear time.
//!
//! Most types derive the trait; `#[derive(Validate)]` lists the rules in its documentation:
//!
//! ```
//! use oxbloom_validation::{CustomError, Validate};
//!
//! fn not_blank(value: &str) -> Result<(), CustomError> {
//!     if value.trim().is_empty() {
//!         return Err(CustomError::with_code("blank", "must not be blank"));
//!     }
//!     Ok(())
//! }
//!
//! #[derive(Validate)]
//! struct NewTodo {
//!     #[validate(custom = "not_blank", length(max = 200))]
//!     title: String,
//!     #[validate(range(min = 1, max = 5))]
//!     priority: Option<u8>,
//! }
//!
//! let todo = NewTodo { title: "Buy tea".to_owned(), priority: Some(2) };
//! assert_eq!(todo.validate(), Ok(()));
//!
//! let todo = NewTodo { title: " ".to_owned(), priority: Some(9) };
//! let errors = todo.validate().unwrap_err();
//! assert_eq!(errors.to_string(), "validation failed: 2 errors");
//! assert_eq!(errors.errors()[0].path(), "title");
//! assert_eq!(errors.errors()[0].code(), "blank");
//! assert_eq!(errors.errors()[1].path(), "priority");
//! assert_eq!(errors.errors()[1].message(), "must be between 1 and 5");
//! ```
//!
//! A hand-written impl records its errors through the [`Validator`]:
//!
//! ```
//! use oxbloom_validation::{CustomError, Validate, Validator};
//!
//! struct NewTodo {
//!     title: String,
//! }
//!
//! impl Validate for NewTodo {
//!     fn validate_into(&self, v: &mut Validator<'_>) {
//!         v.field("title", |v| {
//!             if self.title.trim().is_empty() {
//!                 v.error(CustomError::with_code("blank", "must not be blank"));
//!             }
//!         });
//!     }
//! }
//!
//! assert_eq!(NewTodo { title: "Buy tea".to_owned() }.validate(), Ok(()));
//!
//! let errors = NewTodo { title: " ".to_owned() }.validate().unwrap_err();
//! assert_eq!(errors.to_string(), "validation failed: 1 error");
//! assert_eq!(errors.errors()[0].path(), "title");
//! assert_eq!(errors.errors()[0].code(), "blank");
//! ```

mod email;
mod error;
mod rules;
mod validate;
mod validator;

pub use error::{CustomError, FieldError, ValidationErrors};
/// The derive of [`Validate`](trait@Validate); see its documentation for the rules.
pub use oxbloom_macros::Validate;
pub use rules::HasLength;
pub use validate::Validate;
pub use validator::{Limits, Validator};

/// The most bytes the `pattern` rule matches; a longer input fails without running the regex.
///
/// # Examples
///
/// ```
/// assert_eq!(oxbloom_validation::PATTERN_MAX_INPUT, 4096);
/// ```
pub const PATTERN_MAX_INPUT: usize = 4096;

/// The size limit in bytes of a compiled `pattern` regex and of its lazy DFA (1 MiB). A pattern
/// over it fails to build, and its field fails closed.
///
/// # Examples
///
/// ```
/// assert_eq!(oxbloom_validation::REGEX_SIZE_LIMIT, 1 << 20);
/// ```
pub const REGEX_SIZE_LIMIT: usize = 1 << 20;

/// The rule functions the derive calls. Not a stable API.
#[doc(hidden)]
pub mod __private {
    pub use crate::rules::{
        Pattern, build_pattern, custom, email, length, pattern, range, required,
    };
    pub use regex::Regex;
    pub use std::sync::LazyLock;
}
