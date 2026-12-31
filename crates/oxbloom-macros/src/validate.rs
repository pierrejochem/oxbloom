//! `#[derive(Validate)]`: reads the `#[validate(..)]` rules and the name-changing `#[serde(..)]`
//! attributes of a struct with named fields and implements `oxbloom_validation::Validate`.
//!
//! Generated code names only absolute paths (`::oxbloom_validation`, `::core`), so a module
//! that defines its own `Option`, `Result` or `__private` does not change it. Every `pattern` is
//! parsed with `regex-syntax` here, so an invalid one is a compile error at its span.
//!
//! Serde handling: `rename`, `rename_all` (both with their `deserialize` forms, merged across
//! attributes) and `flatten` change the reported path; `skip` and `skip_deserializing` fields
//! cannot carry rules; `rename_all_fields`, `transparent`, `from` and `try_from` on the struct
//! are refused, because the paths would not match the JSON keys serde reads; every other key is
//! skipped, and fields without rules are not read at all.

pub(crate) mod case;

use proc_macro2::{Span, TokenStream as TokenStream2, TokenTree};
use quote::{quote, quote_spanned};
use syn::ext::IdentExt;
use syn::meta::ParseNestedMeta;
use syn::parse::ParseStream;
use syn::spanned::Spanned;
use syn::{
    Attribute, Data, DeriveInput, Error, Expr, Fields, GenericArgument, Ident, Lit, LitStr,
    PathArguments, Token, Type, UnOp,
};

use case::Case;

/// Collects every error, so one run reports them all.
#[derive(Default)]
struct Errors(Option<Error>);

impl Errors {
    fn push(&mut self, error: Error) {
        match &mut self.0 {
            Some(all) => all.combine(error),
            None => self.0 = Some(error),
        }
    }

    fn check(&mut self, result: syn::Result<()>) {
        if let Err(error) = result {
            self.push(error);
        }
    }
}

/// A number written as a `range` bound.
#[derive(Clone, Copy)]
enum Number {
    Int { negative: bool, magnitude: u128 },
    Float(f64),
}

impl Number {
    fn as_f64(self) -> f64 {
        match self {
            // The cast rounds very large magnitudes; the comparison only guards against typos.
            Number::Int {
                negative,
                magnitude,
            } => {
                let value = magnitude as f64;
                if negative { -value } else { value }
            }
            Number::Float(value) => value,
        }
    }

    /// Returns `true` when `self` is greater than `other`, exactly for two integers.
    fn greater_than(self, other: Number) -> bool {
        match (self, other) {
            (
                Number::Int {
                    negative: a_negative,
                    magnitude: a,
                },
                Number::Int {
                    negative: b_negative,
                    magnitude: b,
                },
            ) => {
                // `-0` counts as `0`.
                let a_negative = a_negative && a != 0;
                let b_negative = b_negative && b != 0;
                match (a_negative, b_negative) {
                    (false, false) => a > b,
                    (true, true) => a < b,
                    (false, true) => true,
                    (true, false) => false,
                }
            }
            _ => self.as_f64() > other.as_f64(),
        }
    }
}

/// One bound of `range`: the tokens of the literal (with its sign) and its value.
struct Bound {
    tokens: TokenStream2,
    span: Span,
    value: Option<Number>,
}

/// One rule of a field or of the struct, with the span of its name.
enum Rule {
    Length {
        span: Span,
        min: Option<(usize, Span)>,
        max: Option<(usize, Span)>,
    },
    Range {
        span: Span,
        min: Option<Bound>,
        max: Option<Bound>,
    },
    Pattern {
        span: Span,
        anchored: LitStr,
    },
    Email {
        span: Span,
    },
    Required {
        span: Span,
    },
    Custom {
        span: Span,
        path: syn::Path,
    },
    Nested {
        span: Span,
    },
}

impl Rule {
    fn name(&self) -> &'static str {
        match self {
            Rule::Length { .. } => "length",
            Rule::Range { .. } => "range",
            Rule::Pattern { .. } => "pattern",
            Rule::Email { .. } => "email",
            Rule::Required { .. } => "required",
            Rule::Custom { .. } => "custom",
            Rule::Nested { .. } => "nested",
        }
    }

    fn span(&self) -> Span {
        match self {
            Rule::Length { span, .. }
            | Rule::Range { span, .. }
            | Rule::Pattern { span, .. }
            | Rule::Email { span }
            | Rule::Required { span }
            | Rule::Custom { span, .. }
            | Rule::Nested { span } => *span,
        }
    }
}

