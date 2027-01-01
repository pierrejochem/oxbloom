//! `#[derive(Schema)]`: the JSON schema of what `serde` reads for a type. Whatever it cannot
//! describe for certain is a compile error.
//!
//! Generated code names only absolute paths (`::oxbloom_ai`, `::core`, `::std`).

use std::collections::HashSet;

use proc_macro2::{Span, TokenStream as TokenStream2, TokenTree};
use quote::{ToTokens, quote, quote_spanned};
use syn::meta::ParseNestedMeta;
use syn::spanned::Spanned;
use syn::{Attribute, Data, DeriveInput, Error, Expr, Fields, Ident, Lit, LitStr, Meta, Token};

use crate::validate::case::Case;

pub(crate) fn expand(input: DeriveInput) -> syn::Result<TokenStream2> {
    if let Some(parameter) = input.generics.params.first() {
        return Err(Error::new(
            parameter.span(),
            "`#[derive(Schema)]` does not support generic types",
        ));
    }
    let name = &input.ident;
    let case = serde_attributes(&input.attrs, Place::Container)?.case;
    let body = match &input.data {
        Data::Struct(data) => {
            let Fields::Named(fields) = &data.fields else {
                return Err(Error::new(
                    name.span(),
                    "`#[derive(Schema)]` supports structs with named fields only",
                ));
            };
            let mut names = HashSet::new();
            let mut properties = Vec::new();
            for field in &fields.named {
                let Some(ident) = &field.ident else { continue };
                if let Some(span) = names_itself(field.ty.to_token_stream(), name) {
                    return Err(Error::new(
                        span,
                        "`#[derive(Schema)]` does not support a type that holds itself",
                    ));
                }
                let serde = serde_attributes(&field.attrs, Place::Field)?;
                let plain = unraw(ident);
                let key = serde.rename.unwrap_or_else(|| match case {
                    Some(case) => case.apply(&plain),
                    None => plain.clone(),
                });
                unique(&mut names, &key, ident.span())?;
                let ty = &field.ty;
                // Spanned, so that a type without a schema is reported at the field.
                let schema = quote_spanned!(ty.span()=> <#ty as ::oxbloom_ai::Schema>::schema());
                let schema = described(schema, &field.attrs);
                properties.push(quote!((#key, #schema)));
            }
            quote! {
                ::oxbloom_ai::__private::object(::std::vec![#(#properties),*])
            }
        }
        Data::Enum(data) => {
            if data.variants.is_empty() {
                return Err(Error::new(
                    name.span(),
                    "`#[derive(Schema)]` needs at least one variant",
                ));
            }
            let mut names = HashSet::new();
            let mut variants = Vec::new();
            for variant in &data.variants {
                if !matches!(variant.fields, Fields::Unit) {
                    return Err(Error::new(
                        variant.span(),
                        "`#[derive(Schema)]` supports enums with unit variants only",
                    ));
                }
                let serde = serde_attributes(&variant.attrs, Place::Variant)?;
                let plain = unraw(&variant.ident);
                let value = serde.rename.unwrap_or_else(|| match case {
                    Some(case) => case.apply_to_variant(&plain),
                    None => plain.clone(),
                });
                unique(&mut names, &value, variant.ident.span())?;
                variants.push(value);
            }
            quote! {
                ::oxbloom_ai::__private::string_enum(&[#(#variants),*])
            }
        }
        Data::Union(data) => {
            return Err(Error::new(
                data.union_token.span(),
                "`#[derive(Schema)]` does not support unions",
            ));
        }
    };
    let body = described(body, &input.attrs);
    Ok(quote! {
        #[automatically_derived]
        impl ::oxbloom_ai::Schema for #name {
            fn schema() -> ::oxbloom_ai::__private::Value {
                let _depth = ::oxbloom_ai::__private::Depth::enter();
                #body
            }
        }
    })
}

/// `schema` with the doc comment in `attrs` as its `description`, if there is one.
fn described(schema: TokenStream2, attrs: &[Attribute]) -> TokenStream2 {
    let lines: Vec<String> = attrs
        .iter()
        .filter_map(|attr| match &attr.meta {
            Meta::NameValue(meta) if meta.path.is_ident("doc") => match &meta.value {
                Expr::Lit(expr) => match &expr.lit {
                    Lit::Str(line) => Some(line.value()),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        })
        .map(|line| line.strip_prefix(' ').unwrap_or(&line).to_owned())
        .collect();
    let text = lines.join("\n");
    match text.trim() {
        "" => schema,
        text => quote!(::oxbloom_ai::__private::described(#schema, #text)),
    }
}

/// Where `tokens` name `itself` or `Self`, other than as the last part of another path.
fn names_itself(tokens: TokenStream2, itself: &Ident) -> Option<Span> {
    let mut after_colon = false;
    for tree in tokens {
        match &tree {
            TokenTree::Group(group) => {
                if let Some(span) = names_itself(group.stream(), itself) {
                    return Some(span);
                }
            }
            TokenTree::Ident(ident) if !after_colon && (ident == itself || ident == "Self") => {
                return Some(ident.span());
            }
            _ => {}
        }
        after_colon = matches!(&tree, TokenTree::Punct(punct) if punct.as_char() == ':');
    }
    None
}

fn unraw(ident: &Ident) -> String {
    let name = ident.to_string();
    name.strip_prefix("r#").unwrap_or(&name).to_owned()
}

fn unique(names: &mut HashSet<String>, name: &str, span: Span) -> syn::Result<()> {
    if names.insert(name.to_owned()) {
        Ok(())
    } else {
        Err(Error::new(span, format!("two of them are named `{name}`")))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Place {
    Container,
    Field,
    Variant,
}

#[derive(Default)]
struct Serde {
    rename: Option<String>,
    case: Option<Case>,
}

/// The `#[serde(..)]` attributes that leave the schema true. Any other one is an error.
fn serde_attributes(attrs: &[Attribute], place: Place) -> syn::Result<Serde> {
    let mut serde = Serde::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") {
                serde.rename = Some(string(&meta)?.value());
            } else if meta.path.is_ident("rename_all") && place == Place::Container {
                let text = string(&meta)?;
                let case = Case::from_name(&text.value());
                serde.case =
                    Some(case.ok_or_else(|| {
                        Error::new(text.span(), "unknown `rename_all` convention")
                    })?);
            } else if meta.path.is_ident("deny_unknown_fields") && place == Place::Container {
            } else if meta.path.is_ident("crate") && place == Place::Container {
                // Where `serde` is found says nothing about what it reads.
                meta.value()?.parse::<LitStr>()?;
            } else if meta.path.is_ident("default") && place != Place::Variant {
                if meta.input.peek(Token![=]) {
                    meta.value()?.parse::<LitStr>()?;
                }
            } else if meta.path.is_ident("alias") && place != Place::Container {
                meta.value()?.parse::<LitStr>()?;
            } else {
                return Err(meta.error(
                    "`#[derive(Schema)]` does not support this `serde` attribute: the schema \
                     might not say what `serde` reads",
                ));
            }
            Ok(())
        })?;
    }
    Ok(serde)
}

/// The value of `key = "value"`; the form that names each direction is refused.
fn string(meta: &ParseNestedMeta<'_>) -> syn::Result<LitStr> {
    if !meta.input.peek(Token![=]) {
        return Err(meta.error(
            "`#[derive(Schema)]` supports the form `key = \"value\"` only, one name for both \
             directions",
        ));
    }
    meta.value()?.parse()
}
