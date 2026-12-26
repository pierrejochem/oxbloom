//! `#[derive(Job)]`: `impl Job` with the queue and the attempts of `#[job(..)]`.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{DeriveInput, Error, LitInt, LitStr};

pub(crate) fn expand(input: DeriveInput) -> syn::Result<TokenStream2> {
    let mut queue: Option<LitStr> = None;
    let mut attempts: Option<u32> = None;
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("job")) {
        attr.parse_nested_meta(|meta| {
            let twice = |key| meta.error(format!("`{key}` is given twice in `#[job(..)]`"));
            if meta.path.is_ident("queue") {
                if queue.is_some() {
                    return Err(twice("queue"));
                }
                let value: LitStr = meta.value()?.parse()?;
                let name = value.value();
                if name.is_empty() {
                    return Err(Error::new(value.span(), "`queue` must not be empty"));
                }
                if name.ends_with(".dlq") {
                    return Err(Error::new(
                        value.span(),
                        "`queue` must not end in `.dlq`, the name of a dead-letter queue",
                    ));
                }
                queue = Some(value);
            } else if meta.path.is_ident("attempts") {
                if attempts.is_some() {
                    return Err(twice("attempts"));
                }
                let value: LitInt = meta.value()?.parse()?;
                let number: u32 = value.base10_parse()?;
                if number == 0 {
                    return Err(Error::new(value.span(), "`attempts` must be at least 1"));
                }
                attempts = Some(number);
            } else {
                return Err(
                    meta.error("unknown key in `#[job(..)]`; the keys are `queue` and `attempts`")
                );
            }
            Ok(())
        })?;
    }
    let name = &input.ident;
    let Some(queue) = queue else {
        return Err(Error::new(
            name.span(),
            "a job needs a queue: `#[job(queue = \"..\")]`",
        ));
    };
    // Without the key, the default method of the trait stands.
    let attempts = attempts.map(|number| {
        quote! {
            fn attempts() -> ::core::primitive::u32 {
                #number
            }
        }
    });
    let (impl_generics, type_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        #[automatically_derived]
        impl #impl_generics ::oxbloom_messaging::jobs::Job for #name #type_generics #where_clause {
            fn queue() -> ::std::string::String {
                ::std::string::ToString::to_string(#queue)
            }

            #attempts
        }
    })
}
