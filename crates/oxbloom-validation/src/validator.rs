//! The collector [`Validator`], its [`Limits`] and the path builder.

use std::borrow::Cow;
use std::fmt;

use crate::Validate;
use crate::error::{CustomError, FieldError, ValidationErrors};

/// The bounds of one validation run.
///
/// `max_errors` caps the errors held (later failures only mark the result truncated),
/// `max_depth` caps how deep [`Validator::nested`] goes, and `max_path_bytes` caps the length of
/// a reported path. The defaults are 100 errors, 32 levels and 256 bytes.
///
/// # Examples
///
/// ```
/// use oxbloom_validation::Limits;
///
/// let limits = Limits::default().max_errors(10).max_depth(8).max_path_bytes(128);
/// assert_eq!(limits.max_errors, 10);
/// assert_eq!(limits.max_depth, 8);
/// assert_eq!(limits.max_path_bytes, 128);
/// assert_eq!(Limits::default().max_errors, 100);
/// ```
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The most errors one run holds. With 0, no error is kept and any failure only marks the
    /// result truncated.
    pub max_errors: usize,
    /// The most levels [`Validator::nested`] enters. With 0, the first `nested` call reports a
    /// `depth` error.
    pub max_depth: usize,
    /// The most bytes of a reported path, `...` included. Values below 3 count as 3.
    pub max_path_bytes: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_errors: 100,
            max_depth: 32,
            max_path_bytes: 256,
        }
    }
}

impl Limits {
    /// Returns these limits with `max_errors` set to `n`.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::Limits;
    ///
    /// assert_eq!(Limits::default().max_errors(5).max_errors, 5);
    /// ```
    #[must_use]
    pub fn max_errors(mut self, n: usize) -> Limits {
        self.max_errors = n;
        self
    }

    /// Returns these limits with `max_depth` set to `n`.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::Limits;
    ///
    /// assert_eq!(Limits::default().max_depth(4).max_depth, 4);
    /// ```
    #[must_use]
    pub fn max_depth(mut self, n: usize) -> Limits {
        self.max_depth = n;
        self
    }

    /// Returns these limits with `max_path_bytes` set to `n`, raised to at least 3 so that `...`
    /// always fits.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::Limits;
    ///
    /// assert_eq!(Limits::default().max_path_bytes(64).max_path_bytes, 64);
    /// assert_eq!(Limits::default().max_path_bytes(0).max_path_bytes, 3);
    /// ```
    #[must_use]
    pub fn max_path_bytes(mut self, n: usize) -> Limits {
        self.max_path_bytes = n.max(MIN_PATH_BYTES);
        self
    }
}

/// The room `...` needs.
const MIN_PATH_BYTES: usize = 3;

/// The state of one run, borrowed by every [`Validator`].
pub(crate) struct State {
    limits: Limits,
    /// The pushed segments, joined.
    path: String,
    /// The length of `path` before each pushed segment.
    boundaries: Vec<usize>,
    /// How many entered segments were not pushed because the path would have been too long.
    overflow: usize,
    errors: Vec<FieldError>,
    truncated: bool,
    depth: usize,
}

impl State {
    pub(crate) fn new(limits: Limits) -> State {
        let limits = Limits {
            max_path_bytes: limits.max_path_bytes.max(MIN_PATH_BYTES),
            ..limits
        };
        State {
            limits,
            path: String::new(),
            boundaries: Vec::new(),
            overflow: 0,
            errors: Vec::new(),
            truncated: false,
            depth: 0,
        }
    }

    pub(crate) fn finish(self) -> Result<(), ValidationErrors> {
        if self.errors.is_empty() && !self.truncated {
            Ok(())
        } else {
            Err(ValidationErrors::new(self.errors, self.truncated))
        }
    }

    /// Pushes one segment, `.name` (or `name` at the start) or `[n]`, if the path stays within
    /// `max_path_bytes`; otherwise raises the overflow counter. Returns the length to restore, or
    /// `None` for an overflow.
    fn enter(&mut self, dot: bool, parts: &[&str]) -> Option<usize> {
        let separator = usize::from(dot && !self.path.is_empty());
        let added = separator + parts.iter().map(|part| part.len()).sum::<usize>();
        let fits = self.overflow == 0
            && self
                .path
                .len()
                .checked_add(added)
                .is_some_and(|len| len <= self.limits.max_path_bytes);
        if !fits {
            self.overflow += 1;
            return None;
        }
        let start = self.path.len();
        self.boundaries.push(start);
        if separator == 1 {
            self.path.push('.');
        }
        for part in parts {
            self.path.push_str(part);
        }
        Some(start)
    }

