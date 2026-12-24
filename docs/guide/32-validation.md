# Validation

A request body should say what it accepts next to its fields, and a client should get one answer that lists every field that is wrong. Oxbloom's validation is the crate `oxbloom-validation`: a `Validate` trait, the derive `#[derive(Validate)]` with the rules `length`, `range`, `pattern`, `email`, `required`, `custom` and `nested`, and, in `oxbloom-web`, `Request::json_valid`, which parses and validates a JSON body in one call and answers 422 with a problem body that names every failing field. This is module M4. The decisions are in [ADR 0101](../adr/0101-validation.md) and every public item has an example in the [API reference](../API.md#418-oxbloom-validation).

An error names the field and the rule and never holds the value the client sent: not a string, a number, the length of the input or a map key.

## Adding it

An application needs two dependencies, because the generated code names `::oxbloom_validation` and cannot use a renamed crate:

```toml
# Cargo.toml
oxbloom-validation = "0.1"
oxbloom-web = { version = "0.1", features = ["validation"] }   # the feature is off by default
```

The feature `validation` of `oxbloom-web` turns on `json` and adds `Request::json_valid` and `impl From<ValidationErrors> for HttpError`. `oxbloom-validation` itself depends only on `oxbloom-macros`, `regex` and `tracing`, never on a web crate, so a program that does not serve HTTP can use it alone. A default build of `oxbloom-web` does not compile it.

## The derive

```rust
use oxbloom_validation::{CustomError, Validate};

fn not_blank(value: &str) -> Result<(), CustomError> {
    if value.trim().is_empty() {
        return Err(CustomError::with_code("blank", "must not be blank"));
    }
    Ok(())
}

#[derive(Validate)]
struct Line {
    #[validate(range(min = 1, max = 99))]
    quantity: u32,
}

#[derive(Validate)]
struct Order {
    #[validate(custom = "not_blank", length(max = 200))]
    title: String,
    #[validate(required, email)]
    contact: Option<String>,
    #[validate(pattern = "[A-Z]{3}-[0-9]{4}")]
    sku: String,
    #[validate(length(min = 1), nested)]
    lines: Vec<Line>,
}
```

`order.validate()` returns `Result<(), ValidationErrors>`. The errors come in field order, the rules of one field in the order they are written, and every failing rule is reported. The derive works on structs with named fields only; enums, unions, tuple structs, unit structs and structs with generic parameters, lifetimes or const generics are compile errors.

| Rule | Checks | Code | Message |
|---|---|---|---|
| `length(min = .., max = ..)` | The number of characters (Unicode scalar values) of a `str` or `String`, or of elements of a collection. Either bound may be left out. | `length` | "must have at least 1 and at most 200 characters", "must have at least 3 characters", "must have at most 200 characters", "must have exactly 8 characters" (the unit is "character" or "characters" for strings and "element" or "elements" for collections, singular when the number before it is 1) |
| `range(min = .., max = ..)` | An inclusive range. The bounds are integer or float literals, optionally negated, of the field's own type. | `range` | "must be between 1 and 10", "must be at least 1", "must be at most 10" |
| `pattern = ".."` | The whole value matches the regex. | `pattern` | "has an invalid format" |
| `email` | The simple email check below. | `email` | "must be a valid email address" |
| `required` | Only on `Option<T>`: the value is not `None`. | `required` | "must not be missing" |
| `custom = "path::to::fn"` | Your function `fn(&FieldType) -> Result<(), CustomError>`. | `custom` or your code | Your message |
| `nested` | The field's own `Validate` impl, one level deeper. | the codes of the inner type, or `depth` | "is nested too deeply" for `depth` |

Details that matter:

