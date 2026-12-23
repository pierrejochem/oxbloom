//! Validated JSON request bodies (feature `validation`): [`Request::json_valid`] and the 422
//! problem built from [`ValidationErrors`].

use http::StatusCode;
use oxbloom_validation::{Validate, ValidationErrors};
use serde::de::DeserializeOwned;

use crate::{ErrorValue, HttpError, Request};

/// The `detail` of every 422 answer built from [`ValidationErrors`].
const DETAIL: &str = "request body failed validation";

impl Request {
    /// Parses the body as JSON into `T` like [`Request::json`], then validates it with
    /// [`Validate::validate`] and the default limits.
    ///
    /// The body is parsed first: a wrong `Content-Type` is the same 415 and a body that is not
    /// valid JSON for `T` is the same 400 as from [`Request::json`], and no rule runs. A value
    /// that parses but breaks a rule is the 422 problem of `HttpError::from(ValidationErrors)`,
    /// which lists every failing field and never contains a value from the body.
    ///
    /// # Examples
    ///
    /// ```
    /// use http::{HeaderValue, header};
    /// use oxbloom_validation::Validate;
    /// use oxbloom_web::{HttpError, HttpMethod, IntoResponse, Request};
    /// use serde::Deserialize;
    ///
    /// #[derive(Deserialize, Validate)]
    /// struct NewItem {
    ///     #[validate(length(min = 1, max = 20))]
    ///     name: String,
    /// }
    ///
    /// let mut req = Request::new(HttpMethod::Post, "/items");
    /// req.headers
    ///     .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    /// req.body = r#"{"name":"tea"}"#.into();
    /// let item: NewItem = req.json_valid().unwrap();
    /// assert_eq!(item.name, "tea");
    ///
    /// req.body = r#"{"name":""}"#.into();
    /// let err: HttpError = req.json_valid::<NewItem>().err().unwrap();
    /// assert_eq!(err.into_response().status(), 422);
    ///
    /// req.body = r#"{"name":"#.into();
    /// let err: HttpError = req.json_valid::<NewItem>().err().unwrap();
    /// assert_eq!(err.into_response().status(), 400);
    /// ```
    #[allow(clippy::result_large_err)] // The error type is `HttpError` so `?` works in handlers.
    pub fn json_valid<T: DeserializeOwned + Validate>(&self) -> Result<T, HttpError> {
        let value: T = self.json()?;
        value.validate()?;
        Ok(value)
    }
}

/// A 422 problem that lists the field errors.
///
/// The problem keeps the default `type` `about:blank` and the title `Unprocessable Entity`, has
/// the `detail` "request body failed validation" and the extension member `errors`: a list with
/// one map per [`FieldError`](oxbloom_validation::FieldError), in order, with the members
/// `field` (the path, `""` for an error of the whole body), `code` and `message`. When
/// [`ValidationErrors::is_truncated`] is `true` the member `truncated` is `true`; otherwise it is
/// left out. Paths, codes and messages never hold an input value, so neither does the body.
///
/// # Examples
///
/// ```
/// use oxbloom_validation::{CustomError, Validate, Validator};
/// use oxbloom_web::{ErrorAttributes, ErrorValue, HttpError, IntoResponse};
///
/// struct Body;
///
/// impl Validate for Body {
///     fn validate_into(&self, v: &mut Validator<'_>) {
///         v.field("name", |v| v.error(CustomError::new("is taken")));
///     }
/// }
///
/// let res = HttpError::from(Body.validate().unwrap_err()).into_response();
/// assert_eq!(res.status(), 422);
/// let attrs = res.extensions().get::<ErrorAttributes>().unwrap();
/// assert_eq!(attrs.detail.as_deref(), Some("request body failed validation"));
/// let ErrorValue::List(errors) = &attrs.extensions[0].1 else { panic!() };
/// assert_eq!(
///     errors[0],
///     ErrorValue::Map(vec![
///         ("field".to_owned(), "name".into()),
///         ("code".to_owned(), "custom".into()),
///         ("message".to_owned(), "is taken".into()),
///     ])
/// );
/// ```
impl From<ValidationErrors> for HttpError {
    fn from(errors: ValidationErrors) -> Self {
        let list = errors
            .errors()
            .iter()
            .map(|e| {
                ErrorValue::Map(vec![
                    ("field".to_owned(), e.path().into()),
                    ("code".to_owned(), e.code().into()),
                    ("message".to_owned(), e.message().into()),
                ])
            })
            .collect();
        let err = HttpError::new(StatusCode::UNPROCESSABLE_ENTITY)
            .detail(DETAIL)
            .with("errors", ErrorValue::List(list));
        if errors.is_truncated() {
            err.with("truncated", true)
        } else {
            err
        }
    }
}