fn unknown_rule(rule: &str, field: &str) -> String {
    format!(
        "unknown rule `{rule}` on the field `{field}`; the rules are `length`, `range`, \
         `pattern`, `email`, `required`, `custom` and `nested`"
    )
}

/// Returns `true` and consumes the group when the input holds an empty `()`.
fn empty_parens(meta: &ParseNestedMeta<'_>) -> syn::Result<bool> {
    let fork = meta.input.fork();
    let group: proc_macro2::Group = fork.parse()?;
    if group.stream().is_empty() {
        meta.input.parse::<TokenTree>()?;
        return Ok(true);
    }
    Ok(false)
}

/// Parses the value after `=` as an expression, without the invisible groups that a
/// `macro_rules!` fragment adds.
fn value_expr(input: ParseStream<'_>) -> syn::Result<Expr> {
    let mut expr: Expr = input.parse()?;
    while let Expr::Group(group) = expr {
        expr = *group.expr;
    }
    Ok(expr)
}

/// Parses `= "text"` after a key.
fn string_value(meta: &ParseNestedMeta<'_>, fail: impl Fn(Span) -> Error) -> syn::Result<LitStr> {
    let value = meta.value().map_err(|_| fail(meta.path.span()))?;
    let expr = value_expr(value)?;
    match expr {
        Expr::Lit(lit) => match lit.lit {
            Lit::Str(text) => Ok(text),
            other => Err(fail(other.span())),
        },
        other => Err(fail(other.span())),
    }
}

/// Skips the value of a serde key the derive does not read: `= ..` up to the next comma, or
/// one parenthesized group.
fn skip_value(meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
    if meta.input.peek(Token![=]) {
        let value = meta.value()?;
        while !value.is_empty() && !value.peek(Token![,]) {
            value.parse::<TokenTree>()?;
        }
    } else if meta.input.peek(syn::token::Paren) {
        meta.input.parse::<TokenTree>()?;
    }
    Ok(())
}

/// Checks a `pattern` source and returns it anchored as `^(?:..)$`. The source must parse on
/// its own, so that it cannot close the group the anchors add, and the anchored form must
/// parse too. The error is one line: the kind of the problem.
fn check_pattern(source: &str) -> Result<String, String> {
    fn kind(error: &regex_syntax::Error) -> String {
        match error {
            regex_syntax::Error::Parse(error) => error.kind().to_string(),
            regex_syntax::Error::Translate(error) => error.kind().to_string(),
            _ => String::from("the pattern is not valid"),
        }
    }
    regex_syntax::Parser::new()
        .parse(source)
        .map_err(|error| kind(&error))?;
    let anchored = format!("^(?:{source})$");
    regex_syntax::Parser::new()
        .parse(&anchored)
        .map_err(|error| kind(&error))?;
    Ok(anchored)
}

/// Parses the bounds of `length(..)`.
fn parse_length(meta: &ParseNestedMeta<'_>, field: &str) -> syn::Result<Rule> {
    let span = meta.path.span();
    let usage = |span: Span| {
        Error::new(
            span,
            format!(
                "`length` on the field `{field}` takes whole-number bounds, e.g. \
                 `length(min = 1, max = 200)`"
            ),
        )
    };
    if !meta.input.peek(syn::token::Paren) {
        return Err(usage(span));
    }
    if empty_parens(meta)? {
        return Err(Error::new(
            span,
            format!(
                "`length` on the field `{field}` needs `min`, `max` or both, e.g. \
                 `length(min = 1, max = 200)`"
            ),
        ));
    }
    let mut min = None;
    let mut max = None;
    meta.parse_nested_meta(|bound| {
        let key = bound.path.get_ident().map(Ident::to_string);
        let slot = match key.as_deref() {
            Some("min") => &mut min,
            Some("max") => &mut max,
            _ => return Err(usage(bound.path.span())),
        };
        if slot.is_some() {
            return Err(Error::new(
                bound.path.span(),
                format!("`length` on the field `{field}` gives this bound twice"),
            ));
        }
        let value = bound.value().map_err(|_| usage(bound.path.span()))?;
        let expr = value_expr(value)?;
        let Expr::Lit(syn::ExprLit {
            lit: Lit::Int(int), ..
        }) = &expr
        else {
            return Err(usage(expr.span()));
        };
        let number = int.base10_parse::<usize>().map_err(|_| usage(int.span()))?;
        *slot = Some((number, int.span()));
        Ok(())
    })?;
    match (min, max) {
        (None, None) => Err(Error::new(
            span,
            format!(
                "`length` on the field `{field}` needs `min`, `max` or both, e.g. \
                 `length(min = 1, max = 200)`"
            ),
        )),
        (Some((min, min_span)), Some((max, _))) if min > max => Err(Error::new(
            min_span,
            format!("`length` on the field `{field}` has `min` greater than `max`"),
        )),
        _ => Ok(Rule::Length { span, min, max }),
    }
}

