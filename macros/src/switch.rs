//! `switch!`: a closed list of types dispatched by position, expanded to a literal `match`.
//!
//! ```text
//! switch!(index, Vtable, [T0, T1, ...], Default, |v| body)  // -> R; any other index: Default
//! switch!(index, Vtable, [T0, T1, ...], |v| body)           // -> Option<R>; any other: None
//! ```
//!
//! Arm `i` binds the closure's parameter to `<Vtable as FnSetOf<Ti>>::OF` and runs the body
//! there, so every call through `v` is a call to a constant: direct, and inlined. The `match`
//! is written out (not reached through recursion and inlining), so the code is exactly what a
//! hand-written `match` gives.

use proc_macro2::{Literal, TokenStream};
use quote::{ToTokens, quote};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Error, Expr, ExprClosure, Result, Token, Type, bracketed};

struct Switch {
    index: Expr,
    vtable: Type,
    types: Vec<Type>,
    default: Option<Type>,
    body: ExprClosure,
}

impl Parse for Switch {
    fn parse(input: ParseStream) -> Result<Self> {
        let index = input.parse()?;
        input.parse::<Token![,]>()?;
        let vtable = input.parse()?;
        input.parse::<Token![,]>()?;
        let list;
        bracketed!(list in input);
        let types = Punctuated::<Type, Token![,]>::parse_terminated(&list)?.into_iter().collect();
        input.parse::<Token![,]>()?;
        let default = if input.peek(Token![|]) || input.peek(Token![move]) {
            None
        } else {
            let t = input.parse()?;
            input.parse::<Token![,]>()?;
            Some(t)
        };
        let body = input.parse()?;
        input.parse::<Option<Token![,]>>()?;
        Ok(Self { index, vtable, types, default, body })
    }
}

pub(crate) fn expand(input: TokenStream) -> TokenStream {
    match syn::parse2::<Switch>(input).and_then(|s| generate(&s)) {
        Ok(t) => t,
        Err(e) => e.to_compile_error(),
    }
}

fn generate(s: &Switch) -> Result<TokenStream> {
    let Switch { index, vtable, types, default, body } = s;
    if body.inputs.len() != 1 {
        return Err(Error::new_spanned(&body.inputs, "switch!: the closure takes one parameter, the vtable"));
    }
    let param = &body.inputs[0];
    let code = &body.body;
    let arm = |t: &Type| quote!({ let #param = <#vtable as ::functable::FnSetOf<#t>>::OF; #code });
    // Unsuffixed: the literals take the index's type (`u8`, `usize`, ...).
    let positions: Vec<Literal> = (0..types.len()).map(Literal::usize_unsuffixed).collect();
    let each = types.iter().map(arm);
    Ok(match default {
        Some(d) => {
            // A listed type that is also the default goes to `_` alone: two identical arms make
            // the optimiser lay the compares out worse (3.6 vs 2.4 ms in benches/dispatch.rs).
            let d_str = d.to_token_stream().to_string();
            let (positions, each): (Vec<_>, Vec<_>) = positions
                .iter()
                .zip(each)
                .zip(types)
                .filter(|(_, t)| t.to_token_stream().to_string() != d_str)
                .map(|(pe, _)| pe)
                .unzip();
            let last = arm(d);
            quote!(match #index { #(#positions => #each,)* _ => #last })
        }
        None => quote! {
            match #index {
                #(#positions => ::core::option::Option::Some(#each),)*
                _ => ::core::option::Option::None,
            }
        },
    })
}
