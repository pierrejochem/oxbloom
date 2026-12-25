//! `#[cacheable(..)]` and `#[cache_evict(..)]`.
//!
//! On a plain method the attribute macros rewrite the body themselves ([`expand`]). On a method
//! secured by `#[method_security]` they must not: the `impl`-level macro expands first, so they
//! would put the cache outside its checks. `method_security` therefore takes the attributes off
//! ([`take`]) and rewrites the body with [`rewrite`] before it adds the checks. A cache attribute
//! it could not recognize (written through `cfg_attr` or a renamed import) finds the marker
//! [`SECURED`] in the body and is a compile error.

use proc_macro2::{Span, TokenStream as TokenStream2, TokenTree};
use quote::{ToTokens, quote, quote_spanned};
use syn::meta::ParseNestedMeta;
use syn::parse::Parser;
use syn::spanned::Spanned;
use syn::{Attribute, Error, Expr, Ident, ImplItemFn, Meta, ReturnType, Token};

use crate::retryable::{contains_impl, is_result, output_pin};

/// The local variable with the security context in the code of `#[method_security]`; the cache
/// macros refuse a body that contains it.
pub(crate) const SECURED: &str = "__oxbloom_secured_context";
/// Local variables of the generated code that show which cache attribute rewrote a body.
const CACHED: &str = "__oxbloom_cacheable";
const EVICTING: &str = "__oxbloom_cache_evict";

/// One of the two attributes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Cacheable,
    CacheEvict,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Cacheable => "cacheable",
            Kind::CacheEvict => "cache_evict",
        }
    }

    /// What the arguments look like, for error messages.
    fn usage(self) -> &'static str {
        match self {
            Kind::Cacheable => "`#[cacheable(cache = self.users, key = id)]`",
            Kind::CacheEvict => {
                "`#[cache_evict(cache = self.users, key = id)]` or \
                 `#[cache_evict(cache = self.users, all_entries)]`"
            }
        }
    }

    /// The attribute `attr` is, when it is one (also with the prefix `oxbloom_cache::` or
    /// `oxbloom_macros::`).
    fn of(attr: &Attribute) -> Option<Kind> {
        let segments = &attr.path().segments;
        let prefix_ok = match segments.len() {
            1 => true,
            2 => segments[0].ident == "oxbloom_cache" || segments[0].ident == "oxbloom_macros",
            _ => false,
        };
        let last = &segments.last()?.ident;
        [Kind::Cacheable, Kind::CacheEvict]
            .into_iter()
            .find(|kind| prefix_ok && last == kind.name())
    }
}

/// The arguments of one attribute.
#[derive(Default)]
struct Args {
    cache: Option<Expr>,
    key: Option<Expr>,
    all_entries: Option<Span>,
}

impl Args {
    /// Parses and checks the arguments; `at` is the place of the attribute.
    fn parse(kind: Kind, tokens: TokenStream2, at: &TokenStream2) -> syn::Result<Self> {
        let mut args = Self::default();
        syn::meta::parser(|meta| args.argument(kind, &meta)).parse2(tokens)?;
        let name = kind.name();
        if args.cache.is_none() {
            return Err(Error::new_spanned(
                at,
                format!("#[{name}] needs `cache`, e.g. {}", kind.usage()),
            ));
        }
        match (&args.key, args.all_entries) {
            (None, None) => Err(Error::new_spanned(
                at,
                format!(
                    "#[{name}] needs `key`, because there is no default key; e.g. {}",
                    kind.usage()
                ),
            )),
            (Some(_), Some(span)) => Err(Error::new(
                span,
                "#[cache_evict] takes `key` or `all_entries`, not both",
            )),
            _ => Ok(args),
        }
    }

    fn argument(&mut self, kind: Kind, meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
        let name = kind.name();
        let argument = meta
            .path
            .get_ident()
            .map(Ident::to_string)
            .unwrap_or_default();
        let slot = match argument.as_str() {
            "cache" => &mut self.cache,
            "key" => &mut self.key,
            "all_entries" if kind == Kind::CacheEvict => {
                if self.all_entries.replace(meta.path.span()).is_some() {
                    return Err(meta.error("`all_entries` is given twice"));
                }
                return Ok(());
            }
            _ => {
                return Err(meta.error(format!(
                    "unknown argument of #[{name}]; write {}",
                    kind.usage()
                )));
            }
        };
        if slot.is_some() {
            return Err(meta.error(format!("`{argument}` is given twice")));
        }
        *slot = Some(meta.value()?.parse()?);
        Ok(())
    }
}

