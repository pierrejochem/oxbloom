//! The [`Validate`] trait and its impls for the standard containers.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use crate::error::ValidationErrors;
use crate::validator::{Limits, State, Validator};

/// A value that checks itself and records every failing rule in a [`Validator`].
///
/// Implement [`validate_into`](Validate::validate_into) (or derive it) and call
/// [`validate`](Validate::validate) or [`validate_with`](Validate::validate_with). The result is
/// `Err` when at least one error is held or an error was dropped because the list was full.
///
/// The trait is implemented for `Option<T>`, `Box<T>`, `Arc<T>`, `[T]`, `Vec<T>`, `VecDeque<T>`,
/// `BTreeMap<K, V>` and `HashMap<K, V, S>` when `T` or `V` implements it. A sequence reports each
/// item at its position `[i]`. A map reports each value at its position `[n]` in key order and
/// never shows a key, because a key is input and may be a secret; a `HashMap` needs `K: Ord` for
/// that order. `None` is valid. These impls do not add a nesting level.
///
/// # Examples
///
/// ```
/// use std::collections::BTreeMap;
/// use oxbloom_validation::{CustomError, Validate, Validator};
///
/// struct Price(i64);
///
/// impl Validate for Price {
///     fn validate_into(&self, v: &mut Validator<'_>) {
///         if self.0 < 0 {
///             v.error(CustomError::new("must not be negative"));
///         }
///     }
/// }
///
/// assert_eq!(Price(5).validate(), Ok(()));
///
/// let prices = vec![Some(Price(5)), None, Some(Price(-1))];
/// assert_eq!(prices.validate().unwrap_err().errors()[0].path(), "[2]");
///
/// let by_name: BTreeMap<&str, Price> = [("tea", Price(-1)), ("cake", Price(3))].into();
/// // "cake" sorts first, so "tea" is at position 1; the key itself is never shown.
/// assert_eq!(by_name.validate().unwrap_err().errors()[0].path(), "[1]");
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not implement `Validate`",
    label = "`nested` needs a type that implements `Validate`",
    note = "derive it with `#[derive(oxbloom_validation::Validate)]` or implement `Validate` by hand"
)]
pub trait Validate {
    /// Records the errors of this value in `v`.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::{CustomError, Validate, Validator};
    ///
    /// struct Name(String);
    ///
    /// impl Validate for Name {
    ///     fn validate_into(&self, v: &mut Validator<'_>) {
    ///         if self.0.is_empty() {
    ///             v.error(CustomError::new("must not be empty"));
    ///         }
    ///     }
    /// }
    ///
    /// assert!(Name(String::new()).validate().is_err());
    /// ```
    fn validate_into(&self, v: &mut Validator<'_>);

    /// Validates this value with [`Limits::default`].
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::{CustomError, Validate, Validator};
    ///
    /// struct Age(u8);
    ///
    /// impl Validate for Age {
    ///     fn validate_into(&self, v: &mut Validator<'_>) {
    ///         if self.0 > 150 {
    ///             v.field("age", |v| v.error(CustomError::new("is not plausible")));
    ///         }
    ///     }
    /// }
    ///
    /// assert_eq!(Age(30).validate(), Ok(()));
    /// let errors = Age(200).validate().unwrap_err();
    /// assert_eq!(errors.to_string(), "validation failed: 1 error");
    /// ```
    fn validate(&self) -> Result<(), ValidationErrors> {
        self.validate_with(Limits::default())
    }

    /// Validates this value with the given limits.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::{CustomError, Limits, Validate, Validator};
    ///
    /// struct Tags(Vec<String>);
    ///
    /// impl Validate for Tags {
    ///     fn validate_into(&self, v: &mut Validator<'_>) {
    ///         for (i, tag) in self.0.iter().enumerate() {
    ///             if tag.is_empty() {
    ///                 v.index(i, |v| v.error(CustomError::new("must not be empty")));
    ///             }
    ///         }
    ///     }
    /// }
    ///
    /// let tags = Tags(vec![String::new(); 5]);
    /// let errors = tags.validate_with(Limits::default().max_errors(2)).unwrap_err();
    /// assert_eq!(errors.len(), 2);
    /// assert!(errors.is_truncated());
    /// ```
    fn validate_with(&self, limits: Limits) -> Result<(), ValidationErrors> {
        let mut state = State::new(limits);
        self.validate_into(&mut Validator::new(&mut state));
        state.finish()
    }
}

impl<T: Validate> Validate for Option<T> {
    fn validate_into(&self, v: &mut Validator<'_>) {
        if let Some(value) = self {
            value.validate_into(v);
        }
    }
}

impl<T: Validate + ?Sized> Validate for Box<T> {
    fn validate_into(&self, v: &mut Validator<'_>) {
        (**self).validate_into(v);
    }
}

impl<T: Validate + ?Sized> Validate for Arc<T> {
    fn validate_into(&self, v: &mut Validator<'_>) {
        (**self).validate_into(v);
    }
}

/// Validates each item at its position, until the result is truncated.
fn items<'t, T: Validate + 't>(v: &mut Validator<'_>, items: impl Iterator<Item = &'t T>) {
    for (i, item) in items.enumerate() {
        if v.stopped() {
            break;
        }
        v.index(i, |v| item.validate_into(v));
    }
}

impl<T: Validate> Validate for [T] {
    fn validate_into(&self, v: &mut Validator<'_>) {
        items(v, self.iter());
    }
}

impl<T: Validate> Validate for Vec<T> {
    fn validate_into(&self, v: &mut Validator<'_>) {
        items(v, self.iter());
    }
}

impl<T: Validate> Validate for VecDeque<T> {
    fn validate_into(&self, v: &mut Validator<'_>) {
        items(v, self.iter());
    }
}

impl<K, V: Validate> Validate for BTreeMap<K, V> {
    fn validate_into(&self, v: &mut Validator<'_>) {
        items(v, self.values());
    }
}

impl<K: Ord, V: Validate, S> Validate for HashMap<K, V, S> {
    fn validate_into(&self, v: &mut Validator<'_>) {
        // A truncated result visits nothing, so the entries are not collected and sorted.
        if v.stopped() {
            return;
        }
        let mut entries: Vec<(&K, &V)> = self.iter().collect();
        entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
        items(v, entries.into_iter().map(|(_, value)| value));
    }
}