/// Parses one `range` bound: an integer or float literal, optionally negated.
fn parse_bound(expr: &Expr, usage: impl Fn(Span) -> Error) -> syn::Result<Bound> {
    let (negative, lit) = match expr {
        Expr::Lit(lit) => (false, &lit.lit),
        Expr::Unary(unary) if matches!(unary.op, UnOp::Neg(_)) => match &*unary.expr {
            Expr::Lit(lit) => (true, &lit.lit),
            _ => return Err(usage(expr.span())),
        },
        _ => return Err(usage(expr.span())),
    };
    let value = match lit {
        Lit::Int(int) => int
            .base10_parse::<u128>()
            .ok()
            .map(|magnitude| Number::Int {
                negative,
                magnitude,
            }),
        Lit::Float(float) => float
            .base10_parse::<f64>()
            .ok()
            .map(|value| Number::Float(if negative { -value } else { value })),
        _ => return Err(usage(lit.span())),
    };
    let span = expr.span();
    let tokens = if negative {
        quote_spanned! {span=> -#lit }
    } else {
        quote! { #lit }
    };
    Ok(Bound {
        tokens,
        span,
        value,
    })
}

/// Parses the bounds of `range(..)`.
fn parse_range(meta: &ParseNestedMeta<'_>, field: &str) -> syn::Result<Rule> {
    let span = meta.path.span();
    let usage = |span: Span| {
        Error::new(
            span,
            format!(
                "`range` on the field `{field}` takes integer or float literals of the field's \
                 type as bounds, e.g. `range(min = 1, max = 10)` or `range(min = 0.0)`"
            ),
        )
    };
    if !meta.input.peek(syn::token::Paren) {
        return Err(usage(span));
    }
    if empty_parens(meta)? {
        return Err(Error::new(
            span,
            format!(
                "`range` on the field `{field}` needs `min`, `max` or both, e.g. \
                 `range(min = 1, max = 10)`"
            ),
        ));
    }
    let mut min: Option<Bound> = None;
    let mut max: Option<Bound> = None;
    meta.parse_nested_meta(|bound| {
        let key = bound.path.get_ident().map(Ident::to_string);
        let slot = match key.as_deref() {
            Some("min") => &mut min,
            Some("max") => &mut max,
            _ => return Err(usage(bound.path.span())),
        };
        if slot.is_some() {
            return Err(Error::new(
                bound.path.span(),
                format!("`range` on the field `{field}` gives this bound twice"),
            ));
        }
        let value = bound.value().map_err(|_| usage(bound.path.span()))?;
        let expr = value_expr(value)?;
        *slot = Some(parse_bound(&expr, usage)?);
        Ok(())
    })?;
    if min.is_none() && max.is_none() {
        return Err(Error::new(
            span,
            format!(
                "`range` on the field `{field}` needs `min`, `max` or both, e.g. \
                 `range(min = 1, max = 10)`"
            ),
        ));
    }
    if let (Some(low), Some(high)) = (&min, &max)
        && let (Some(a), Some(b)) = (low.value, high.value)
        && a.greater_than(b)
    {
        return Err(Error::new(
            low.span,
            format!("`range` on the field `{field}` has `min` greater than `max`"),
        ));
    }
    Ok(Rule::Range { span, min, max })
}

/// Fails when a rule without a value has one.
fn no_value(meta: &ParseNestedMeta<'_>, name: &str, field: &str) -> syn::Result<()> {
    if meta.input.peek(Token![=]) || meta.input.peek(syn::token::Paren) {
        return Err(Error::new(
            meta.path.span(),
            format!("`{name}` on the field `{field}` takes no value; write `{name}` alone"),
        ));
    }
    Ok(())
}

/// Parses the value of `custom = "path"`.
fn parse_custom(meta: &ParseNestedMeta<'_>, place: &str) -> syn::Result<Rule> {
    let span = meta.path.span();
    let usage = |span: Span| {
        Error::new(
            span,
            format!(
                "`custom` on {place} takes the path of a function as a string, e.g. \
                 `custom = \"not_blank\"`"
            ),
        )
    };
    let text = string_value(meta, usage)?;
    let path = text.parse::<syn::Path>().map_err(|_| usage(text.span()))?;
    Ok(Rule::Custom { span, path })
}

/// Parses one rule of a field and appends it, refusing a repeated rule other than `custom`.
fn parse_rule(meta: &ParseNestedMeta<'_>, field: &str, rules: &mut Vec<Rule>) -> syn::Result<()> {
    let Some(ident) = meta.path.get_ident() else {
        let path_tokens = &meta.path;
        let rule = quote!(#path_tokens).to_string().replace(' ', "");
        return Err(Error::new(meta.path.span(), unknown_rule(&rule, field)));
    };
    let name = ident.to_string();
    let span = ident.span();
    let rule = match name.as_str() {
        "length" => parse_length(meta, field)?,
        "range" => parse_range(meta, field)?,
        "pattern" => {
            let usage = |span: Span| {
                Error::new(
                    span,
                    format!(
                        "`pattern` on the field `{field}` takes a regex as a string, e.g. \
                         `pattern = \"[a-z]+\"`"
                    ),
                )
            };
            let source = string_value(meta, usage)?;
            let anchored = check_pattern(&source.value()).map_err(|kind| {
                Error::new(
                    source.span(),
                    format!("invalid `pattern` on the field `{field}`: {kind}"),
                )
            })?;
            Rule::Pattern {
                span,
                anchored: LitStr::new(&anchored, source.span()),
            }
        }
        "email" => {
            no_value(meta, "email", field)?;
            Rule::Email { span }
        }
        "required" => {
            no_value(meta, "required", field)?;
            Rule::Required { span }
        }
        "nested" => {
            no_value(meta, "nested", field)?;
            Rule::Nested { span }
        }
        "custom" => parse_custom(meta, &format!("the field `{field}`"))?,
        _ => return Err(Error::new(span, unknown_rule(&name, field))),
    };
    let name = rule.name();
    if name != "custom" && rules.iter().any(|seen| seen.name() == name) {
        return Err(Error::new(
            span,
            format!(
                "`{name}` is given twice on the field `{field}`; only `custom` may be repeated"
            ),
        ));
    }
    rules.push(rule);
    Ok(())
}

/// The name-changing serde attributes of a field.
#[derive(Default)]
struct SerdeField {
    /// The name serde reads, from `rename = ..` or `rename(deserialize = ..)`.
    rename: Option<String>,
    /// The span of a `rename` that gave only a `serialize` name, in any attribute.
    serialize_only: Option<Span>,
    flatten: bool,
    /// The serde key that skips the field, with its span.
    skip: Option<(&'static str, Span)>,
}

/// Reads `rename`, `flatten`, `skip` and `skip_deserializing` from the `#[serde(..)]`
/// attributes of a field and skips every other key. The two directions of `rename` are merged
/// across attributes, as serde merges them.
fn parse_serde_field(attrs: &[Attribute], field: &str, errors: &mut Errors) -> SerdeField {
    let mut serde = SerdeField::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        let result = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") {
                let usage = |span: Span| {
                    Error::new(
                        span,
                        format!(
                            "`rename` on the field `{field}` takes a string, e.g. \
                             `rename = \"name\"` or `rename(deserialize = \"name\")`"
                        ),
                    )
                };
                if meta.input.peek(syn::token::Paren) {
                    let (deserialize, serialize) = parse_directions(&meta, usage)?;
                    if let Some(name) = deserialize {
                        serde.rename = Some(name.value());
                    } else if serialize.is_some() && serde.serialize_only.is_none() {
                        serde.serialize_only = Some(meta.path.span());
                    }
                } else {
                    serde.rename = Some(string_value(&meta, usage)?.value());
                }
            } else if meta.path.is_ident("flatten") {
                serde.flatten = true;
            } else if meta.path.is_ident("skip") {
                serde.skip = Some(("skip", meta.path.span()));
            } else if meta.path.is_ident("skip_deserializing") {
                serde.skip = Some(("skip_deserializing", meta.path.span()));
            } else {
                skip_value(&meta)?;
            }
            Ok(())
        });
        errors.check(result);
    }
    serde
}

