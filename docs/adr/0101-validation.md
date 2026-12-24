# ADR 0101: Validation is an own `Validate` trait and derive in `oxbloom-validation`, with `regex` for patterns, errors that never hold a value and bounded work

- **Status:** Accepted
- **Date:** 2026-12-23
- **Source:** the validation design spec `2026-12-23-validation-design.md` (a local file, not linked), its plan `2026-12-23-validation.md` and the implementation of that plan

## Context

Before M4 an Oxbloom handler checked its request body by hand after `Request::json()`, as the `todos` example did for a blank title, and every application invented its own 422 answer. The open question "C2: use `validator` or define our own `Validate` trait" in `docs/ROADMAP-core.md` asked for one shared model. A validation library sees the data a client sent, so it must not leak it: an error that echoes the value, its length or a map key puts personal data or a secret into a response or a log. Validation also runs on hostile input, so its work must be bounded in time, memory and output size.

## Decision

**An own trait and derive, in a new crate.** The crate `oxbloom-validation` holds the trait `Validate`, the collector `Validator`, `Limits`, `FieldError`, `ValidationErrors`, `CustomError`, `HasLength` and the rule functions that the derive calls (in the hidden module `__private`). Its normal dependencies are exactly `oxbloom-macros`, `regex` (`default-features = false`, features `std`, `perf` and `unicode`) and `tracing`; it has no `serde`, no `http` and no web crate. `#[derive(Validate)]` lives in `oxbloom-macros`, the single proc-macro crate of the workspace, and `oxbloom-validation` re-exports it under the same name as the trait, as `serde` does. Generated code names `::oxbloom_validation`, so the dependency must not be renamed, as for the other macros. Three approaches were considered:

1. An own small trait and derive, with `regex` for patterns (chosen). The rules, the error shape, the bounds and the hygiene stay under Oxbloom's control. The only crate new to `Cargo.lock` is `regex` itself; its engine crates `regex-automata` 0.4.18 and `regex-syntax` 0.8.11 were already there through `tracing-subscriber`.
2. The `validator` crate. Its derive puts the offending value into the error parameters, which breaks the value-free rule, and its email and URL checks pull more crates. Rejected.
3. The `garde` crate. A good design, but a second error model with its own paths and messages that Oxbloom would have to wrap and police for hygiene, and with no bound on paths or error counts. Rejected.

