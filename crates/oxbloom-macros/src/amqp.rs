//! `#[amqp_listeners]` and its `#[amqp_listener]` methods: `impl AmqpListeners` returning one
//! listener per method.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::meta::ParseNestedMeta;
use syn::{Error, Ident, ItemImpl, LitStr};

use crate::listeners::{self, Side};

const AMQP: Side = Side {
    marker: "amqp_listener",
    module: "amqp",
    listeners_trait: "AmqpListeners",
    received: "Delivery",
    decode: "decode",
    example: "queue = \"orders\"",
};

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
            return Err(listeners::twice(&key, method));
        }
        if name == "concurrency" {
            self.concurrency = Some(listeners::concurrency(&meta, &key, method)?);
            return Ok(());
        }
        let value = listeners::string(&meta, &key, method)?;
        match name.as_str() {
            "queue" => self.queue = Some(value),
            "exchange" => self.exchange = Some((key, value)),
            _ => self.routing_key = Some((key, value)),
        }
        Ok(())
    }
}

pub(crate) fn expand(args: TokenStream2, item: ItemImpl) -> syn::Result<TokenStream2> {
    listeners::expand(&AMQP, args, item, listener)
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
    listeners::parse_keys(&AMQP, attr, method, |meta| args.parse(meta, method))?;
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
    let handler = listeners::handler(&AMQP, sig, this)?;

    let name = format!("{type_name}::{method}");
    let concurrency = args.concurrency.map(|n| quote! { .concurrency(#n) });
    Ok(quote! {
        ::oxbloom_messaging::amqp::Listener::new(#name, #queue, #handler)
            #concurrency
            #binding
    })
}