- **`length` counts characters, not bytes and not grapheme clusters.** A byte limit is a `custom` rule. Counting stops at `max + 1`, so a long string costs at most `max + 1` steps. `length` works on every type that implements `HasLength`: `str`, `String`, `[T]`, `Vec<T>`, `VecDeque<T>`, `BTreeSet<T>`, `HashSet<T, S>`, `BTreeMap<K, V>`, `HashMap<K, V, S>` and references, `Box`, `Arc` and `Cow` of those. On a number it is a compile error that shows Oxbloom's text.
- **`range` is exact.** The derive emits the bounds as constants of the field's type, so `i128` and `u128` are exact, and a bound of the wrong type is a compile error. A float field needs `1.0`, not `1`. For `f32` and `f64`, NaN always fails and infinities compare normally. Giving no bound, or `min` greater than `max` (also for `length`), is a compile error.
- **`pattern` matches the whole value.** The derive anchors it as `^(?:..)$`, so `a|b` refuses `ab`, and a pattern with its own `^` and `$` still works. A raw string such as `r"[a-z]+\d"` is fine. The derive parses every pattern at compile time and an invalid one is a compile error at its span. `\d` and `\w` match Unicode characters; write `[0-9]` for ASCII digits.
- **`email` is a documented simple check**, hand-written and linear, with no regex: exactly one `@`; a local part of 1 to 64 bytes of ASCII letters, digits and ``!#$%&'*+/=?^_`{|}~-`` with single dots not at either end; a domain of 1 to 253 bytes with at least two labels, each 1 to 63 ASCII letters, digits or hyphens not at either end; 254 bytes at most in all. It accepts no quoted local part, IP literal, comment or Unicode (a punycode `xn--` domain passes). It is not full RFC 5322 syntax.
- **`required` fails only `None`.** A present empty string or list passes; add `length(min = 1)` to refuse it. `required` on a field that is not an `Option` is a compile error.
- **A rule may appear once per field**, except `custom`, which may repeat. Several `#[validate(..)]` attributes on one field are read in order as one list. An unknown rule is a compile error that lists the seven names.

### `Option`

A field written as `Option<T>` (also `std::option::Option<T>` and `core::option::Option<T>`) skips every rule except `required` when it is `None`, and checks the inner value when it is `Some`. A `custom` function on an `Option<String>` field gets the inner value. `Option<Option<T>>` unwraps one level, so for a PATCH body that tells a missing key from `null`, `required` fails only the outer `None` and `Some(None)` passes. This needs a double-option deserialize helper on the field, because plain serde turns `null` into the outer `None`. A type alias for `Option` is not recognized: the derive reads the written type and would treat the alias as a plain type. Spell out `Option<..>` on a validated field.

### `custom` and `CustomError`

`custom = "path::to::check"` calls `check(&value)`. A `String` field can take a `fn(&str)`, because the derive emits a plain call and deref coercion applies. `CustomError::new("message")` has the code `custom`; `CustomError::with_code("blank", "must not be blank")` takes your own code, which must match `[a-z][a-z0-9_]{0,31}`, otherwise the code is `custom`. Both take only `&'static str`, so a value cannot be formatted into a message by accident; this is checked by a compile-failure test. The codes `length`, `range`, `pattern`, `email`, `required` and `depth` are not reserved against a custom code, so pick a name that tells clients which of your rules failed.

On the struct itself, `#[validate(custom = "check")]` calls `check(&self)` after every field and reports at the path `""`, which a 422 body shows as `"field":""`. It is the place for checks across fields, such as "the end is after the start".

### `nested` and the containers

`nested` calls `Validate` on the field. `Validate` is implemented for `Option<T>`, `Box<T>`, `Arc<T>`, `[T]`, `Vec<T>`, `VecDeque<T>`, `BTreeMap<K, V>` and `HashMap<K, V, S>` when the inner type implements it, so `Vec<Option<Line>>` nests naturally. An item of a sequence is reported at its position, as in `lines[1].quantity`. Putting `nested` on a type without `Validate` is a compile error with the text "`nested` needs a type that implements `Validate`".

Maps are reported by sorted position, never by key: a `BTreeMap` value has the path `[n]` with `n` its position in key order, and a `HashMap` needs `K: Ord` and is visited in sorted key order, so the output is deterministic. A map key is input and may be a token or personal data, so it never appears. The price is that a client sees `[3]` and not the key it sent.

Each time validation enters the `validate` of a struct through a `nested` field, the depth grows by one. The container impls add no level. With `max_depth` 32, 32 nested levels validate and the 33rd records one `depth` error at its path and nothing below it is visited. `None` never reports `depth`, because the derive unwraps an `Option` before it nests; an empty container at the limit does report it.

