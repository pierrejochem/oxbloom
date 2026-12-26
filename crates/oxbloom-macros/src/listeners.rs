//! What `#[amqp_listeners]` and `#[kafka_listeners]` share: the walk over the impl, the keys
//! both attributes read the same way, the shape of a listener method and the generated handler.

use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{quote, quote_spanned};
use syn::meta::ParseNestedMeta;
use syn::spanned::Spanned;
use syn::{Error, FnArg, Ident, ImplItem, ItemImpl, LitInt, LitStr, ReturnType, Type};

use crate::scheduling::{attrs_of, check_method, is_marker, is_result, type_name};

/// The names in which one side of `oxbloom_messaging` differs from the other.
pub(crate) struct Side {
    /// The method attribute; the impl attribute and the trait method add an `s`.
    pub(crate) marker: &'static str,
    /// The module of `oxbloom_messaging`.
    pub(crate) module: &'static str,
    /// The trait that the impl attribute implements.
    pub(crate) listeners_trait: &'static str,
    /// What a handler receives, and the optional second argument of a method.
    pub(crate) received: &'static str,
    /// The function of `oxbloom_messaging::__private` that decodes its body.
    pub(crate) decode: &'static str,
    /// An example of a key, for an error message.
    pub(crate) example: &'static str,
}

/// Expands the impl attribute of `side`. `listener` checks one marked method, given the type
/// name, its attribute, its signature and the identifier of the `Arc<Self>`, and returns its
/// `Listener` expression.
pub(crate) fn expand(
    side: &Side,
    args: TokenStream2,
    mut item: ItemImpl,
    listener: impl Fn(&str, &syn::Attribute, &syn::Signature, &Ident) -> syn::Result<TokenStream2>,
) -> syn::Result<TokenStream2> {
    let marker = side.marker;
    let attribute = format!("{marker}s");
    if !args.is_empty() {
        return Err(Error::new_spanned(
            &args,
            format!("#[{attribute}] takes no arguments"),
        ));
    }
    if let Some((path, _)) = &item.trait_ {
        return Err(Error::new_spanned(
            path,
            format!(
                "#[{attribute}] requires an inherent impl such as `impl Orders {{ .. }}`, not a \
                 trait impl"
            ),
        ));
    }
    let type_name = type_name(&item.self_ty, &attribute, "Orders")?;
    let is_listener = |attr: &syn::Attribute| is_marker(attr, marker, "oxbloom_messaging");

    let this = Ident::new("__oxbloom_this", Span::mixed_site());
    let listeners_name = Ident::new("__oxbloom_listeners", Span::mixed_site());
    let mut listeners = Vec::new();
    let mut errors: Option<Error> = None;
    let mut push = |error: Error| match &mut errors {
        Some(all) => all.combine(error),
        None => errors = Some(error),
    };
    for it in &mut item.items {
        let ImplItem::Fn(f) = it else {
            if let Some(attr) = attrs_of(it).iter().find(|a| is_listener(a)) {
                push(Error::new_spanned(
                    attr,
                    format!("#[{marker}] can only be used on methods of an #[{attribute}] impl"),
                ));
            }
            continue;
        };
        let (marked, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut f.attrs)
            .into_iter()
            .partition(|a| is_listener(a));
        f.attrs = kept;
        let Some(attr) = marked.first() else {
            continue;
        };
        if let Some(second) = marked.get(1) {
            push(Error::new_spanned(
                second,
                format!(
                    "the method `{}` has two #[{marker}] attributes; use one per method",
                    f.sig.ident
                ),
            ));
            continue;
        }
        // A method that `cfg` removes has no listener either.
        let cfg = f.attrs.iter().filter(|a| a.path().is_ident("cfg"));
        match listener(&type_name, attr, &f.sig, &this) {
            Ok(listener) => listeners.push(quote! {
                #(#cfg)*
                #listeners_name.push(#listener);
            }),
            Err(error) => push(error),
        }
    }
    if let Some(errors) = errors {
        return Err(errors);
    }

    let self_ty = &item.self_ty;
    let (impl_generics, _, where_clause) = item.generics.split_for_impl();
    let module = Ident::new(side.module, Span::call_site());
    let listeners_trait = Ident::new(side.listeners_trait, Span::call_site());
    let returns_listeners = Ident::new(&attribute, Span::call_site());
    Ok(quote! {
        #item

        impl #impl_generics ::oxbloom_messaging::#module::#listeners_trait for #self_ty
            #where_clause
        {
            fn #returns_listeners(
                self: ::std::sync::Arc<Self>,
            ) -> ::std::vec::Vec<::oxbloom_messaging::#module::Listener> {
                let #this = self;
                // Unused when no method is marked.
                #[allow(unused_mut)]
                let mut #listeners_name = ::std::vec::Vec::new();
                #(#listeners)*
                #listeners_name
            }
        }
    })
}