/// Expands an attribute that stands on its own, so not one `method_security` took.
pub(crate) fn expand(kind: Kind, args: TokenStream2, input: TokenStream2) -> TokenStream2 {
    // The call site of an attribute macro is the attribute itself.
    let at = &quote_spanned!(Span::call_site()=> #);
    let name = kind.name();
    let Ok(mut item) = syn::parse2::<ImplItemFn>(input.clone()) else {
        let error = Error::new_spanned(
            at,
            format!("#[{name}] can only be used on an `async fn` that returns a `Result`"),
        )
        .into_compile_error();
        return quote!(#error #input);
    };
    let result = check_marker(kind, at, &item)
        .and_then(|()| {
            let others = item.attrs.iter().filter_map(Kind::of);
            check_together(std::iter::once(kind).chain(others), at, &item.sig.ident)
        })
        .and_then(|()| rewrite(kind, args, at, &mut item));
    let error = result.err().map(|error| {
        // Without the other cache attributes, so this error is the only one.
        take(&mut item);
        error.into_compile_error()
    });
    quote!(#error #item)
}

/// Takes the cache attributes off a method, in the order in which they would expand. The body
/// names each of them, so their imports are not reported as unused.
pub(crate) fn take(f: &mut ImplItemFn) -> Vec<Attribute> {
    let (ours, kept): (Vec<_>, _) = std::mem::take(&mut f.attrs)
        .into_iter()
        .partition(|attr| Kind::of(attr).is_some());
    f.attrs = kept;
    let uses = ours.iter().map(|attr| {
        let path = attr.path();
        syn::parse_quote!(
            #[allow(unused_imports)]
            use #path as _;
        )
    });
    f.block.stmts.splice(0..0, uses);
    ours
}

/// What the security attributes of a method mean for its cache attributes.
#[derive(Default)]
pub(crate) struct Security<'a> {
    /// The parameter `#[pre_filter]` filters.
    pub(crate) filtered: Option<&'a Ident>,
    /// The method has `#[post_authorize]`.
    pub(crate) post_authorize: bool,
}

/// Applies the attributes that [`take`] took to the body, before the checks are added.
pub(crate) fn rewrite_secured(
    attrs: Vec<Attribute>,
    security: &Security<'_>,
    f: &mut ImplItemFn,
) -> syn::Result<()> {
    let Some(first) = attrs.first() else {
        return Ok(());
    };
    check_together(
        attrs.iter().filter_map(Kind::of),
        &first.to_token_stream(),
        &f.sig.ident,
    )?;
    for attr in attrs {
        let Some(kind) = Kind::of(&attr) else {
            continue;
        };
        let at = &attr.to_token_stream();
        let args = match attr.meta {
            Meta::Path(_) => TokenStream2::new(),
            Meta::List(list) => list.tokens,
            Meta::NameValue(_) => {
                return Err(Error::new_spanned(
                    at,
                    format!("#[{}] is written as {}", kind.name(), kind.usage()),
                ));
            }
        };
        match kind {
            Kind::Cacheable => {
                if let Some(filtered) = security.filtered {
                    check_filtered_key(&args, at, filtered)?;
                }
            }
            // The body, and with it the change that makes an entry stale, has run when the rule
            // denies: an eviction would let a denied caller evict, none would leave the entry.
            Kind::CacheEvict if security.post_authorize => {
                return Err(Error::new_spanned(
                    at,
                    format!(
                        "the method `{}` cannot have both #[cache_evict] and #[post_authorize]: \
                         a denied caller must not evict, but the body has already run when the \
                         rule is checked; use #[pre_authorize]",
                        f.sig.ident
                    ),
                ));
            }
            Kind::CacheEvict => {}
        }
        rewrite(kind, args, at, f)?;
    }
    Ok(())
}

/// The value of a method with `#[pre_filter]` depends on what the filter left for this caller, so
/// the key must hold the whole filtered parameter: as the key, or as a part of a tuple.
fn check_filtered_key(args: &TokenStream2, at: &TokenStream2, filtered: &Ident) -> syn::Result<()> {
    fn holds(key: &Expr, name: &Ident) -> bool {
        match key {
            Expr::Path(p) => p.path.is_ident(name),
            Expr::Reference(r) => holds(&r.expr, name),
            Expr::Paren(p) => holds(&p.expr, name),
            Expr::Group(g) => holds(&g.expr, name),
            Expr::Tuple(t) => t.elems.iter().any(|part| holds(part, name)),
            _ => false,
        }
    }
    let args = Args::parse(Kind::Cacheable, args.clone(), at)?;
    match args.key {
        Some(key) if !holds(&key, filtered) => Err(Error::new_spanned(
            key,
            format!(
                "`{filtered}` is filtered for each caller by #[pre_filter], so the key must hold \
                 it, or one caller would get the value of another; write `key = {filtered}` or a \
                 tuple with `{filtered}` as a part"
            ),
        )),
        _ => Ok(()),
    }
}

/// Rejects `cacheable` together with any other cache attribute. Several `cache_evict` are fine.
fn check_together(
    kinds: impl Iterator<Item = Kind>,
    at: &TokenStream2,
    method: &Ident,
) -> syn::Result<()> {
    let kinds: Vec<Kind> = kinds.collect();
    if kinds.len() < 2 || !kinds.contains(&Kind::Cacheable) {
        return Ok(());
    }
    Err(Error::new_spanned(at, together(method)))
}

fn together(method: &Ident) -> String {
    format!(
        "the method `{method}` can have a single #[cacheable], or any number of #[cache_evict] \
         without one, because a hit would skip the eviction"
    )
}

/// Rejects a body that another macro already rewrote in a way that this one must stay inside of.
fn check_marker(kind: Kind, at: &TokenStream2, f: &ImplItemFn) -> syn::Result<()> {
    let body = f.block.to_token_stream();
    let name = kind.name();
    let method = &f.sig.ident;
    if mentions(body.clone(), SECURED) {
        return Err(Error::new_spanned(
            at,
            format!(
                "#[method_security] secured the method `{method}` without seeing this attribute, \
                 so the cache would be outside the authorization checks; write it directly on \
                 the method as `#[{name}(..)]` or `#[oxbloom_cache::{name}(..)]`, without \
                 `cfg_attr` and without a renamed import"
            ),
        ));
    }
    if mentions(body.clone(), CACHED) || (kind == Kind::Cacheable && mentions(body, EVICTING)) {
        return Err(Error::new_spanned(at, together(method)));
    }
    Ok(())
}

/// Whether the tokens contain the identifier `name`, also inside groups.
fn mentions(tokens: TokenStream2, name: &str) -> bool {
    tokens.into_iter().any(|tree| match tree {
        TokenTree::Ident(ident) => ident == name,
        TokenTree::Group(group) => mentions(group.stream(), name),
        _ => false,
    })
}

/// Puts the cache logic around the body of `f`.
///
/// The body moves into an `async` block, so `return` and `?` leave only the body. The cache is
/// cloned and the key serialized in a statement of their own before it: nothing borrows from a
/// parameter or `self` while the body runs, and no key is held across an `await`.
fn rewrite(
    kind: Kind,
    args: TokenStream2,
    at: &TokenStream2,
    f: &mut ImplItemFn,
) -> syn::Result<()> {
    let args = Args::parse(kind, args, at)?;
    let ret = check_signature(kind, f)?;
    // Errors about the type of the value point at the declared return type.
    let span = Span::mixed_site().located_at(ret);
    let pin = output_pin(&f.sig.output, &quote!(::oxbloom_cache::__private::never));
    let stmts = &f.block.stmts;
    let body = quote!(async { #pin #(#stmts)* });
    let cache = args.cache.map(reference);
    let key = args.key.map(borrowed);
    let private = quote!(::oxbloom_cache::__private);
    f.block = match kind {
        Kind::Cacheable => {
            let load = Ident::new(CACHED, Span::mixed_site());
            let run = quote_spanned!(span=> #load.run);
            syn::parse_quote!({
                let #load = #private::Load::new(#cache, #key);
                #run(#body).await
            })
        }
        Kind::CacheEvict => {
            let eviction = Ident::new(EVICTING, Span::mixed_site());
            let result = Ident::new("__result", Span::mixed_site());
            let new = match key {
                Some(key) => quote!(#private::Eviction::of_key(#cache, #key)),
                None => quote!(#private::Eviction::of_all(#cache)),
            };
            syn::parse_quote!({
                let #eviction = #new;
                let #result = #body.await;
                #eviction.run().await;
                #result
            })
        }
    };
    Ok(())
}

/// The key as a reference. The parts of a tuple or an array are borrowed one by one, so
/// `key = (tenant, id)` does not move `tenant` out of reach of the body. A reference serializes
/// like the value itself.
fn borrowed(key: Expr) -> Expr {
    match key {
        Expr::Paren(p) if p.attrs.is_empty() => borrowed(*p.expr),
        Expr::Group(g) if g.attrs.is_empty() => borrowed(*g.expr),
        Expr::Tuple(mut t) => {
            t.elems = t.elems.into_iter().map(borrowed).collect();
            if t.elems.len() == 1 {
                // Without the comma it would be a parenthesized expression.
                t.elems.push_punct(<Token![,]>::default());
            }
            reference(Expr::Tuple(t))
        }
        Expr::Array(mut a) => {
            a.elems = a.elems.into_iter().map(borrowed).collect();
            reference(Expr::Array(a))
        }
        other => reference(other),
    }
}

/// `&expr`; syn adds parentheses where the operand needs them.
fn reference(expr: Expr) -> Expr {
    Expr::Reference(syn::ExprReference {
        attrs: Vec::new(),
        and_token: Token![&](Span::mixed_site()),
        mutability: None,
        expr: Box::new(expr),
    })
}

/// Checks for an `async` method with a written out `Result` and returns the span of that type.
fn check_signature(kind: Kind, f: &ImplItemFn) -> syn::Result<Span> {
    let name = kind.name();
    let method = &f.sig.ident;
    if f.sig.asyncness.is_none() {
        return Err(Error::new(
            f.sig.fn_token.span,
            format!("the method `{method}` has #[{name}], so it must be `async`"),
        ));
    }
    let message = format!("the method `{method}` has #[{name}], so it must return `Result<T, E>`");
    match &f.sig.output {
        ReturnType::Default => Err(Error::new(method.span(), message)),
        ReturnType::Type(_, ty) if !is_result(ty) => Err(Error::new_spanned(ty, message)),
        ReturnType::Type(_, ty) if contains_impl(quote!(#ty)) => Err(Error::new_spanned(
            ty,
            format!(
                "the method `{method}` has #[{name}], so its return type must be written out: \
                 the body moves into an `async` block of that type, which cannot be `impl Trait`"
            ),
        )),
        ReturnType::Type(_, ty) => Ok(ty.span()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(expr: Expr) -> String {
        borrowed(expr).to_token_stream().to_string()
    }

    #[test]
    fn the_parts_of_a_key_are_borrowed() {
        assert_eq!(key(syn::parse_quote!(id)), "& id");
        assert_eq!(key(syn::parse_quote!((id))), "& id");
        assert_eq!(key(syn::parse_quote!(a + 1)), "& (a + 1)");
        assert_eq!(
            key(syn::parse_quote!((a, (b, c)))),
            "& (& a , & (& b , & c))"
        );
        assert_eq!(key(syn::parse_quote!((a,))), "& (& a ,)");
        assert_eq!(key(syn::parse_quote!([a, b])), "& [& a , & b]");
    }

    #[test]
    fn a_filtered_parameter_must_be_a_whole_part_of_the_key() {
        let ids = Ident::new("ids", Span::call_site());
        let check = |key: TokenStream2| {
            check_filtered_key(&quote!(cache = c, key = #key), &quote!(x), &ids).is_ok()
        };
        for good in [quote!(ids), quote!(&ids), quote!((1, (&ids, 2)))] {
            assert!(check(good.clone()), "{good}");
        }
        for bad in [
            quote!(1),
            quote!(ids.len()),
            quote!((1, ids[0])),
            quote!(other::ids),
            quote!({
                let ids = 1;
                ids
            }),
        ] {
            assert!(!check(bad.clone()), "{bad}");
        }
    }

    #[test]
    fn only_the_known_paths_are_taken() {
        let mut f: ImplItemFn = syn::parse_quote! {
            #[cacheable(a)]
            #[inline]
            #[oxbloom_cache::cache_evict(b)]
            #[::oxbloom_macros::cache_evict(c)]
            #[other::cacheable(d)]
            async fn f() {}
        };
        assert_eq!(take(&mut f).len(), 3);
        assert_eq!(f.attrs.len(), 2);
    }
}
