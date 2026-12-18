//! `#[derive(FnSet)]`: `impl FnSet` plus the blanket `impl FnSetOf<T>` that fills every field.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::punctuated::Punctuated;
use syn::{
    Attribute, Data, DeriveInput, Error, Expr, Field, Fields, Ident, Result, Token, Type,
    TypeBareFn, TypeParam, TypeParamBound,
};

pub(crate) fn derive(input: TokenStream) -> TokenStream {
    match syn::parse2::<DeriveInput>(input).and_then(|input| expand(&input)) {
        Ok(tokens) => tokens,
        Err(e) => e.to_compile_error(),
    }
}

/// How a field is filled.
enum Fill {
    /// `#[fnset(with = expr)]`: the expression as written.
    With(Expr),
    /// `#[fnset(const = NAME)]`: `|| T::NAME`.
    Const(Ident),
    /// A `fn` field: call `T::method`, first turning a `This` / `ThisMut` argument back into
    /// `&T` / `&mut T`.
    Call { method: Ident, receiver: bool, arity: usize },
}

/// Field-level `#[fnset(..)]`: `with = expr`, `method = name` or `const = NAME`.
#[derive(Default)]
struct FieldArgs {
    with: Option<Expr>,
    method: Option<Ident>,
    konst: Option<Ident>,
}

impl Parse for FieldArgs {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let mut args = FieldArgs::default();
        while !input.is_empty() {
            if input.peek(Token![const]) {
                input.parse::<Token![const]>()?;
                input.parse::<Token![=]>()?;
                args.konst = Some(input.parse()?);
            } else {
                let key: Ident = input.parse()?;
                input.parse::<Token![=]>()?;
                match key.to_string().as_str() {
                    "with" => args.with = Some(input.parse()?),
                    "method" => args.method = Some(input.parse()?),
                    _ => {
                        return Err(Error::new(
                            key.span(),
                            "expected `with = ..`, `method = ..` or `const = ..`",
                        ));
                    }
                }
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        let given = [args.with.is_some(), args.method.is_some(), args.konst.is_some()];
        if given.iter().filter(|&&g| g).count() > 1 {
            return Err(input.error("`with`, `method` and `const` exclude each other"));
        }
        Ok(args)
    }
}

/// Struct-level `#[fnset(..)]`: `T: Bounds` names the parameter; bare `Bounds` means `T`.
struct Param(TypeParam);

impl Parse for Param {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        if input.peek(Ident) && input.peek2(Token![:]) && !input.peek2(Token![::]) {
            return Ok(Param(input.parse()?));
        }
        let bounds = Punctuated::<TypeParamBound, Token![+]>::parse_separated_nonempty(input)?;
        let mut param = TypeParam::from(Ident::new("T", Span::call_site()));
        param.colon_token = Some(Token![:](Span::call_site()));
        param.bounds = bounds;
        Ok(Param(param))
    }
}

fn fnset_attr(attrs: &[Attribute]) -> Option<&Attribute> {
    attrs.iter().find(|a| a.path().is_ident("fnset"))
}

fn expand(input: &DeriveInput) -> Result<TokenStream> {
    let name = &input.ident;
    let Data::Struct(data) = &input.data else {
        return Err(Error::new(name.span(), "FnSet: expected a struct of `fn` pointers"));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(Error::new(name.span(), "FnSet: expected named fields"));
    };

    let (impl_g, ty_g, where_clause) = input.generics.split_for_impl();
    // A struct of `fn` pointers is always `Copy`: derive both here, so one derive is enough.
    let fn_set = quote! {
        #[automatically_derived]
        impl #impl_g ::core::clone::Clone for #name #ty_g #where_clause {
            #[inline]
            fn clone(&self) -> Self {
                *self
            }
        }
        #[automatically_derived]
        impl #impl_g ::core::marker::Copy for #name #ty_g #where_clause {}
        #[automatically_derived]
        impl #impl_g ::functable::FnSet for #name #ty_g #where_clause {}
    };

    // Without `#[fnset(T: Bound)]` only `FnSet` is implemented; `FnSetOf` is left to the user.
    let Some(attr) = fnset_attr(&input.attrs) else {
        return Ok(fn_set);
    };
    let param = attr.parse_args::<Param>()?.0;
    let t = &param.ident;

    let fills = fields
        .named
        .iter()
        .map(|f| field_fill(f).map(|fill| (f.ident.clone().expect("named"), fill)))
        .collect::<Result<Vec<_>>>()?;
    let inits = fills.iter().map(|(field, fill)| {
        let value = match fill {
            Fill::With(e) => quote!(#e),
            Fill::Const(c) => quote!(|| <#t>::#c),
            Fill::Call { method, receiver, arity } => {
                let args: Vec<Ident> = (0..*arity).map(|i| format_ident!("a{}", i)).collect();
                if *receiver {
                    let rest = &args[1..];
                    // SAFETY (generated): this vtable is `FnSetOf<T>`, so it is only ever paired
                    // with a receiver erased from a `T`.
                    quote! {
                        |this, #(#rest),*| <#t>::#method(unsafe { this.cast::<#t>() }, #(#rest),*)
                    }
                } else {
                    // A closure, not the bare path: with a higher-ranked field the trait's
                    // lifetime is then chosen per call instead of once.
                    quote!(|#(#args),*| <#t>::#method(#(#args),*))
                }
            }
        };
        quote!(#field: #value)
    });

    let mut generics = input.generics.clone();
    generics.params.push(syn::GenericParam::Type(param.clone()));
    let (of_impl_g, _, _) = generics.split_for_impl();

    Ok(quote! {
        #fn_set

        #[automatically_derived]

        impl #of_impl_g ::functable::FnSetOf<#t> for #name #ty_g #where_clause {
            const VTABLE: &'static Self = &Self { #(#inits),* };
        }
    })
}

fn field_fill(field: &Field) -> Result<Fill> {
    let args = match fnset_attr(&field.attrs) {
        Some(a) => a.parse_args::<FieldArgs>()?,
        None => FieldArgs::default(),
    };
    if let Some(e) = args.with {
        return Ok(Fill::With(e));
    }
    if let Some(c) = args.konst {
        return Ok(Fill::Const(c));
    }
    let Type::BareFn(f) = &field.ty else {
        return Err(Error::new(
            field.ty.span(),
            "FnSet: a field must be a `fn` pointer, or carry `#[fnset(with = ..)]`",
        ));
    };
    let method = args.method.unwrap_or_else(|| {
        field.ident.clone().unwrap_or_else(|| Ident::new("_", Span::call_site()))
    });
    Ok(Fill::Call { method, receiver: receiver(f), arity: f.inputs.len() })
}

/// Whether the first argument is a `This<'_>` / `ThisMut<'_>` (by last path segment).
fn receiver(f: &TypeBareFn) -> bool {
    let Some(Type::Path(p)) = f.inputs.first().map(|a| &a.ty) else {
        return false;
    };
    p.path.segments.last().is_some_and(|s| s.ident == "This" || s.ident == "ThisMut")
}
