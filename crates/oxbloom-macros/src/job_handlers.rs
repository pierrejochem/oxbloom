//! `#[job_handlers]` and its `#[job_handler]` methods: `impl AmqpListeners` returning one job
//! listener per method.

use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{quote, quote_spanned};
use syn::meta::ParseNestedMeta;
use syn::spanned::Spanned;
use syn::{Error, FnArg, Ident, ImplItem, ItemImpl, LitInt, ReturnType, Type};

use crate::scheduling::{attrs_of, check_method, is_marker, is_result, type_name};

fn is_handler(attr: &syn::Attribute) -> bool {
    is_marker(attr, "job_handler", "oxbloom_messaging")
}

/// Reads one key of `#[job_handler(..)]`; `concurrency` is the only one.
fn parse_key(
    concurrency: &mut Option<usize>,
    meta: ParseNestedMeta<'_>,
    method: &Ident,
) -> syn::Result<()> {
    if !meta.path.is_ident("concurrency") {
        return Err(meta.error(format!(
            "unknown key on the job handler `{method}`; the only key is `concurrency`, the \
             queue is that of the job type"
        )));
    }
    if concurrency.is_some() {
        return Err(meta.error(format!(
            "`concurrency` is given twice on the job handler `{method}`"
        )));
    }
    let number = meta.value().and_then(|v| v.parse::<LitInt>());
    let number = number.and_then(|n| Ok((n.base10_parse::<usize>()?, n)));
    match number {
        Ok((number, _)) if number >= 1 => {
            *concurrency = Some(number);
            Ok(())
        }
        other => Err(Error::new(
            other.map_or_else(|_| meta.path.span(), |(_, literal)| literal.span()),
            format!(
                "`concurrency` on the job handler `{method}` takes a whole number of at least 1, \
                 e.g. `concurrency = 4`"
            ),
        )),
    }
}

pub(crate) fn expand(args: TokenStream2, mut item: ItemImpl) -> syn::Result<TokenStream2> {
    if !args.is_empty() {
        return Err(Error::new_spanned(
            &args,
            "#[job_handlers] takes no arguments",
        ));
    }
    if let Some((path, _)) = &item.trait_ {
        return Err(Error::new_spanned(
            path,
            "#[job_handlers] requires an inherent impl such as `impl Mailer { .. }`, not a trait \
             impl",
        ));
    }
    let type_name = type_name(&item.self_ty, "job_handlers", "Mailer")?;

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
            if let Some(attr) = attrs_of(it).iter().find(|a| is_handler(a)) {
                push(Error::new_spanned(
                    attr,
                    "#[job_handler] can only be used on methods of a #[job_handlers] impl",
                ));
            }
            continue;
        };
        let (marked, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut f.attrs)
            .into_iter()
            .partition(is_handler);
        f.attrs = kept;
        let Some(attr) = marked.first() else {
            continue;
        };
        if let Some(second) = marked.get(1) {
            push(Error::new_spanned(
                second,
                format!(
                    "the method `{}` has two #[job_handler] attributes; use one per method",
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

/// Checks one `#[job_handler]` method and returns its `Listener` expression.
fn listener(
    type_name: &str,
    attr: &syn::Attribute,
    sig: &syn::Signature,
    this: &Ident,
) -> syn::Result<TokenStream2> {
    let method = &sig.ident;
    let mut concurrency = None;
    match &attr.meta {
        syn::Meta::List(_) => {
            attr.parse_nested_meta(|meta| parse_key(&mut concurrency, meta, method))?;
        }
        syn::Meta::Path(_) => {}
        syn::Meta::NameValue(nv) => {
            return Err(Error::new_spanned(
                nv,
                format!(
                    "#[job_handler] on `{method}` takes its key in parentheses, e.g. \
                     `#[job_handler(concurrency = 4)]`"
                ),
            ));
        }
    }
    let (job, context) = check_signature(sig)?;

    let name = format!("{type_name}::{method}");
    let concurrency = concurrency.map(|n| quote! { .concurrency(#n) });
    let run = Ident::new("__oxbloom_run", Span::mixed_site());
    let received = Ident::new("__oxbloom_job", Span::mixed_site());
    let given = Ident::new("__oxbloom_context", Span::mixed_site());
    // Spanned at the job type, so a type that is not a `Job` is reported where it is written.
    let new = quote_spanned! {job.span()=> ::oxbloom_messaging::amqp::Listener::job::<#job, _, _> };
    let (typed, pass) = match context {
        Some(ty) => {
            let passed = Ident::new("__oxbloom_passed", Span::mixed_site());
            let typed = quote_spanned! {ty.span()=> let #passed: #ty = #given; };
            (Some(typed), Some(quote! { , #passed }))
        }
        None => (None, None),
    };
    let output = match &sig.output {
        ReturnType::Type(_, ty) => ty.span(),
        ReturnType::Default => method.span(),
    };
    // As in `#[amqp_listeners]`: the span of the return type, hygiene included, puts the error
    // of a type that does not fit there.
    let returned = Ident::new("__oxbloom_returned", output);
    let call = quote! { let #returned = #run.#method(#received #pass).await; };
    let result = quote_spanned! {output=>
        ::oxbloom_messaging::__private::IntoHandlerResult::into_handler_result(#returned)
    };
    Ok(quote! {{
        let #run = ::std::sync::Arc::clone(&#this);
        #new(
            #name,
            move |#received: #job, #given: ::oxbloom_messaging::jobs::JobContext| {
                let #run = ::std::sync::Arc::clone(&#run);
                async move {
                    #typed
                    #call
                    #result
                }
            },
        )
        #concurrency
    }})
}

/// A job handler is `async`, takes `&self`, an owned job and optionally the `JobContext`,
/// and returns `Result<(), E>`. Returns the two argument types.
fn check_signature(sig: &syn::Signature) -> syn::Result<(&Type, Option<&Type>)> {
    let method = &sig.ident;
    if sig.asyncness.is_none() {
        return Err(Error::new_spanned(
            sig.fn_token,
            format!("the job handler `{method}` must be `async`"),
        ));
    }
    check_method(sig, "job handler", "container")?;
    let mut types = Vec::new();
    for input in sig.inputs.iter().skip(1) {
        let FnArg::Typed(argument) = input else {
            continue;
        };
        if matches!(*argument.ty, Type::Reference(_)) {
            return Err(Error::new_spanned(
                &argument.ty,
                format!(
                    "the job handler `{method}` takes its arguments by value, not by reference"
                ),
            ));
        }
        types.push(&*argument.ty);
    }
    let arguments = match types[..] {
        [job] => (job, None),
        [job, context] => (job, Some(context)),
        [] => {
            return Err(Error::new(
                method.span(),
                format!(
                    "the job handler `{method}` needs the job as an argument, e.g. \
                     `async fn {method}(&self, job: SendMail)`"
                ),
            ));
        }
        [_, _, extra, ..] => {
            return Err(Error::new_spanned(
                extra,
                format!(
                    "the job handler `{method}` takes at most the job and a `JobContext` \
                     besides `&self`"
                ),
            ));
        }
    };
    let returns_result = matches!(&sig.output, ReturnType::Type(_, ty) if is_result(ty));
    if !returns_result {
        let message =
            format!("the job handler `{method}` must return `Result<(), E>` where `E: Display`");
        return Err(match &sig.output {
            ReturnType::Type(_, ty) => Error::new_spanned(ty, message),
            ReturnType::Default => Error::new(method.span(), message),
        });
    }
    Ok(arguments)
}