    /// Leaves the segment that [`enter`](State::enter) entered.
    fn leave(&mut self, entered: Option<usize>) {
        match entered {
            Some(start) => {
                self.path.truncate(start);
                self.boundaries.pop();
            }
            None => self.overflow -= 1,
        }
    }

    /// The path an error recorded now gets.
    fn current_path(&self) -> String {
        if self.overflow == 0 {
            return self.path.clone();
        }
        let limit = self.limits.max_path_bytes - MIN_PATH_BYTES;
        let cut = std::iter::once(self.path.len())
            .chain(self.boundaries.iter().rev().copied())
            .find(|&cut| cut <= limit)
            .unwrap_or(0);
        let mut path = String::with_capacity(cut + MIN_PATH_BYTES);
        path.push_str(&self.path[..cut]);
        path.push_str("...");
        path
    }

    fn push(&mut self, code: &'static str, message: Cow<'static, str>) {
        if self.truncated {
            return;
        }
        if self.errors.len() >= self.limits.max_errors {
            self.truncated = true;
            return;
        }
        let path = self.current_path();
        self.errors.push(FieldError::new(path, code, message));
    }
}

/// The collector a [`Validate`] impl records its errors in.
///
/// A `Validator` knows the current path, the errors so far and the [`Limits`] of the run. Only
/// [`Validate::validate`] and [`Validate::validate_with`] create one. Its `Debug` shows the
/// current path and the number of errors, nothing else.
///
/// Once [`Limits::max_errors`] errors are held, [`is_full`](Validator::is_full) is `true`. The
/// next failure marks the result truncated; from then on every rule returns at once and the
/// container impls stop iterating. A hand-written impl that skips work when `is_full()` is
/// `true` may leave the result not truncated, because the further failure is never recorded.
///
/// # Examples
///
/// ```
/// use oxbloom_validation::{CustomError, Validate, Validator};
///
/// struct Line {
///     quantity: u32,
/// }
///
/// struct Order {
///     lines: Vec<Line>,
/// }
///
/// impl Validate for Line {
///     fn validate_into(&self, v: &mut Validator<'_>) {
///         if self.quantity == 0 {
///             v.field("quantity", |v| v.error(CustomError::new("must not be zero")));
///         }
///     }
/// }
///
/// impl Validate for Order {
///     fn validate_into(&self, v: &mut Validator<'_>) {
///         v.field("lines", |v| v.nested(&self.lines));
///     }
/// }
///
/// let order = Order { lines: vec![Line { quantity: 1 }, Line { quantity: 0 }] };
/// let errors = order.validate().unwrap_err();
/// assert_eq!(errors.errors()[0].path(), "lines[1].quantity");
/// ```
pub struct Validator<'a> {
    state: &'a mut State,
}

