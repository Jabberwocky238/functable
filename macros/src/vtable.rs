//! `#[vtable]` on a trait: the vtable struct, its `FnSetOf` impl, the trait implemented for the
//! crate's handles (`Obj`, `ObjMut`, `Thin`, `ThinMut`), and batch functions for `Buckets`.

use proc_macro2::{Span, TokenStream, TokenTree};
use quote::{format_ident, quote};
use syn::spanned::Spanned;
use syn::visit_mut::VisitMut;
use syn::{
    Attribute, Error, FnArg, GenericParam, Ident, ItemTrait, Lifetime, LifetimeParam, Pat,
    PatIdent, Result, ReturnType, Signature, TraitItem, TraitItemFn, Type, TypeParamBound,
    WherePredicate,
};

use crate::threads::threads_type;

pub(crate) fn expand(attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut tr = match syn::parse2::<ItemTrait>(item.clone()) {
        Ok(tr) => tr,
        Err(e) => {
            let e = e.to_compile_error();
            return quote!(#item #e);
        }
    };
    if !attr.is_empty() {
        let e = Error::new(attr.span(), "#[vtable] takes no arguments").to_compile_error();
        return quote!(#tr #e);
    }
    match generate(&mut tr) {
        Ok(out) => quote!(#tr #out),
        Err(e) => {
            strip_batch(&mut tr);
            let e = e.to_compile_error();
            quote!(#tr #e)
        }
    }
}

/// One trait method that goes into the vtable.
struct Method {
    ident: Ident,
    /// `&mut self` rather than `&self`.
    mutable: bool,
    /// The receiver's lifetime in the field type: the method's own (`&'a self`) or a fresh one.
    recv: Lifetime,
    /// Lifetimes the field type is generic over (`for<..>`).
    lifetimes: Vec<Lifetime>,
    /// The non-receiver argument types.
    args: Vec<Type>,
    /// The return type, elided lifetimes tied to `recv` (for the field type).
    output: ReturnType,
    /// The return type, as written (for the batch functions).
    output_ty: Option<Type>,
    /// The return type borrows (has a reference or lifetime): needs `T: 'static`.
    borrows: bool,
    batch: bool,
    /// The trait's signature, arguments renamed `a0, a1, ..` (for the impls).
    sig: Signature,
}

fn is_batch(a: &Attribute) -> bool {
    a.path().is_ident("batch")
}

fn strip_batch(tr: &mut ItemTrait) {
    for item in &mut tr.items {
        if let TraitItem::Fn(f) = item {
            f.attrs.retain(|a| !is_batch(a));
        }
    }
}

fn arg_names(n: usize) -> Vec<Ident> {
    (0..n).map(|i| format_ident!("a{}", i)).collect()
}

/// Whether `tokens` mention `word` as an identifier (also inside groups).
fn mentions(tokens: TokenStream, word: &str) -> bool {
    tokens.into_iter().any(|t| match t {
        TokenTree::Ident(i) => i == word,
        TokenTree::Group(g) => mentions(g.stream(), word),
        _ => false,
    })
}

/// Whether `tokens` hold a reference or a lifetime.
fn borrows(tokens: TokenStream) -> bool {
    tokens.into_iter().any(|t| match t {
        TokenTree::Punct(p) => p.as_char() == '&' || p.as_char() == '\'',
        TokenTree::Group(g) => borrows(g.stream()),
        _ => false,
    })
}

/// `where Self: Sized`: the method stays out of the vtable, as it does for `dyn`.
fn sized_only(f: &TraitItemFn) -> bool {
    f.sig.generics.where_clause.as_ref().is_some_and(|w| {
        w.predicates.iter().any(|p| match p {
            WherePredicate::Type(t) => {
                matches!(&t.bounded_ty, Type::Path(p) if p.path.is_ident("Self"))
                    && t.bounds.iter().any(|b| {
                        matches!(b, TypeParamBound::Trait(t) if t.path.is_ident("Sized"))
                    })
            }
            _ => false,
        })
    })
}

/// Ties every elided lifetime of a return type to the receiver's (the method elision rule),
/// leaving nested `fn(..)` / `Fn(..)` types, which have their own elision scope.
struct TieElided<'a>(&'a Lifetime);

impl VisitMut for TieElided<'_> {
    fn visit_type_reference_mut(&mut self, r: &mut syn::TypeReference) {
        if r.lifetime.is_none() {
            r.lifetime = Some(self.0.clone());
        }
        syn::visit_mut::visit_type_reference_mut(self, r);
    }

    fn visit_lifetime_mut(&mut self, l: &mut Lifetime) {
        if l.ident == "_" {
            *l = self.0.clone();
        }
    }

    fn visit_type_bare_fn_mut(&mut self, _: &mut syn::TypeBareFn) {}

    fn visit_parenthesized_generic_arguments_mut(
        &mut self,
        _: &mut syn::ParenthesizedGenericArguments,
    ) {
    }
}

fn method(f: &TraitItemFn) -> Result<Method> {
    let sig = &f.sig;
    let span = sig.ident.span();
    let unsupported = |what: &str| Err(Error::new(span, format!("#[vtable]: {what} methods are not supported")));
    if sig.constness.is_some() {
        return unsupported("`const`");
    }
    if sig.asyncness.is_some() {
        return unsupported("`async`");
    }
    if sig.unsafety.is_some() {
        return unsupported("`unsafe`");
    }
    if sig.abi.is_some() || sig.variadic.is_some() {
        return unsupported("`extern` / variadic");
    }
    if sig.generics.where_clause.is_some() {
        return Err(Error::new(
            span,
            "#[vtable]: a `where` clause is only allowed as `where Self: Sized` (method left out of the vtable)",
        ));
    }
    let mut lifetimes = Vec::new();
    for p in &sig.generics.params {
        match p {
            GenericParam::Lifetime(LifetimeParam { lifetime, bounds, .. }) if bounds.is_empty() => {
                lifetimes.push(lifetime.clone());
            }
            GenericParam::Lifetime(_) => {
                return Err(Error::new(p.span(), "#[vtable]: lifetime bounds on a method are not supported"));
            }
            _ => {
                return Err(Error::new(
                    p.span(),
                    "#[vtable]: a generic method cannot be in a vtable; add `where Self: Sized` and a default body",
                ));
            }
        }
    }

    let mut inputs = sig.inputs.iter();
    let Some(FnArg::Receiver(r)) = inputs.next() else {
        return Err(Error::new(
            span,
            "#[vtable]: a method without `&self` / `&mut self` cannot be in a vtable; add `where Self: Sized` and a default body, or build the table with #[derive(FnSet)]",
        ));
    };
    let Some((_, recv_lt)) = &r.reference else {
        return Err(Error::new(r.span(), "#[vtable]: the receiver must be `&self` or `&mut self`"));
    };
    if r.colon_token.is_some() {
        return Err(Error::new(r.span(), "#[vtable]: the receiver must be `&self` or `&mut self`"));
    }
    let recv = match recv_lt {
        Some(l) => l.clone(),
        None => {
            let l = Lifetime::new("'__functable_self", Span::call_site());
            lifetimes.insert(0, l.clone());
            l
        }
    };

    let mut args = Vec::new();
    for a in inputs {
        let FnArg::Typed(pt) = a else { unreachable!("receiver only comes first") };
        let ty = (*pt.ty).clone();
        let tokens = quote!(#ty);
        if mentions(tokens.clone(), "Self") || mentions(tokens, "impl") {
            return Err(Error::new(pt.ty.span(), "#[vtable]: arguments may not use `Self` or `impl Trait`"));
        }
        args.push(ty);
    }

    let (output, output_ty, borrowing) = match &sig.output {
        ReturnType::Default => (ReturnType::Default, None, false),
        ReturnType::Type(arrow, ty) => {
            let tokens = quote!(#ty);
            if mentions(tokens.clone(), "Self") || mentions(tokens.clone(), "impl") {
                return Err(Error::new(ty.span(), "#[vtable]: the return type may not use `Self` or `impl Trait`"));
            }
            let mut tied = (**ty).clone();
            TieElided(&recv).visit_type_mut(&mut tied);
            (ReturnType::Type(*arrow, Box::new(tied)), Some((**ty).clone()), borrows(tokens))
        }
    };

    let batch = f.attrs.iter().any(is_batch);
    if batch && borrowing {
        return Err(Error::new(span, "#[batch]: the return type may not borrow"));
    }

    // The impls' signature: same as the trait's, arguments named `a0, a1, ..`.
    let mut renamed = sig.clone();
    for (arg, name) in renamed.inputs.iter_mut().skip(1).zip(arg_names(args.len())) {
        if let FnArg::Typed(pt) = arg {
            pt.attrs.clear();
            *pt.pat = Pat::Ident(PatIdent {
                attrs: Vec::new(),
                by_ref: None,
                mutability: None,
                ident: name,
                subpat: None,
            });
        }
    }

    Ok(Method {
        ident: sig.ident.clone(),
        mutable: r.mutability.is_some(),
        recv,
        lifetimes,
        args,
        output,
        output_ty: output_ty.filter(|t| !matches!(t, Type::Tuple(t) if t.elems.is_empty())),
        borrows: borrowing,
        batch,
        sig: renamed,
    })
}

#[allow(clippy::too_many_lines)]
fn generate(tr: &mut ItemTrait) -> Result<TokenStream> {
    let name = tr.ident.clone();
    let vis = tr.vis.clone();
    if !tr.generics.params.is_empty() || tr.generics.where_clause.is_some() {
        return Err(Error::new(tr.generics.span(), "#[vtable]: generic traits are not supported yet"));
    }
    if tr.unsafety.is_some() || tr.auto_token.is_some() {
        return Err(Error::new(name.span(), "#[vtable]: `unsafe` / `auto` traits are not supported"));
    }
    for b in &tr.supertraits {
        let ok = matches!(b, TypeParamBound::Trait(t)
            if t.path.segments.last().is_some_and(|s| s.ident == "Send" || s.ident == "Sync"));
        if !ok {
            return Err(Error::new(
                b.span(),
                "#[vtable]: only `Send` / `Sync` supertraits are supported (they set the vtable's thread constraint)",
            ));
        }
    }

    let mut methods = Vec::new();
    for item in &tr.items {
        match item {
            TraitItem::Fn(f) if sized_only(f) => {
                if f.default.is_none() {
                    return Err(Error::new(
                        f.sig.ident.span(),
                        "#[vtable]: a method left out of the vtable (`where Self: Sized`) needs a default body",
                    ));
                }
                if f.attrs.iter().any(is_batch) {
                    return Err(Error::new(f.sig.ident.span(), "#[batch] on a method left out of the vtable"));
                }
            }
            TraitItem::Fn(f) => methods.push(method(f)?),
            TraitItem::Const(c) if c.default.is_some() => {}
            TraitItem::Const(c) => {
                return Err(Error::new(c.ident.span(), "#[vtable]: an associated const needs a default value"));
            }
            other => {
                return Err(Error::new(other.span(), "#[vtable]: only methods and defaulted consts are supported"));
            }
        }
    }
    strip_batch(tr);

    let vt = format_ident!("{}Vtable", name);
    let batch_trait = format_ident!("{}Batch", name);
    let t = Ident::new("__FunctableT", Span::call_site());
    let threads = threads_type(&tr.supertraits);
    let static_bound = methods.iter().any(|m| m.borrows).then(|| quote!(+ 'static));

    // The struct: one field per method, plus `<m>_batch` for #[batch] methods.
    let mut fields = Vec::new();
    let mut fills = Vec::new();
    for m in &methods {
        let (ident, recv, lts, args, output) = (&m.ident, &m.recv, &m.lifetimes, &m.args, &m.output);
        let names = arg_names(args.len());
        let this_ty = if m.mutable { quote!(::functable::ThisMut<#recv>) } else { quote!(::functable::This<#recv>) };
        fields.push(quote!(#ident: for<#(#lts),*> fn(#this_ty, #(#args),*) #output));
        fills.push(quote! {
            #ident: |this, #(#names),*| <#t as #name>::#ident(unsafe { this.cast::<#t>() }, #(#names),*)
        });

        if m.batch {
            let batch = format_ident!("{}_batch", ident);
            let slice_ty = if m.mutable {
                quote!(::functable::ThisSliceMut<#recv>)
            } else {
                quote!(::functable::ThisSlice<#recv>)
            };
            let iter = if m.mutable { quote!(iter_mut) } else { quote!(iter) };
            if let Some(r) = &m.output_ty {
                fields.push(quote!(#batch: for<#(#lts),*> fn(#slice_ty, #(#args,)* &mut [#r])));
                fills.push(quote! {
                    #batch: |xs, #(#names,)* out| {
                        let xs = unsafe { xs.cast::<#t>() };
                        for (o, x) in out.iter_mut().zip(xs.#iter()) {
                            *o = <#t as #name>::#ident(x, #(#names),*);
                        }
                    }
                });
            } else {
                fields.push(quote!(#batch: for<#(#lts),*> fn(#slice_ty, #(#args),*)));
                fills.push(quote! {
                    #batch: |xs, #(#names),*| {
                        for x in unsafe { xs.cast::<#t>() }.#iter() {
                            <#t as #name>::#ident(x, #(#names),*);
                        }
                    }
                });
            }
        }
    }

    // The trait for the handles. `Obj` / `Thin` lend `&T` only: they implement it when every
    // method takes `&self`.
    let shared_only = methods.iter().all(|m| !m.mutable);
    let forward = |via_shared: TokenStream| {
        methods
            .iter()
            .map(|m| {
                let (sig, ident) = (&m.sig, &m.ident);
                let names = arg_names(m.args.len());
                let body = if m.mutable {
                    quote!({ let v = self.vtable(); (v.#ident)(self.this_mut(), #(#names),*) })
                } else {
                    quote!({ let o = #via_shared; (o.vtable().#ident)(o.this(), #(#names),*) })
                };
                quote!(#[inline] #sig #body)
            })
            .collect::<Vec<_>>()
    };
    let obj_methods = forward(quote!(*self));
    let thin_methods = obj_methods.clone();
    let obj_mut_methods = forward(quote!(self.as_obj()));
    let thin_mut_methods = forward(quote!(self.as_thin()));
    let shared_impls = shared_only.then(|| {
        quote! {
            impl #name for ::functable::Obj<'_, #vt> { #(#obj_methods)* }
            impl #name for ::functable::Thin<'_, #vt> { #(#thin_methods)* }
        }
    });

    // Batch: a trait for `Buckets`, one method per #[batch] method, one indirect call per type.
    let batched: Vec<&Method> = methods.iter().filter(|m| m.batch).collect();
    let batch_items = (!batched.is_empty()).then(|| {
        let decls_and_bodies = batched.iter().map(|m| {
            let ident = &m.ident;
            let batch = format_ident!("{}_batch", ident);
            let names = arg_names(m.args.len());
            let args = &m.args;
            let generics = &m.sig.generics;
            let params = names.iter().zip(args).map(|(n, a)| quote!(#n: #a));
            if m.mutable {
                let decl = quote!(fn #ident #generics(&mut self, #(#params),*));
                let body = quote!({
                    for mut g in self.groups_mut() {
                        let v = g.vtable();
                        (v.#batch)(g.items_mut(), #(#names),*);
                    }
                });
                (decl, body)
            } else if let Some(r) = &m.output_ty {
                let decl = quote!(fn #ident #generics(&self, #(#params,)* out: &mut [#r]));
                let body = quote!({
                    assert_eq!(out.len(), self.len(), "one output slot per value");
                    let mut at = 0;
                    for g in self.groups() {
                        let n = g.len();
                        (g.vtable().#batch)(g.items(), #(#names,)* &mut out[at..at + n]);
                        at += n;
                    }
                });
                (decl, body)
            } else {
                let decl = quote!(fn #ident #generics(&self, #(#params),*));
                let body = quote!({
                    for g in self.groups() {
                        (g.vtable().#batch)(g.items(), #(#names),*);
                    }
                });
                (decl, body)
            }
        });
        let (decls, bodies): (Vec<_>, Vec<_>) = decls_and_bodies.unzip();
        let doc = format!(
            "Batch calls of [`{name}`]'s `#[batch]` methods over a [`Buckets`](::functable::Buckets): one indirect call per type, a monomorphised loop over that type's values. Results come in bucket order. Arguments are passed to every value, so they must be `Copy`."
        );
        quote! {
            #[doc = #doc]
            #vis trait #batch_trait {
                #(#decls;)*
            }
            impl #batch_trait for ::functable::Buckets<#vt> {
                #(#[inline] #decls #bodies)*
            }
        }
    });

    let doc = format!(
        "Vtable of [`{name}`], generated by `#[functable::vtable]`. `Obj<{vt}>`, `ObjMut<{vt}>`, `Thin<{vt}>` and `ThinMut<{vt}>` implement [`{name}`] through it (`Obj` / `Thin` only when every method takes `&self`)."
    );
    Ok(quote! {
        #[doc = #doc]
        #[derive(Clone, Copy)]
        #[allow(clippy::type_complexity)]
        #vis struct #vt {
            #(#fields,)*
        }

        #[automatically_derived]
        impl ::functable::FnSet for #vt {
            type Threads = #threads;
        }

        #[automatically_derived]
        impl<#t: #name #static_bound> ::functable::FnSetOf<#t> for #vt {
            // SAFETY (generated): this vtable is only ever paired with values of `T`.
            const VTABLE: &'static Self = &#vt { #(#fills,)* };
        }

        #shared_impls
        impl #name for ::functable::ObjMut<'_, #vt> { #(#obj_mut_methods)* }
        impl #name for ::functable::ThinMut<'_, #vt> { #(#thin_mut_methods)* }

        #batch_items
    })
}
