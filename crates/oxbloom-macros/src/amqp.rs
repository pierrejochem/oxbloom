//! `#[amqp_listeners]` and its `#[amqp_listener]` methods: `impl AmqpListeners` returning one
//! listener per method.

use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{quote, quote_spanned};
use syn::meta::ParseNestedMeta;
use syn::spanned::Spanned;
use syn::{Error, FnArg, Ident, ImplItem, ItemImpl, LitInt, LitStr, ReturnType, Type};

use crate::scheduling::{attrs_of, check_method, is_marker, is_result, type_name};

fn is_listener(attr: &syn::Attribute) -> bool {
    is_marker(attr, "amqp_listener", "oxbloom_messaging")
}

/// The arguments of one `#[amqp_listener(..)]` attribute.
#[derive(Default)]
struct Args {
    queue: Option<LitStr>,
    concurrency: Option<usize>,
    /// The key, for the error when `routing_key` is missing, and the value.
    exchange: Option<(Ident, LitStr)>,
    routing_key: Option<(Ident, LitStr)>,
}

impl Args {
    fn parse(&mut self, meta: ParseNestedMeta<'_>, method: &Ident) -> syn::Result<()> {
        let unknown = || {
            format!(
                "unknown key on the listener `{method}`; the keys are `queue`, `concurrency`, \
                 `exchange` and `routing_key`"
            )
        };
        let Some(key) = meta.path.get_ident().cloned() else {
            return Err(meta.error(unknown()));
        };
        let name = key.to_string();
        let given = match name.as_str() {
            "queue" => self.queue.is_some(),
            "concurrency" => self.concurrency.is_some(),
            "exchange" => self.exchange.is_some(),
            "routing_key" => self.routing_key.is_some(),
            _ => return Err(Error::new(key.span(), unknown())),
        };
        if given {
            return Err(Error::new(
                key.span(),
                format!("`{name}` is given twice on the listener `{method}`"),
            ));
        }
        if name == "concurrency" {
            let number = meta.value().and_then(|v| v.parse::<LitInt>());
            let number = number.and_then(|n| Ok((n.base10_parse::<usize>()?, n)));
            return match number {
                Ok((number, _)) if number >= 1 => {
                    self.concurrency = Some(number);
                    Ok(())
                }
                other => Err(Error::new(
                    other.map_or_else(|_| key.span(), |(_, literal)| literal.span()),
                    format!(
                        "`concurrency` on the listener `{method}` takes a whole number of at \
                         least 1, e.g. `concurrency = 4`"
                    ),
                )),
            };
        }
        let value = meta
            .value()
            .and_then(|v| v.parse::<LitStr>())
            .map_err(|_| {
                Error::new(
                    key.span(),
                    format!(
                        "`{name}` on the listener `{method}` takes a string, e.g. `{name} = \"..\"`"
                    ),
                )
            })?;
        match name.as_str() {
            "queue" => self.queue = Some(value),
            "exchange" => self.exchange = Some((key, value)),
            _ => self.routing_key = Some((key, value)),
        }
        Ok(())
    }
}

pub(crate) fn expand(args: TokenStream2, mut item: ItemImpl) -> syn::Result<TokenStream2> {
    if !args.is_empty() {
        return Err(Error::new_spanned(
            &args,
            "#[amqp_listeners] takes no arguments",
        ));
    }
    if let Some((path, _)) = &item.trait_ {
        return Err(Error::new_spanned(
            path,
            "#[amqp_listeners] requires an inherent impl such as `impl Orders { .. }`, not a \
             trait impl",
        ));
    }
    let type_name = type_name(&item.self_ty, "amqp_listeners", "Orders")?;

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
                    "#[amqp_listener] can only be used on methods of an #[amqp_listeners] impl",
                ));
            }
            continue;
        };
        let (marked, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut f.attrs)
            .into_iter()
            .partition(is_listener);
        f.attrs = kept;
        let Some(attr) = marked.first() else {
            continue;
        };
        if let Some(second) = marked.get(1) {
            push(Error::new_spanned(
                second,
                format!(
                    "the method `{}` has two #[amqp_listener] attributes; use one per method",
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
    Ok(quote! {
        #item

        impl #impl_generics ::oxbloom_messaging::amqp::AmqpListeners for #self_ty #where_clause {
            fn amqp_listeners(
                self: ::std::sync::Arc<Self>,
            ) -> ::std::vec::Vec<::oxbloom_messaging::amqp::Listener> {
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

/// Checks one `#[amqp_listener]` method and returns its `Listener` expression.
fn listener(
    type_name: &str,
    attr: &syn::Attribute,
    sig: &syn::Signature,
    this: &Ident,
) -> syn::Result<TokenStream2> {
    let method = &sig.ident;
    let mut args = Args::default();
    match &attr.meta {
        syn::Meta::List(_) => attr.parse_nested_meta(|meta| args.parse(meta, method))?,
        syn::Meta::Path(_) => {}
        syn::Meta::NameValue(nv) => {
            return Err(Error::new_spanned(
                nv,
                format!(
                    "#[amqp_listener] on `{method}` takes its keys in parentheses, e.g. \
                     `#[amqp_listener(queue = \"orders\")]`"
                ),
            ));
        }
    }
    let Some(queue) = &args.queue else {
        return Err(Error::new_spanned(
            attr,
            format!("the listener `{method}` has no queue; add `queue = \"..\"`"),
        ));
    };
    let binding = match (&args.exchange, &args.routing_key) {
        (Some((_, exchange)), Some((_, routing_key))) => {
            Some(quote! { .binding(#exchange, #routing_key) })
        }
        (None, None) => None,
        (Some((given, _)), None) | (None, Some((given, _))) => {
            return Err(Error::new(
                given.span(),
                format!(
                    "the listener `{method}` has only `{given}`; give both `exchange` and \
                     `routing_key`, or neither"
                ),
            ));
        }
    };
    let (message, delivery) = check_signature(sig)?;

    let name = format!("{type_name}::{method}");
    let concurrency = args.concurrency.map(|n| quote! { .concurrency(#n) });
    let run = Ident::new("__oxbloom_run", Span::mixed_site());
    let received = Ident::new("__oxbloom_delivery", Span::mixed_site());
    let decoded = Ident::new("__oxbloom_message", Span::mixed_site());
    // Spanned at the types, so a type that does not fit is reported where it is written.
    let decode = quote_spanned! {message.span()=>
        let #decoded: #message = ::oxbloom_messaging::__private::decode(&#received)?;
    };
    let (second, pass) = match delivery {
        Some(ty) => {
            let passed = Ident::new("__oxbloom_passed", Span::mixed_site());
            let typed = quote_spanned! {ty.span()=>
                let #passed: #ty = ::oxbloom_messaging::amqp::Delivery::clone(&#received);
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
        ::oxbloom_messaging::amqp::Listener::new(
            #name,
            #queue,
            move |#received: ::oxbloom_messaging::amqp::Delivery| {
                let #run = ::std::sync::Arc::clone(&#run);
                async move {
                    #decode
                    #second
                    #call
                    #result
                }
            },
        )
        #concurrency
        #binding
    }})
}

/// A listener method is `async`, takes `&self`, an owned message and optionally the
/// `Delivery`, and returns `Result<(), E>`. Returns the two argument types.
fn check_signature(sig: &syn::Signature) -> syn::Result<(&Type, Option<&Type>)> {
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
        [message, delivery] => (message, Some(delivery)),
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
                    "the listener `{method}` takes at most the message and a `Delivery` \
                     besides `&self`"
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
