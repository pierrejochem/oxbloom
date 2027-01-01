//! `#[tool]` on a function and `#[tools]` on an impl: a `Tool` per function.
//!
//! Generated code names only absolute paths (`::oxbloom_ai`, `::core`, `::std`).

use std::collections::HashSet;

use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote, quote_spanned};
use syn::meta::ParseNestedMeta;
use syn::parse::Parser;
use syn::spanned::Spanned;
use syn::{
    Attribute, Error, Expr, FnArg, Ident, ImplItem, ItemFn, ItemImpl, Lit, LitStr, Meta, Pat,
    ReturnType, Signature, Type,
};

use crate::scheduling::{attrs_of, check_method, is_marker, is_result, type_name};

/// What `#[tool(..)]` may give.
#[derive(Default)]
struct Keys {
    name: Option<LitStr>,
    description: Option<LitStr>,
}

impl Keys {
    fn parse(&mut self, meta: ParseNestedMeta<'_>) -> syn::Result<()> {
        let slot = if meta.path.is_ident("name") {
            &mut self.name
        } else if meta.path.is_ident("description") {
            &mut self.description
        } else {
            return Err(meta.error("the keys of `#[tool]` are `name` and `description`"));
        };
        if slot.is_some() {
            return Err(meta.error("this key is given twice"));
        }
        *slot = Some(meta.value()?.parse()?);
        Ok(())
    }
}

/// One parameter of the function: a field of the arguments.
struct Parameter {
    docs: Vec<Attribute>,
    name: Ident,
    ty: Type,
}

/// A function that can be a tool.
struct Described {
    name: String,
    description: String,
    parameters: Vec<Parameter>,
}