/// Parses `(deserialize = "..", serialize = "..")` after `rename` or `rename_all`.
fn parse_directions(
    meta: &ParseNestedMeta<'_>,
    usage: impl Fn(Span) -> Error + Copy,
) -> syn::Result<(Option<LitStr>, Option<LitStr>)> {
    let mut deserialize = None;
    let mut serialize = None;
    meta.parse_nested_meta(|direction| {
        if direction.path.is_ident("deserialize") {
            deserialize = Some(string_value(&direction, usage)?);
        } else if direction.path.is_ident("serialize") {
            serialize = Some(string_value(&direction, usage)?);
        } else {
            return Err(usage(direction.path.span()));
        }
        Ok(())
    })?;
    Ok((deserialize, serialize))
}

/// The name-changing serde attributes of the struct.
#[derive(Default)]
struct SerdeContainer {
    /// The convention serde reads with, from `rename_all = ..` or
    /// `rename_all(deserialize = ..)`.
    case: Option<Case>,
    /// The span of a `rename_all` that gave only a `serialize` convention, in any attribute.
    serialize_only: Option<Span>,
}

/// The container forms that make serde read the JSON through another type, so the paths of
/// this struct would not be the keys the client sends.
const READ_THROUGH: [&str; 3] = ["transparent", "from", "try_from"];