## Paths and serde names

A path is the field names in declaration order, joined with `.`, and `[n]` for a position in a sequence or map, as in `items[2].name`. An error on the root value has the path `""`. The name is the one serde reads, so the path matches the JSON that the client sent:

- `#[serde(rename = "..")]` on a field (also the form `rename(deserialize = "..")`), else the field name after `#[serde(rename_all = "..")]` on the struct (all eight conventions: `lowercase`, `UPPERCASE`, `PascalCase`, `camelCase`, `snake_case`, `SCREAMING_SNAKE_CASE`, `kebab-case`, `SCREAMING-KEBAB-CASE`). The `serialize` and `deserialize` forms are merged across attributes, as serde does.
- `#[serde(flatten)]` adds no path segment and allows only `nested` and `custom` on that field; its `custom` reports at the parent path.
- `#[serde(skip)]` and `#[serde(skip_deserializing)]` fields are not read, so a rule on one is a compile error.
- `alias` is ignored: the path is the canonical name. Every other serde key (`default = ".."`, `with = ".."`, `bound(..)`, `deny_unknown_fields` and so on) is ignored, and so are the serde attributes of a field without rules.

These forms are compile errors, because the reported paths would no longer match the keys serde reads: `rename_all_fields`, a `rename` or `rename_all` that gives only `serialize`, and the container forms `transparent`, `from = ".."` and `try_from = ".."`, where serde reads the JSON through another type. The derive registers `serde` as a helper attribute next to `validate`, so a struct that derives only `Validate` can carry `#[serde(..)]`.

A path longer than `max_path_bytes` is cut at a segment boundary and ends in `...`, and a name is never cut inside a character.

## `ValidationErrors`, limits and hand-written impls

```rust
use oxbloom_validation::{Limits, Validate};

let errors = order.validate().unwrap_err();
assert_eq!(errors.to_string(), "validation failed: 3 errors");   // "1 error" for one
for e in errors.errors() {
    println!("{} {} {}", e.path(), e.code(), e.message());
}
assert!(!errors.is_truncated());

let tight = order.validate_with(Limits::default().max_errors(10).max_depth(8));
```

`FieldError` has `path()`, `code()` and `message()` and nothing else, and `ValidationErrors` implements `std::error::Error`. Its `Debug` output holds no value either. The work of one run is bounded by `Limits`:

| Limit | Default | Meaning |
|---|---|---|
| `max_errors` | 100 | The most errors held. The next failure is dropped and marks the result truncated; from then on every rule returns at once and the containers stop iterating. A body with exactly 100 failures is not truncated. `max_errors(0)` keeps no error and any failure only sets `truncated`. |
| `max_depth` | 32 | The most `nested` levels. `max_depth(0)` reports `depth` at the first `nested`. |
| `max_path_bytes` | 256 | The longest reported path, `...` included. Raised to at least 3. |

`PATTERN_MAX_INPUT` is 4096 bytes: a longer input fails `pattern` without running the regex. A hand-written impl uses the `Validator`: `field("name", |v| ..)` and `index(n, |v| ..)` build the path (the name is a `&'static str`, so it comes from code and never from input), `error(CustomError)` records an error at the current path, `nested(&value)` goes one level deeper and `is_full()` is `true` once `max_errors` errors are held. An impl that skips work on `is_full()` may leave `truncated` false, because truncation is set only by a dropped error.

## Validated JSON bodies

`Request::json_valid::<T>()` needs `T: DeserializeOwned + Validate`. It parses first, with the same answers as `Request::json` (415 for a wrong `Content-Type`, 400 for a body that is not valid JSON for `T`), and runs no rule on a body that did not parse. A body that parses but breaks a rule is a 422:

```rust
use oxbloom_validation::Validate;
use oxbloom_web::{HttpError, Request};
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct NewItem {
    #[validate(length(min = 1, max = 20))]
    name: String,
    #[validate(range(min = 1, max = 10))]
    count: u32,
}

async fn create(req: Request) -> Result<String, HttpError> {
    let item: NewItem = req.json_valid()?;
    Ok(format!("{} x {}", item.name, item.count))
}
```