impl<'a> Validator<'a> {
    pub(crate) fn new(state: &'a mut State) -> Validator<'a> {
        Validator { state }
    }

    /// Runs `f` with the field `name` appended to the path.
    ///
    /// `name` is `&'static str` because it must come from code, never from input: a path is
    /// shown to clients and must not echo what they sent.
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
    ///         v.field("user", |v| v.field("name", |v| v.error(CustomError::new("is taken"))));
    ///     }
    /// }
    ///
    /// assert_eq!(Body.validate().unwrap_err().errors()[0].path(), "user.name");
    /// ```
    pub fn field(&mut self, name: &'static str, f: impl FnOnce(&mut Self)) {
        if self.stopped() {
            return;
        }
        let entered = self.state.enter(true, &[name]);
        f(self);
        self.state.leave(entered);
    }

    /// Runs `f` with the position `[n]` appended to the path.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::{CustomError, Validate, Validator};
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
    /// let tags = Tags(vec!["tea".to_owned(), String::new()]);
    /// assert_eq!(tags.validate().unwrap_err().errors()[0].path(), "[1]");
    /// ```
    pub fn index(&mut self, n: usize, f: impl FnOnce(&mut Self)) {
        if self.stopped() {
            return;
        }
        let mut digits = itoa_buffer();
        let n = format_usize(n, &mut digits);
        let entered = self.state.enter(false, &["[", n, "]"]);
        f(self);
        self.state.leave(entered);
    }

    /// Records `error` at the current path.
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
    ///         v.error(CustomError::with_code("closed", "the shop is closed"));
    ///     }
    /// }
    ///
    /// let errors = Body.validate().unwrap_err();
    /// assert_eq!(errors.errors()[0].path(), "");
    /// assert_eq!(errors.errors()[0].code(), "closed");
    /// ```
    pub fn error(&mut self, error: CustomError) {
        self.push(error.code(), Cow::Borrowed(error.message()));
    }

    /// Validates `value` one level deeper.
    ///
    /// At [`Limits::max_depth`] levels it records one error with the code `depth` at the current
    /// path and does not visit `value`. An empty container at that level reports it too. The
    /// container impls of [`Validate`] do not add a level.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_validation::{CustomError, Limits, Validate, Validator};
    ///
    /// struct Address {
    ///     city: String,
    /// }
    ///
    /// struct Customer {
    ///     address: Address,
    /// }
    ///
    /// impl Validate for Address {
    ///     fn validate_into(&self, v: &mut Validator<'_>) {
    ///         if self.city.is_empty() {
    ///             v.field("city", |v| v.error(CustomError::new("must not be empty")));
    ///         }
    ///     }
    /// }
    ///
    /// impl Validate for Customer {
    ///     fn validate_into(&self, v: &mut Validator<'_>) {
    ///         v.field("address", |v| v.nested(&self.address));
    ///     }
    /// }
    ///
    /// let customer = Customer { address: Address { city: String::new() } };
    /// assert_eq!(customer.validate().unwrap_err().errors()[0].path(), "address.city");
    ///
    /// let errors = customer.validate_with(Limits::default().max_depth(0)).unwrap_err();
    /// assert_eq!(errors.errors()[0].code(), "depth");
    /// assert_eq!(errors.errors()[0].path(), "address");
    /// ```
    pub fn nested<T: Validate + ?Sized>(&mut self, value: &T) {
        if self.stopped() {
            return;
        }
        if self.state.depth >= self.state.limits.max_depth {
            self.push("depth", Cow::Borrowed("is nested too deeply"));
            return;
        }
        self.state.depth += 1;
        value.validate_into(self);
        self.state.depth -= 1;
    }

    /// Returns `true` once [`Limits::max_errors`] errors are held.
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
    ///         assert!(v.is_full());
    ///     }
    /// }
    ///
    /// let _ = Body.validate_with(Limits::default().max_errors(1));
    /// ```
    pub fn is_full(&self) -> bool {
        self.state.errors.len() >= self.state.limits.max_errors
    }

    /// Records an error with a message built inside the crate.
    pub(crate) fn push(&mut self, code: &'static str, message: Cow<'static, str>) {
        self.state.push(code, message);
    }

    /// Returns `true` once an error was dropped, so that every later rule returns at once.
    pub(crate) fn stopped(&self) -> bool {
        self.state.truncated
    }
}

impl fmt::Debug for Validator<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Validator")
            .field("path", &self.state.current_path())
            .field("errors", &self.state.errors.len())
            .finish_non_exhaustive()
    }
}

/// Room for the decimal digits of any `usize`.
fn itoa_buffer() -> [u8; 20] {
    [0; 20]
}