/// Reads `rename_all` from the `#[serde(..)]` attributes of the struct, merging its two
/// directions across attributes; refuses `rename_all_fields`, `transparent`, `from` and
/// `try_from`; and skips every other key.
fn parse_serde_container(attrs: &[Attribute], errors: &mut Errors) -> SerdeContainer {
    let mut serde = SerdeContainer::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        let result = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename_all") {
                let usage = |span: Span| {
                    Error::new(
                        span,
                        "`rename_all` takes a serde case convention as a string, e.g. \
                         `rename_all = \"camelCase\"`",
                    )
                };
                let text = if meta.input.peek(syn::token::Paren) {
                    match parse_directions(&meta, usage)? {
                        (Some(text), _) => text,
                        (None, Some(_)) => {
                            if serde.serialize_only.is_none() {
                                serde.serialize_only = Some(meta.path.span());
                            }
                            return Ok(());
                        }
                        (None, None) => return Ok(()),
                    }
                } else {
                    string_value(&meta, usage)?
                };
                serde.case = Some(Case::from_name(&text.value()).ok_or_else(|| {
                    Error::new(
                        text.span(),
                        "unknown `rename_all` convention; expected one of \"lowercase\", \
                         \"UPPERCASE\", \"PascalCase\", \"camelCase\", \"snake_case\", \
                         \"SCREAMING_SNAKE_CASE\", \"kebab-case\" or \"SCREAMING-KEBAB-CASE\"",
                    )
                })?);
            } else if meta.path.is_ident("rename_all_fields") {
                return Err(Error::new(
                    meta.path.span(),
                    "`rename_all_fields` is not supported by `#[derive(Validate)]`, which \
                     derives structs only; use `rename_all` on the struct",
                ));
            } else if let Some(form) = READ_THROUGH.iter().find(|form| meta.path.is_ident(form)) {
                return Err(Error::new(
                    meta.path.span(),
                    format!(
                        "`#[serde({form})]` is not supported by `#[derive(Validate)]`: serde \
                         reads this struct through another type, so the reported paths would \
                         not match the JSON keys the client sends; derive `Validate` on the \
                         type serde reads instead"
                    ),
                ));
            } else {
                skip_value(&meta)?;
            }
            Ok(())
        });
        errors.check(result);
    }
    serde
}

/// The inner type when `ty` is written as `Option<T>`, `std::option::Option<T>` or
/// `core::option::Option<T>` (with or without a leading `::`).
fn option_inner(ty: &Type) -> Option<&Type> {
    let mut ty = ty;
    while let Type::Group(group) = ty {
        ty = &group.elem;
    }
    let Type::Path(path) = ty else {
        return None;
    };
    if path.qself.is_some() {
        return None;
    }
    let segments: Vec<String> = path
        .path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect();
    let names: Vec<&str> = segments.iter().map(String::as_str).collect();
    let is_option = match names.as_slice() {
        ["Option"] => path.path.leading_colon.is_none(),
        ["std" | "core", "option", "Option"] => true,
        _ => false,
    };
    if !is_option {
        return None;
    }
    let last = path.path.segments.last()?;
    let PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };
    if args.args.len() != 1 {
        return None;
    }
    match args.args.first()? {
        GenericArgument::Type(inner) => Some(inner),
        _ => None,
    }
}

/// The idents of the validator and of the current value, with the call-site span.
fn locals() -> (Ident, Ident) {
    (
        Ident::new("__oxbloom_v", Span::call_site()),
        Ident::new("__value", Span::call_site()),
    )
}

