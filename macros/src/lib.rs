//! Derive macros for `functable`. Use them through the main crate: `functable::FnSet`.

mod fn_set;

/// See `functable::FnSet`.
#[proc_macro_derive(FnSet, attributes(fnset))]
pub fn derive_fn_set(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    fn_set::derive(input.into()).into()
}
