//! `#[kafka_listeners]` and its `#[kafka_listener]` methods: `impl KafkaListeners` returning
//! one listener per method.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::meta::ParseNestedMeta;
use syn::{Error, Ident, ItemImpl, LitStr};

use crate::listeners::{self, Side};

const KAFKA: Side = Side {
    marker: "kafka_listener",
    module: "kafka",
    listeners_trait: "KafkaListeners",
    received: "Record",
    decode: "decode_record",
    example: "topic = \"orders\"",
};

/// The arguments of one `#[kafka_listener(..)]` attribute.
#[derive(Default)]
struct Args {
    topic: Option<LitStr>,
    concurrency: Option<usize>,
}

impl Args {
    fn parse(&mut self, meta: ParseNestedMeta<'_>, method: &Ident) -> syn::Result<()> {
        let unknown = || {
            format!(
                "unknown key on the listener `{method}`; the keys are `topic` and `concurrency`"
            )
        };
        let Some(key) = meta.path.get_ident().cloned() else {
            return Err(meta.error(unknown()));
        };
        if key == "topic" {
            if self.topic.is_some() {
                return Err(listeners::twice(&key, method));
            }
            self.topic = Some(listeners::string(&meta, &key, method)?);
        } else if key == "concurrency" {
            if self.concurrency.is_some() {
                return Err(listeners::twice(&key, method));
            }
            self.concurrency = Some(listeners::concurrency(&meta, &key, method)?);
        } else {
            return Err(Error::new(key.span(), unknown()));
        }
        Ok(())
    }
}

pub(crate) fn expand(args: TokenStream2, item: ItemImpl) -> syn::Result<TokenStream2> {
    listeners::expand(&KAFKA, args, item, listener)
}

/// Checks one `#[kafka_listener]` method and returns its `Listener` expression.
fn listener(
    type_name: &str,
    attr: &syn::Attribute,
    sig: &syn::Signature,
    this: &Ident,
) -> syn::Result<TokenStream2> {
    let method = &sig.ident;
    let mut args = Args::default();
    listeners::parse_keys(&KAFKA, attr, method, |meta| args.parse(meta, method))?;
    let Some(topic) = &args.topic else {
        return Err(Error::new_spanned(
            attr,
            format!("the listener `{method}` has no topic; add `topic = \"..\"`"),
        ));
    };
    let handler = listeners::handler(&KAFKA, sig, this)?;

    let name = format!("{type_name}::{method}");
    let concurrency = args.concurrency.map(|n| quote! { .concurrency(#n) });
    Ok(quote! {
        ::oxbloom_messaging::kafka::Listener::new(#name, #topic, #handler)
            #concurrency
    })
}