**Rules.** The field rules are `length(min, max)`, `range(min, max)`, `pattern`, `email`, `required`, `custom` and `nested`; a struct can also carry a container `custom` that gets `&Self`. The error codes are exactly `length`, `range`, `pattern`, `email`, `required`, `custom` and `depth`, with fixed English messages: "must have at least 1 and at most 200 characters", "must be between 1 and 10", "has an invalid format", "must be a valid email address", "must not be missing" and "is nested too deeply". `length` counts Unicode scalar values for `str` and `String` and elements for collections, through `HasLength`, and stops counting at `max + 1`. `range` bounds are literals that the derive turns into constants of the field's own type, so `i128` and `u128` are exact, and NaN always fails. `pattern` matches the whole value (the derive anchors it as `^(?:..)$`) and every pattern is parsed with `regex-syntax` at compile time, so an invalid one is a compile error at its span. `email` is a documented simple check, hand-written and linear: exactly one `@`; a local part of 1 to 64 bytes; a domain of 1 to 253 bytes with at least two labels of 1 to 63 bytes; 254 bytes at most in all. `custom = "path"` calls `fn(&FieldType) -> Result<(), CustomError>`; `CustomError` takes only `&'static str` text, so a value cannot be formatted into a message by accident, and a custom code must match `[a-z][a-z0-9_]{0,31}`, otherwise the code is `custom`.

**Errors never hold a value.** A `FieldError` has a path, a code and a message, and nothing else. No error, `Display`, `Debug`, log line or problem body holds an input value: not a string, a number, the length of the input, a map key or a regex capture. Paths come from field names in code (or serde names, which also come from code) and from positions. A map value is reported by its position `[n]` in sorted key order, never by its key, because a key is input and may be a secret. A `HashMap` therefore needs `K: Ord`, and its output is deterministic.

**Limits.** `Limits::default()` is `max_errors` 100, `max_depth` 32 and `max_path_bytes` 256; `Validate::validate_with` takes other limits. Once `max_errors` errors are held, the next failure is dropped and sets `truncated`; from then on every rule returns at once and the container impls stop iterating, so a body with exactly `max_errors` failures is not truncated. `Validator::nested` records one `depth` error at the current path when `depth == max_depth` and does not visit the value; the derive unwraps an `Option` before it calls `nested`, so `None` never reports `depth`, but an empty container at the limit does. A path longer than `max_path_bytes` is cut at a segment boundary and ends in `...`, and a name is never cut inside a character. `PATTERN_MAX_INPUT` is 4096 bytes: a longer input fails the `pattern` rule without running the regex. `REGEX_SIZE_LIMIT` is 1 MiB (`1 << 20`) for both `size_limit` and `dfa_size_limit` of the regex builder. Each pattern is built once in a `LazyLock`; if the build fails (only the size limit can fail after the compile-time parse), the field fails closed and one `error` event at the target `oxbloom::validation` names the type and the field (`type_name`, `field`, and `reason` as `size limit` or `build`) and never the regex or the input. The `regex` crate runs in linear time, so a pattern cannot cause catastrophic backtracking; `\d` and `\w` match Unicode.

**Serde names.** A body is validated after serde read it, so the path should be the JSON key the client sent. The derive reads `#[serde(rename = "..")]` (also the `deserialize` form), `#[serde(rename_all = "..")]` (all eight conventions, reimplemented in the macro) and `#[serde(flatten)]`; fields with `skip` or `skip_deserializing` are not validated and cannot carry rules; `alias` and every other serde key are ignored. A name-changing form that the macro does not support is a compile error: `rename_all_fields`, a `serialize`-only `rename` or `rename_all`, and the container forms `transparent`, `from = ".."` and `try_from = ".."`, which make serde read the JSON through another type so that the paths would not match the keys of the client. Only fields that carry rules are read for serde attributes.

**The 422 answer.** In `oxbloom-web`, behind the new cargo feature `validation` (`["json", "dep:oxbloom-validation"]`, off by default), `Request::json_valid::<T>()` parses like `Request::json` (the same 415 and 400) and then validates with the default limits, and `impl From<ValidationErrors> for HttpError` builds the 422 problem with the `detail` "request body failed validation", the extension member `errors` (a list of `{"field", "code", "message"}` in validation order) and `"truncated": true` only when the list was cut. To write arrays and objects, `ErrorValue` (always compiled) grows `List(Vec<ErrorValue>)` and `Map(Vec<(String, ErrorValue)>)`, which `ProblemRenderer` writes with its own escaping. The renderer writes at most 8 levels, counting a top-level extension value as level 1, and writes a value at level 9 as `null`. The reserved member names are dropped only at the top level; keys inside a `Map` are kept and escaped.

## Rulings

From the spec:

- `oxbloom-web` depends on `oxbloom-validation` optionally. The reverse is rejected because the validation core must stay free of web types and a later configuration hook must use it without `oxbloom-web`.
- `ErrorValue` grows `List` and `Map` instead of a raw JSON member, so the renderer keeps sole control of escaping. A custom `ErrorRenderer` must handle both variants or skip them, and the enum is `#[non_exhaustive]`, so a wildcard arm is required anyway.
- `length` counts `char`s, not bytes and not grapheme clusters. A byte limit is a `custom` rule.
- `regex` is a non-optional dependency of `oxbloom-validation`.
- Map keys become sorted positions.
- No boot auto-configuration and no settings keys: the limits are code constants, overridable per call with `validate_with`, and `json_valid` uses `Limits::default()` only.
- The derive detects `Option` syntactically: `Option<..>`, `std::option::Option<..>` and `core::option::Option<..>`; a type alias is not recognized. Structs with generics, lifetimes or const generics, enums, unions, tuple structs and unit structs are compile errors.
- `custom` on an `Option<T>` field gets the inner `&T` when the value is `Some` and is skipped for `None`.
- The application depends on `oxbloom-validation` directly, because generated code names it, and on `oxbloom-web` with the feature `validation`.
- The 422 problem keeps `type` `about:blank` and `title` `Unprocessable Entity`.

From the plan:

- `Validator::error` takes a `CustomError`, so a hand-written `Validate` can pass only `&'static str` text; the messages with bounds are built inside the crate.
- `truncated` is true only when an error was dropped. A rule still runs while the list is full until the first further failure. A hand-written impl that skips work on `is_full()` may leave `truncated` false.
- Depth is checked in `Validator::nested`; `Vec`, `Option`, `Box`, `Arc`, `VecDeque` and maps add no level, and the 33rd level of a struct reports `depth` with the default limit.
- `range` bounds are integer or float literals, optionally negated; a float field needs `1.0`, not `1`. Both bounds missing, and `min > max`, are compile errors, for `length` too. `custom` may repeat on a field; every other rule at most once.
- A field with `skip` or `skip_deserializing` that carries `#[validate(..)]` is a compile error, so a rule cannot be silently ignored. A `flatten` field allows only `nested` and `custom` and adds no path segment.
- `Limits` setters are `max_errors`, `max_depth` and `max_path_bytes`; `max_errors(0)` keeps no error and any failure only sets `truncated`, `max_depth(0)` reports `depth` at the first `nested`, and `max_path_bytes` is raised to at least 3.
- `HasLength` is implemented for `str`, `String`, `[T]`, `Vec<T>`, `VecDeque<T>`, `BTreeSet<T>`, `HashSet<T, S>`, `BTreeMap<K, V>` and `HashMap<K, V, S>`, and by the implementation also for references, `Box`, `Arc` and `Cow` of those. `Validate` and `HasLength` carry `#[diagnostic::on_unimplemented]`, so the compile errors show Oxbloom's text.

**A deviation from the spec text.** The derive is declared as `#[proc_macro_derive(Validate, attributes(validate, serde))]`. The spec named only `validate`. Registering `serde` as a helper attribute lets a struct that derives only `Validate` carry `#[serde(..)]`, which the `trybuild` cases need for the forms that serde's own derive refuses too. The registration changes nothing for a struct that also derives `Serialize` or `Deserialize`.

## Consequences

- Every user of `oxbloom-macros` now compiles `regex-syntax` 0.8 (already in the lockfile), which costs build time even for an application that never derives `Validate`.
- An application that validates bodies has two dependencies: `oxbloom-validation` (for the derive and the generated code) and `oxbloom-web` with the feature `validation`. `oxbloom-web` does not re-export `oxbloom_validation`.
- Map keys are not shown, so a client sees `[3]` and not the key it sent. This is less helpful, and it is deliberate.
- A client cannot tell the length of its input from an error; the message shows only the bounds, which come from code.
- A custom `ErrorRenderer` that matches `ErrorValue` must add arms for `List` and `Map`, or skip them; a renderer that does not know them cannot show the `errors` member.
- `errors` and `truncated` are not reserved extension keys. A handler that calls `.with("errors", ..)` on the `HttpError` of `From<ValidationErrors>` writes a duplicate key.
- The width of a custom-built `ErrorValue` is unbounded: the renderer bounds the depth only, and an application that builds a huge list writes a huge body. The `json_valid` answer itself holds at most 100 errors.
- `json_valid` uses `Limits::default()` only; an application that needs other limits calls `validate_with` and converts the error with `From`.
- The `pattern` rule and the compile-time check must agree on the `regex` features; if they ever disagree, the field fails closed at run time with a `pattern` error.
- `\d` and `\w` match Unicode characters, so `[0-9]` is the pattern for ASCII digits.
- The default build of `oxbloom-web` does not compile `oxbloom-validation`; stack probes (ADR 0047) do not change, and `ring` stays out of the tree (the CI checks the tree of `oxbloom-validation` and of `oxbloom-web` with the feature `validation`).
- Parked: configuration binding (`#[config_properties]`, a `Validate` hook in `oxbloom-config`, and with them validation of settings; a later slice can map each `FieldError` to a `ConfigError` with the path turned to kebab case without a change to `FieldError`); validation of query strings, path parameters and form bodies by a helper (an application calls `validate()` and uses the `From` impl); localized or configurable messages; validation groups; asynchronous rules; rules for `Secret<T>`; URL, UUID, date and credit card rules; `contains`; `must_match` across fields (the container `custom` covers it); and full RFC 5322 email syntax.