impl Described {
    /// The expression of the `Tool`. `closure` turns the type of the arguments and the values of
    /// its fields into the handler.
    fn tool(&self, closure: impl FnOnce(TokenStream2) -> TokenStream2) -> TokenStream2 {
        let Self {
            name, description, ..
        } = self;
        let fields = self.parameters.iter().map(|p| {
            let Parameter { docs, name, ty } = p;
            quote_spanned!(ty.span()=> #(#docs)* #name: #ty,)
        });
        let args = Ident::new("__oxbloom_args", Span::mixed_site());
        let values = self.parameters.iter().map(|p| {
            let name = &p.name;
            quote!(#args.#name)
        });
        let handler = closure(quote!(#(#values),*));
        quote! {{
            #[derive(::oxbloom_ai::Schema, ::oxbloom_ai::__private::serde::Deserialize)]
            #[serde(crate = "::oxbloom_ai::__private::serde", deny_unknown_fields)]
            #[allow(non_snake_case)]
            struct __OxbloomArgs {
                #(#fields)*
            }
            let handler = move |#args: __OxbloomArgs| {
                let _ = &#args;
                #handler
            };
            ::oxbloom_ai::Tool::new(#name, #description, handler)
        }}
    }
}

/// Checks one function and takes the doc comments off its parameters, which the compiler would
/// refuse. `attr` is where errors about the whole function point to.
fn describe(
    keys: Keys,
    attrs: &[Attribute],
    sig: &mut Signature,
    attr: Span,
) -> syn::Result<Described> {
    let mut parameters = Vec::new();
    let mut errors: Vec<Error> = Vec::new();
    for input in &mut sig.inputs {
        let FnArg::Typed(input) = input else { continue };
        let (docs, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut input.attrs)
            .into_iter()
            .partition(|a| a.path().is_ident("doc"));
        input.attrs = kept;
        if let Some(cfg) = input.attrs.iter().find(|a| a.path().is_ident("cfg")) {
            errors.push(Error::new_spanned(
                cfg,
                "a parameter of a tool cannot have `#[cfg]`",
            ));
        }
        let Pat::Ident(pattern) = &*input.pat else {
            errors.push(Error::new_spanned(
                &input.pat,
                "a parameter of a tool needs a name, which the model reads",
            ));
            continue;
        };
        if matches!(&*input.ty, Type::Reference(_) | Type::ImplTrait(_)) {
            errors.push(Error::new_spanned(
                &input.ty,
                "a parameter of a tool needs an owned, concrete type, such as `String`",
            ));
            continue;
        }
        parameters.push(Parameter {
            docs,
            name: pattern.ident.clone(),
            ty: (*input.ty).clone(),
        });
    }
    if let Some(error) = errors.into_iter().next() {
        return Err(error);
    }
    if sig.asyncness.is_none() {
        return Err(Error::new(
            sig.ident.span(),
            "a tool has to be an `async fn`",
        ));
    }
    if !sig.generics.params.is_empty() || sig.generics.where_clause.is_some() {
        return Err(Error::new_spanned(
            &sig.generics,
            "a tool cannot be generic",
        ));
    }
    if !matches!(&sig.output, ReturnType::Type(_, ty) if is_result(ty)) {
        return Err(Error::new(
            sig.ident.span(),
            "a tool has to return `Result<.., ..>`",
        ));
    }

    let (name, at) = match &keys.name {
        Some(name) => (name.value(), name.span()),
        None => {
            let name = sig.ident.to_string();
            let name = name.strip_prefix("r#").unwrap_or(&name).to_owned();
            (name, sig.ident.span())
        }
    };
    let allowed = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    if !(1..=64).contains(&name.len()) || !name.bytes().all(allowed) {
        return Err(Error::new(
            at,
            "the name of a tool is 1 to 64 of `a-z`, `A-Z`, `0-9`, `_` and `-`",
        ));
    }
    let description = match &keys.description {
        Some(description) => description.value(),
        None => doc_text(attrs),
    };
    if description.trim().is_empty() {
        return Err(Error::new(
            attr,
            "a tool needs a doc comment or `description = \"..\"`: the model reads it",
        ));
    }
    Ok(Described {
        name,
        description,
        parameters,
    })
}

/// The doc comment in `attrs`.
fn doc_text(attrs: &[Attribute]) -> String {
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
    lines.join("\n").trim().to_owned()
}

/// `#[tool]` on a free function. The function always stays, so that a mistake is one error.
pub(crate) fn expand_function(args: TokenStream2, mut item: ItemFn) -> TokenStream2 {
    let described = function(args, &mut item);
    match described {
        Ok(tool) => quote!(#item #tool),
        Err(error) => {
            let error = error.into_compile_error();
            quote!(#error #item)
        }
    }
}

/// The function `<name>_tool` that goes beside `item`.
fn function(args: TokenStream2, item: &mut ItemFn) -> syn::Result<TokenStream2> {
    let receiver = item.sig.receiver().map(Spanned::span);
    let mut keys = Keys::default();
    let parsed = syn::meta::parser(|meta| keys.parse(meta)).parse2(args);
    // The parameters lose their doc comments whatever else is wrong.
    let described = describe(keys, &item.attrs, &mut item.sig, Span::call_site());
    if let Some(receiver) = receiver {
        return Err(Error::new(
            receiver,
            "#[tool] on a method is only valid inside a #[tools] impl block",
        ));
    }
    parsed?;
    let described = described?;
    let function = &item.sig.ident;
    let plain = function.to_string();
    let plain = plain.strip_prefix("r#").unwrap_or(&plain);
    let constructor = format_ident!("{plain}_tool", span = function.span());
    let tool = described.tool(|values| quote!(#function(#values)));
    let visibility = &item.vis;
    let cfgs = item.attrs.iter().filter(|a| a.path().is_ident("cfg"));
    let doc = format!("The tool of [`{plain}`].");
    Ok(quote! {
        #(#cfgs)*
        #[doc = #doc]
        #visibility fn #constructor() -> ::oxbloom_ai::Tool #tool
    })
}

fn is_tool(attr: &Attribute) -> bool {
    is_marker(attr, "tool", "oxbloom_ai")
}

/// `#[tools]` on an inherent impl. The impl always stays, without the markers, so that a mistake
/// is one error.
pub(crate) fn expand_impl(args: TokenStream2, mut item: ItemImpl) -> TokenStream2 {
    match methods(args, &mut item) {
        Ok(tools) => quote!(#item #tools),
        Err(error) => {
            let error = error.into_compile_error();
            quote!(#error #item)
        }
    }
}

/// `impl Tools` for the type, with one tool per marked method.
fn methods(args: TokenStream2, item: &mut ItemImpl) -> syn::Result<TokenStream2> {
    let this = Ident::new("__oxbloom_this", Span::mixed_site());
    let list = Ident::new("__oxbloom_tools", Span::mixed_site());
    let mut pushes = Vec::new();
    let mut names = HashSet::new();
    let mut errors: Vec<Error> = Vec::new();
    for it in &mut item.items {
        let ImplItem::Fn(method) = it else {
            if let Some(attr) = attrs_of(it).iter().find(|a| is_tool(a)) {
                errors.push(Error::new_spanned(
                    attr,
                    "#[tool] can only be used on methods of a #[tools] impl",
                ));
            }
            strip(it);
            continue;
        };
        let (marked, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut method.attrs)
            .into_iter()
            .partition(is_tool);
        method.attrs = kept;
        let Some(attr) = marked.first() else {
            continue;
        };
        if let Some(second) = marked.get(1) {
            errors.push(Error::new_spanned(second, "one #[tool] per method"));
        }
        let mut keys = Keys::default();
        let parsed = match &attr.meta {
            Meta::List(_) => attr.parse_nested_meta(|meta| keys.parse(meta)),
            _ => Ok(()),
        };
        let receiver = check_method(&method.sig, "tool", "loop");
        let described = describe(keys, &method.attrs, &mut method.sig, attr.span());
        let described = receiver.and(parsed).and(described);
        let described = match described {
            Ok(described) => described,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        let cfgs: Vec<_> = method
            .attrs
            .iter()
            .filter(|a| a.path().is_ident("cfg"))
            .collect();
        // Two methods under different `cfg`s may share a name; `ToolLoop` checks again.
        if cfgs.is_empty() && !names.insert(described.name.clone()) {
            errors.push(Error::new(
                method.sig.ident.span(),
                format!("two tools are named `{}`", described.name),
            ));
        }
        let function = &method.sig.ident;
        let run = Ident::new("__oxbloom_run", Span::mixed_site());
        // `<Self>::f(&run)`: `run.f()` would find the methods of `Arc` first.
        let tool = described.tool(|values| {
            quote! {
                let #run = ::std::sync::Arc::clone(&#this);
                async move { <Self>::#function(&#run, #values).await }
            }
        });
        pushes.push(quote! {
            #(#cfgs)*
            #list.push({
                let #this = ::std::sync::Arc::clone(&#this);
                #tool
            });
        });
    }
    if !args.is_empty() {
        return Err(Error::new_spanned(&args, "#[tools] takes no arguments"));
    }
    if let Some((path, _)) = &item.trait_ {
        return Err(Error::new_spanned(
            path,
            "#[tools] requires an inherent impl such as `impl Weather { .. }`, not a trait impl",
        ));
    }
    if let Some(error) = errors.into_iter().next() {
        return Err(error);
    }
    type_name(&item.self_ty, "tools", "Weather")?;
    let self_ty = &item.self_ty;
    let (impl_generics, _, where_clause) = item.generics.split_for_impl();
    Ok(quote! {
        impl #impl_generics ::oxbloom_ai::Tools for #self_ty #where_clause {
            fn tools(
                self: ::std::sync::Arc<Self>,
            ) -> ::std::vec::Vec<::oxbloom_ai::Tool> {
                let #this = self;
                let mut #list = ::std::vec::Vec::new();
                #(#pushes)*
                #list
            }
        }
    })
}

/// Takes the marker off an item that is not a method.
fn strip(item: &mut ImplItem) {
    let attrs = match item {
        ImplItem::Const(c) => &mut c.attrs,
        ImplItem::Type(t) => &mut t.attrs,
        ImplItem::Macro(m) => &mut m.attrs,
        _ => return,
    };
    attrs.retain(|a| !is_tool(a));
}