/// Reads the keys of the attribute of `method`, giving each to `parse`.
pub(crate) fn parse_keys(
    side: &Side,
    attr: &syn::Attribute,
    method: &Ident,
    parse: impl FnMut(ParseNestedMeta<'_>) -> syn::Result<()>,
) -> syn::Result<()> {
    let Side {
        marker, example, ..
    } = side;
    match &attr.meta {
        syn::Meta::List(_) => attr.parse_nested_meta(parse),
        syn::Meta::Path(_) => Ok(()),
        syn::Meta::NameValue(nv) => Err(Error::new_spanned(
            nv,
            format!(
                "#[{marker}] on `{method}` takes its keys in parentheses, e.g. \
                 `#[{marker}({example})]`"
            ),
        )),
    }
}

/// The error for a key that is given a second time.
pub(crate) fn twice(key: &Ident, method: &Ident) -> Error {
    Error::new(
        key.span(),
        format!("`{key}` is given twice on the listener `{method}`"),
    )
}

/// The value of the key `concurrency`.
pub(crate) fn concurrency(
    meta: &ParseNestedMeta<'_>,
    key: &Ident,
    method: &Ident,
) -> syn::Result<usize> {
    let number = meta.value().and_then(|v| v.parse::<LitInt>());
    let number = number.and_then(|n| Ok((n.base10_parse::<usize>()?, n)));
    match number {
        Ok((number, _)) if number >= 1 => Ok(number),
        other => Err(Error::new(
            other.map_or_else(|_| key.span(), |(_, literal)| literal.span()),
            format!(
                "`concurrency` on the listener `{method}` takes a whole number of at \
                 least 1, e.g. `concurrency = 4`"
            ),
        )),
    }
}

/// The value of a key that takes a string.
pub(crate) fn string(
    meta: &ParseNestedMeta<'_>,
    key: &Ident,
    method: &Ident,
) -> syn::Result<LitStr> {
    meta.value().and_then(|v| v.parse::<LitStr>()).map_err(|_| {
        Error::new(
            key.span(),
            format!("`{key}` on the listener `{method}` takes a string, e.g. `{key} = \"..\"`"),
        )
    })
}

/// The closure that a `Listener` of `side` calls: it decodes the message, calls `sig` on the
/// shared instance `this` and converts the result.
pub(crate) fn handler(
    side: &Side,
    sig: &syn::Signature,
    this: &Ident,
) -> syn::Result<TokenStream2> {
    let method = &sig.ident;
    let (message, second) = check_signature(side, sig)?;
    let module = Ident::new(side.module, Span::call_site());
    let received_type = Ident::new(side.received, Span::call_site());
    let run = Ident::new("__oxbloom_run", Span::mixed_site());
    let received = Ident::new("__oxbloom_received", Span::mixed_site());
    let decoded = Ident::new("__oxbloom_message", Span::mixed_site());
    // Spanned at the types, so a type that does not fit is reported where it is written.
    let decode_fn = Ident::new(side.decode, message.span());
    let decode = quote_spanned! {message.span()=>
        let #decoded: #message = ::oxbloom_messaging::__private::#decode_fn(&#received)?;
    };
    let (second, pass) = match second {
        Some(ty) => {
            let passed = Ident::new("__oxbloom_passed", Span::mixed_site());
            let mut module = module.clone();
            module.set_span(ty.span());
            let mut received_type = received_type.clone();
            received_type.set_span(ty.span());
            let typed = quote_spanned! {ty.span()=>
                let #passed: #ty =
                    ::oxbloom_messaging::#module::#received_type::clone(&#received);
            };
            (Some(typed), Some(passed))
        }
        None => (None, None),
    };
    let pass = pass.map(|passed| quote! { , #passed });
    let output = match &sig.output {
        ReturnType::Type(_, ty) => ty.span(),
        ReturnType::Default => method.span(),
    };
    // The compiler reports a type that does not fit at this variable, so it has the span of the
    // return type, hygiene included: with the macro's hygiene the error is at the attribute.
    let returned = Ident::new("__oxbloom_returned", output);
    let call = quote! { let #returned = #run.#method(#decoded #pass).await; };
    let result = quote_spanned! {output=>
        ::oxbloom_messaging::__private::IntoHandlerResult::into_handler_result(#returned)
    };
    Ok(quote! {{
        let #run = ::std::sync::Arc::clone(&#this);
        move |#received: ::oxbloom_messaging::#module::#received_type| {
            let #run = ::std::sync::Arc::clone(&#run);
            async move {
                #decode
                #second
                #call
                #result
            }
        }
    }})
}

/// A listener method is `async`, takes `&self`, an owned message and optionally what the
/// handler received, and returns `Result<(), E>`. Returns the two argument types.
fn check_signature<'a>(
    side: &Side,
    sig: &'a syn::Signature,
) -> syn::Result<(&'a Type, Option<&'a Type>)> {
    let method = &sig.ident;
    if sig.asyncness.is_none() {
        return Err(Error::new_spanned(
            sig.fn_token,
            format!("the listener `{method}` must be `async`"),
        ));
    }
    check_method(sig, "listener", "container")?;
    let mut types = Vec::new();
    for input in sig.inputs.iter().skip(1) {
        let FnArg::Typed(argument) = input else {
            continue;
        };
        if matches!(*argument.ty, Type::Reference(_)) {
            return Err(Error::new_spanned(
                &argument.ty,
                format!("the listener `{method}` takes its arguments by value, not by reference"),
            ));
        }
        types.push(&*argument.ty);
    }
    let arguments = match types[..] {
        [message] => (message, None),
        [message, received] => (message, Some(received)),
        [] => {
            return Err(Error::new(
                method.span(),
                format!(
                    "the listener `{method}` needs the message as an argument, e.g. \
                     `async fn {method}(&self, order: Order)`"
                ),
            ));
        }
        [_, _, extra, ..] => {
            return Err(Error::new_spanned(
                extra,
                format!(
                    "the listener `{method}` takes at most the message and a `{}` \
                     besides `&self`",
                    side.received
                ),
            ));
        }
    };
    let returns_result = matches!(&sig.output, ReturnType::Type(_, ty) if is_result(ty));
    if !returns_result {
        let message =
            format!("the listener `{method}` must return `Result<(), E>` where `E: Display`");
        return Err(match &sig.output {
            ReturnType::Type(_, ty) => Error::new_spanned(ty, message),
            ReturnType::Default => Error::new(method.span(), message),
        });
    }
    Ok(arguments)
}