For the body `{"name":"","count":0}` the answer is `422` with `Content-Type: application/problem+json`:

```json
{"type":"about:blank","title":"Unprocessable Entity","status":422,"detail":"request body failed validation","instance":"/items","errors":[{"field":"name","code":"length","message":"must have at least 1 and at most 20 characters"},{"field":"count","code":"range","message":"must be between 1 and 10"}]}
```

`errors` lists one object per failure in validation order, with the members `field` (the path), `code` and `message`. When the list was cut at 100 errors the body also has `"truncated":true`; otherwise the member is left out. `json_valid` uses `Limits::default()` only. The `type` and `title` are the defaults of `ErrorAttributes`.

`impl From<ValidationErrors> for HttpError` builds the same answer, so a handler can validate a query string, a form or a value it built itself: `value.validate()?` works in a handler that returns `Result<_, HttpError>`. The `todos` example uses `json_valid` for its three bodies; see [Example](14-example.md#example).

`HttpError::with` takes the new `ErrorValue` kinds too. `ErrorValue::List` and `ErrorValue::Map` are always compiled (the enum is `#[non_exhaustive]`) and `ProblemRenderer` writes them with its own escaping, so any text, also a field name with quotes, backslashes or control characters, gives valid JSON. The renderer writes at most 8 levels of nesting, counting a top-level extension value as level 1, and writes a value at level 9 as `null`; the built-in member names are dropped only as top-level keys, and keys inside a `Map` are kept. See [Errors and filter order](09-errors-and-filter-order.md#errors-and-filter-order) for custom renderers: a custom `ErrorRenderer` that matches `ErrorValue` must handle `List` and `Map` (or skip them, with the wildcard arm that a `#[non_exhaustive]` enum needs anyway), or it cannot show the `errors` member.

Two limits of the `HttpError` that `From<ValidationErrors>` builds: `errors` and `truncated` are not reserved extension keys, so a handler that adds `.with("errors", ..)` to it writes a duplicate key; and the width of an `ErrorValue` that you build yourself is not bounded, only its depth, so do not turn unbounded input into a list. The `json_valid` answer holds at most 100 errors.

## What is never reported

No `FieldError`, message, `Display`, `Debug`, log line or problem body holds an input value, the length of an input, a map key or a regex capture. Messages contain only the bounds, which come from your code. Field names come from code (or from serde names, which are code too) and positions are numbers. A test pins each rule with a unique marker string and checks that it is absent everywhere, including the log events.

## Patterns and denial of service

- The `regex` crate matches in linear time and has no backtracking, so a pattern cannot cause catastrophic backtracking.
- An input over 4096 bytes fails `pattern` without running the regex, and `length` counts at most `max + 1` characters, so put a `length(max = ..)` in front of an expensive field.
- Each pattern is built once, with a size limit of 1 MiB for the compiled program and for the lazy DFA (`REGEX_SIZE_LIMIT`). A pattern that the size limit refuses fails closed: its field always reports `pattern`, and one `error` event at the target `oxbloom::validation` with the message "validation pattern failed to build; the field fails closed" names the type and the field and the reason (`size limit` or `build`), and never the regex or an input.
- The body size is already bounded by `server.max-body-bytes` (default 1 MiB) and `serde_json`'s recursion limit.
- The `regex` of the derive is parsed at compile time with the same Unicode features as the runtime build, so the check and the run agree.

## Not in this slice

- **Configuration.** Binding and validating settings is unchanged: settings keep their hand-written checks, and `#[config_properties]` with a `Validate` hook is parked. A later slice can derive `Validate` on a settings struct and map each `FieldError` to a `ConfigError` with the path turned to kebab case.
- **Other inputs.** No helper validates query strings, path parameters or form bodies; call `validate()` and use the `From` impl.
- Localized or configurable messages, validation groups, asynchronous rules, rules for `Secret<T>`, URL, UUID, date and credit card rules, `contains`, `must_match` across fields (use the container `custom`) and full RFC 5322 email syntax.
- **Build cost.** Every crate that uses `oxbloom-macros` now compiles `regex-syntax` 0.8, which the derive needs to check patterns at compile time.