/// The code of one rule, with `__oxbloom_v` the validator and `__value` a reference to the
/// (inner) value in scope.
fn emit_rule(rule: &Rule, value_ty: &Type, type_name: &str, field_name: &str) -> TokenStream2 {
    // The validator and the value are bound at the call site. The rule rebinds the value under
    // a name with the rule's span and uses only that name, so a type error points at the rule,
    // and both resolve even when the rule tokens come from a `macro_rules!` fragment with
    // another syntax context.
    let (v, outer) = locals();
    let value = Ident::new("__oxbloom_rule_value", rule.span());
    let some = |value: TokenStream2| quote! { ::core::option::Option::Some(#value) };
    let none = quote! { ::core::option::Option::None };
    let code = match rule {
        Rule::Length { span, min, max } => {
            let bound = |bound: &Option<(usize, Span)>| match bound {
                Some((n, _)) => some(quote! { #n }),
                None => none.clone(),
            };
            let (min, max) = (bound(min), bound(max));
            quote_spanned! {*span=>
                ::oxbloom_validation::__private::length(#v, #value, #min, #max);
            }
        }
        Rule::Range { span, min, max } => {
            let constant = |bound: &Option<Bound>, name: &str| match bound {
                Some(bound) => {
                    let name = Ident::new(name, bound.span);
                    let tokens = &bound.tokens;
                    let span = bound.span;
                    (
                        quote_spanned! {span=> const #name: #value_ty = #tokens; },
                        some(quote! { &#name }),
                    )
                }
                None => (TokenStream2::new(), none.clone()),
            };
            let (min_item, min) = constant(min, "__OXBLOOM_MIN");
            let (max_item, max) = constant(max, "__OXBLOOM_MAX");
            quote_spanned! {*span=>
                {
                    #min_item
                    #max_item
                    ::oxbloom_validation::__private::range(#v, #value, #min, #max);
                }
            }
        }
        Rule::Pattern { span, anchored } => quote_spanned! {*span=>
            {
                static __OXBLOOM_PATTERN: ::oxbloom_validation::__private::Pattern =
                    ::oxbloom_validation::__private::Pattern::new(|| {
                        ::oxbloom_validation::__private::build_pattern(
                            #anchored,
                            #type_name,
                            #field_name,
                        )
                    });
                ::oxbloom_validation::__private::pattern(
                    #v,
                    ::core::convert::AsRef::<::core::primitive::str>::as_ref(#value),
                    &__OXBLOOM_PATTERN,
                );
            }
        },
        Rule::Email { span } => quote_spanned! {*span=>
            ::oxbloom_validation::__private::email(
                #v,
                ::core::convert::AsRef::<::core::primitive::str>::as_ref(#value),
            );
        },
        Rule::Custom { span, path } => quote_spanned! {*span=>
            ::oxbloom_validation::__private::custom(#v, || #path(#value));
        },
        Rule::Nested { span } => quote_spanned! {*span=>
            #v.nested(#value);
        },
        // `required` is emitted in the `None` arm.
        Rule::Required { span } => quote_spanned! {*span=>
            ::oxbloom_validation::__private::required(#v);
        },
    };
    if matches!(rule, Rule::Required { .. }) {
        return code;
    }
    let span = rule.span();
    quote_spanned! {span=>
        {
            let #value = #outer;
            #code
        }
    }
}

pub(crate) fn expand(input: TokenStream2) -> TokenStream2 {
    let input: DeriveInput = match syn::parse2(input) {
        Ok(input) => input,
        Err(error) => return error.into_compile_error(),
    };
    match expand_struct(&input) {
        Ok(tokens) => tokens,
        Err(error) => error.into_compile_error(),
    }
}

/// The message for a shape the derive does not support.
const NAMED_ONLY: &str = "`#[derive(Validate)]` supports structs with named fields only; \
                          implement `Validate` by hand for this type";

fn expand_struct(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let mut errors = Errors::default();
    let ident = &input.ident;
    let type_name = ident.unraw().to_string();

    if !input.generics.params.is_empty() {
        errors.push(Error::new(
            input.generics.params.span(),
            "`#[derive(Validate)]` does not support generics, lifetimes or const generics; \
             implement `Validate` by hand for a generic type",
        ));
    }

    let container_serde = parse_serde_container(&input.attrs, &mut errors);
    let case = container_serde.case;
    let (v, value) = locals();
    let mut any_rules = false;

    let mut container_customs = Vec::new();
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("validate")) {
        let result = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("custom") {
                container_customs.push(parse_custom(&meta, &format!("the struct `{type_name}`"))?);
                Ok(())
            } else {
                Err(Error::new(
                    meta.path.span(),
                    format!(
                        "only `custom` goes on the struct `{type_name}`; put the other rules on \
                         its fields"
                    ),
                ))
            }
        });
        errors.check(result);
    }

    let fields = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => Some(&fields.named),
            Fields::Unnamed(fields) => {
                errors.push(Error::new(fields.span(), NAMED_ONLY));
                None
            }
            Fields::Unit => {
                errors.push(Error::new(ident.span(), NAMED_ONLY));
                None
            }
        },
        Data::Enum(data) => {
            errors.push(Error::new(data.enum_token.span(), NAMED_ONLY));
            None
        }
        Data::Union(data) => {
            errors.push(Error::new(data.union_token.span(), NAMED_ONLY));
            None
        }
    };

    let mut checks = Vec::new();
    for field in fields.into_iter().flatten() {
        let Some(field_ident) = &field.ident else {
            continue;
        };
        let rust_name = field_ident.unraw().to_string();
        let mut rules = Vec::new();
        let validate_attrs: Vec<&Attribute> = field
            .attrs
            .iter()
            .filter(|attr| attr.path().is_ident("validate"))
            .collect();
        for attr in &validate_attrs {
            let result = attr.parse_nested_meta(|meta| parse_rule(&meta, &rust_name, &mut rules));
            errors.check(result);
        }
        if validate_attrs.is_empty() {
            // Serde attributes of a field without rules do not matter here.
            continue;
        }
        any_rules = true;
        let serde = parse_serde_field(&field.attrs, &rust_name, &mut errors);
        if serde.rename.is_none()
            && let Some(span) = serde.serialize_only
        {
            errors.push(Error::new(
                span,
                format!(
                    "`rename(serialize = ..)` without `deserialize` on the field `{rust_name}` is \
                     not supported; add `deserialize = ..` or use `rename = ..`"
                ),
            ));
            continue;
        }
        if let Some((key, span)) = serde.skip {
            errors.push(Error::new(
                span,
                format!(
                    "the field `{rust_name}` has `#[serde({key})]`, so it is never read and its \
                     `#[validate(..)]` rules would never apply; remove the rules or the `{key}`"
                ),
            ));
            continue;
        }
        let inner = option_inner(&field.ty);
        let mut field_ok = true;
        for rule in &rules {
            if matches!(rule, Rule::Required { .. }) && inner.is_none() {
                errors.push(Error::new(
                    rule.span(),
                    format!(
                        "`required` on the field `{rust_name}` needs an `Option<T>` field; it \
                         fails only on `None`"
                    ),
                ));
                field_ok = false;
            }
            if serde.flatten && !matches!(rule, Rule::Nested { .. } | Rule::Custom { .. }) {
                errors.push(Error::new(
                    rule.span(),
                    format!(
                        "`{}` cannot go on the flattened field `{rust_name}`; a `#[serde(flatten)]` \
                         field allows only `nested` and `custom`",
                        rule.name()
                    ),
                ));
                field_ok = false;
            }
        }
        if !field_ok || rules.is_empty() {
            continue;
        }
        let name = match (&serde.rename, case) {
            (Some(rename), _) => rename.clone(),
            (None, Some(case)) => case.apply(&rust_name),
            (None, None) => rust_name.clone(),
        };
        let value_ty = inner.unwrap_or(&field.ty);
        let required = rules
            .iter()
            .any(|rule| matches!(rule, Rule::Required { .. }));
        let mut required_code = TokenStream2::new();
        let mut value_code = Vec::new();
        for rule in &rules {
            let code = emit_rule(rule, value_ty, &type_name, &rust_name);
            if matches!(rule, Rule::Required { .. }) {
                required_code = code;
            } else {
                value_code.push(code);
            }
        }
        let body = match (inner.is_some(), required, value_code.is_empty()) {
            (true, true, true) => quote! {
                if ::core::option::Option::is_none(&self.#field_ident) {
                    #required_code
                }
            },
            (true, true, false) => quote! {
                match &self.#field_ident {
                    ::core::option::Option::None => {
                        #required_code
                    }
                    ::core::option::Option::Some(#value) => {
                        #(#value_code)*
                    }
                }
            },
            (true, false, _) => quote! {
                if let ::core::option::Option::Some(#value) = &self.#field_ident {
                    #(#value_code)*
                }
            },
            (false, _, _) => quote! {
                let #value = &self.#field_ident;
                #(#value_code)*
            },
        };
        let check = if serde.flatten {
            quote! { { #body } }
        } else {
            let name = LitStr::new(&name, field_ident.span());
            quote! {
                #v.field(#name, |#v| {
                    #body
                });
            }
        };
        checks.push(check);
    }

    if any_rules
        && case.is_none()
        && let Some(span) = container_serde.serialize_only
    {
        errors.push(Error::new(
            span,
            "`rename_all(serialize = ..)` without `deserialize` is not supported by \
             `#[derive(Validate)]`; add `deserialize = ..` or use `rename_all = ..`",
        ));
    }

    let container_checks = container_customs.iter().map(|rule| match rule {
        Rule::Custom { span, path } => {
            // As in `emit_rule`: the receiver is rebound under a name with the rule's span.
            let receiver = <Token![self]>::default();
            let local = Ident::new("__oxbloom_rule_value", *span);
            quote_spanned! {*span=>
                {
                    let #local = #receiver;
                    ::oxbloom_validation::__private::custom(#v, || #path(#local));
                }
            }
        }
        _ => TokenStream2::new(),
    });

    if let Some(error) = errors.0 {
        return Err(error);
    }
    Ok(quote! {
        #[automatically_derived]
        impl ::oxbloom_validation::Validate for #ident {
            fn validate_into(&self, __oxbloom_v: &mut ::oxbloom_validation::Validator<'_>) {
                #(#checks)*
                #(#container_checks)*
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_are_anchored_and_checked_alone() {
        assert_eq!(check_pattern("a|b").as_deref(), Ok("^(?:a|b)$"));
        assert_eq!(check_pattern(r"[a-z]+\d").as_deref(), Ok(r"^(?:[a-z]+\d)$"));
        assert!(check_pattern("(a").is_err());
        // Valid once wrapped, but it would close the group the anchors add.
        assert!(check_pattern("a)|(b").is_err());
        let kind = check_pattern("(a").unwrap_err();
        assert!(!kind.contains('\n'), "{kind}");
    }

    #[test]
    fn integer_bounds_compare_exactly() {
        let int = |negative, magnitude| Number::Int {
            negative,
            magnitude,
        };
        assert!(int(false, u128::MAX).greater_than(int(false, u128::MAX - 1)));
        assert!(!int(false, u128::MAX - 1).greater_than(int(false, u128::MAX)));
        assert!(int(false, 0).greater_than(int(true, 1)));
        assert!(int(true, 1).greater_than(int(true, 2)));
        assert!(!int(true, 0).greater_than(int(false, 0)));
        assert!(!int(false, 0).greater_than(int(true, 0)));
        assert!(Number::Float(1.5).greater_than(int(false, 1)));
        assert!(!Number::Float(-1.5).greater_than(int(true, 1)));
    }

    #[test]
    fn option_is_detected_by_its_written_path() {
        let ty = |text: &str| syn::parse_str::<Type>(text).expect("a type");
        for text in [
            "Option<u8>",
            "std::option::Option<u8>",
            "::core::option::Option<u8>",
        ] {
            assert!(option_inner(&ty(text)).is_some(), "{text}");
        }
        for text in ["::Option<u8>", "Vec<u8>", "my::Option<u8>", "Option", "u8"] {
            assert!(option_inner(&ty(text)).is_none(), "{text}");
        }
    }

    #[test]
    fn generated_code_names_only_absolute_paths() {
        let input: TokenStream2 = quote! {
            #[validate(custom = "whole")]
            struct Body {
                #[validate(required, length(min = 1), range(max = 3), pattern = "a", email, custom = "c", nested)]
                name: Option<String>,
            }
        };
        let output = expand(input).to_string();
        let tokens: Vec<&str> = output.split_whitespace().collect();
        let shadowable = [
            "Option",
            "Some",
            "None",
            "Result",
            "Ok",
            "Err",
            "Validator",
            "LazyLock",
            "Pattern",
            "AsRef",
            "str",
            "core",
            "oxbloom_validation",
            "__private",
        ];
        for (index, token) in tokens.iter().enumerate() {
            if shadowable.contains(token) {
                assert!(
                    index > 0 && tokens[index - 1] == "::",
                    "the name `{token}` is not behind `::` in {output}"
                );
            }
            if *token == "core" || *token == "oxbloom_validation" {
                let before = index.checked_sub(2).map(|i| tokens[i]);
                let relative = before.is_some_and(|before| {
                    before.starts_with(|c: char| c.is_alphanumeric() || c == '_')
                        && !matches!(before, "impl" | "mut" | "for")
                });
                assert!(
                    !relative,
                    "the path at `{token}` is not absolute in {output}"
                );
            }
        }
        assert!(output.contains(":: oxbloom_validation :: __private :: length"));
        assert!(output.contains(":: core :: primitive :: str"));
        assert!(!output.contains("compile_error"));
    }
}
