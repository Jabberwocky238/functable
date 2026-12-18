//! Shared by both macros: the `type Threads` of a set, read off the bounds its types meet.

use proc_macro2::TokenStream;
use quote::quote;
use syn::TypeParamBound;

/// `::functable::Threads<SEND, SYNC>`: `SEND` when a bound is `Send`, `SYNC` when one is `Sync`
/// (matched by last path segment, so `core::marker::Sync` counts too).
pub(crate) fn threads_type<'a>(bounds: impl IntoIterator<Item = &'a TypeParamBound>) -> TokenStream {
    let (mut send, mut sync) = (false, false);
    for b in bounds {
        if let TypeParamBound::Trait(t) = b
            && let Some(last) = t.path.segments.last()
        {
            send |= last.ident == "Send";
            sync |= last.ident == "Sync";
        }
    }
    quote!(::functable::Threads<#send, #sync>)
}