/// Writes `n` in decimal into the end of `buffer` without allocating.
fn format_usize(mut n: usize, buffer: &mut [u8; 20]) -> &str {
    let mut start = buffer.len();
    loop {
        start -= 1;
        // `n % 10` is below 10, so the cast keeps the value.
        buffer[start] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    // Only ASCII digits were written.
    std::str::from_utf8(&buffer[start..]).unwrap_or("0")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `f` on a fresh validator and returns the paths of the errors.
    fn paths_of(limits: Limits, f: impl FnOnce(&mut Validator<'_>)) -> Vec<String> {
        let mut state = State::new(limits);
        f(&mut Validator::new(&mut state));
        match state.finish() {
            Ok(()) => Vec::new(),
            Err(errors) => errors
                .errors()
                .iter()
                .map(|e| e.path().to_owned())
                .collect(),
        }
    }

    fn bad(v: &mut Validator<'_>) {
        v.error(CustomError::new("bad"));
    }

    #[test]
    fn paths_join_names_with_dots_and_indexes_in_brackets() {
        let paths = paths_of(Limits::default(), |v| {
            bad(v);
            v.field("items", |v| v.index(2, |v| v.field("name", bad)));
            v.index(0, |v| v.field("name", bad));
            v.field("a", |v| v.index(10, |v| v.index(7, bad)));
            v.index(usize::MAX, bad);
        });
        assert_eq!(
            paths,
            [
                "",
                "items[2].name",
                "[0].name",
                "a[10][7]",
                format!("[{}]", usize::MAX).as_str(),
            ]
        );
    }

    #[test]
    fn path_is_cut_at_max_path_bytes() {
        // Ten nested 40-byte names. `field` takes static names, so the test leaks them.
        let names: Vec<&'static str> = (0..10)
            .map(|i| &*format!("{i}").repeat(40).leak())
            .collect();
        let full = names.join(".");
        fn down(v: &mut Validator<'_>, names: &[&'static str]) {
            match names.split_first() {
                None => bad(v),
                Some((first, rest)) => v.field(first, |v| down(v, rest)),
            }
        }
        let paths = paths_of(Limits::default(), |v| down(v, &names));
        let path = &paths[0];
        assert!(path.len() <= 256, "{}", path.len());
        let kept = path.strip_suffix("...").expect("ends in ...");
        assert!(full.starts_with(kept));
        assert!(full[kept.len()..].starts_with('.'), "cut at a boundary");
        assert_eq!(kept, names[..6].join("."));

        // A path of exactly 256 bytes is kept whole: 6 names of 40 bytes, 5 dots and 11 bytes.
        let mut exact: Vec<&'static str> = names[..6].to_vec();
        exact.push("x".repeat(10).leak());
        let joined = exact.join(".");
        assert_eq!(joined.len(), 256);
        assert_eq!(paths_of(Limits::default(), |v| down(v, &exact)), [joined]);

        // A single 300-byte name of two-byte characters.
        let wide: [&'static str; 1] = ["é".repeat(150).leak()];
        assert_eq!(wide[0].len(), 300);
        assert_eq!(paths_of(Limits::default(), |v| down(v, &wide)), ["..."]);

        // A short prefix and a name that does not fit: the prefix stays.
        let mixed: [&'static str; 3] = ["user", "é".repeat(150).leak(), "name"];
        assert_eq!(
            paths_of(Limits::default(), |v| down(v, &mixed)),
            ["user..."]
        );

        // An index that does not fit.
        let limits = Limits::default().max_path_bytes(6);
        assert_eq!(
            paths_of(limits, |v| v.field("abc", |v| v.index(12, bad))),
            ["abc..."]
        );

        // The limit is at least 3, so `...` always fits.
        let limits = Limits::default().max_path_bytes(0);
        assert_eq!(limits.max_path_bytes, 3);
        assert_eq!(paths_of(limits, |v| v.field("name", bad)), ["..."]);
        assert_eq!(paths_of(limits, |v| v.field("abc", bad)), ["abc"]);

        // A limit set on the field directly is raised too.
        let limits = Limits {
            max_path_bytes: 0,
            ..Limits::default()
        };
        assert_eq!(paths_of(limits, |v| v.field("name", bad)), ["..."]);

        // Leaving a segment that did not fit restores the path.
        let paths = paths_of(Limits::default().max_path_bytes(8), |v| {
            v.field("ab", |v| {
                v.field("toolongname", bad);
                v.field("cd", bad);
            });
        });
        assert_eq!(paths, ["ab...", "ab.cd"]);
    }

    #[test]
    fn limits_default_and_setters() {
        let limits = Limits::default();
        assert_eq!(limits.max_errors, 100);
        assert_eq!(limits.max_depth, 32);
        assert_eq!(limits.max_path_bytes, 256);
        let limits = limits.max_errors(0).max_depth(0).max_path_bytes(2);
        assert_eq!(
            (limits.max_errors, limits.max_depth, limits.max_path_bytes),
            (0, 0, 3)
        );
        assert_eq!(Limits::default().max_path_bytes(4).max_path_bytes, 4);
    }

    #[test]
    fn debug_shows_the_path_and_the_count_only() {
        let mut state = State::new(Limits::default());
        let mut v = Validator::new(&mut state);
        v.field("name", |v| {
            bad(v);
            assert_eq!(
                format!("{v:?}"),
                r#"Validator { path: "name", errors: 1, .. }"#
            );
        });
    }

    #[test]
    fn format_usize_writes_decimal() {
        for n in [0, 7, 10, 12_345, usize::MAX] {
            let mut buffer = itoa_buffer();
            assert_eq!(format_usize(n, &mut buffer), n.to_string());
        }
    }
}
