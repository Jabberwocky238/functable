//! Function pointers as plain data: hand-written vtables, jump tables, keyed tables.
//!
//! When the code to run is chosen at run time (a name read from a file, an opcode in a byte
//! stream) but every candidate is a type known at compile time, something must turn "this key"
//! into "that type's code". `dyn Trait` does it with a vtable the compiler writes; this crate
//! lets the caller write the vtable, so it can hold exactly the functions wanted, be stored by
//! value, indexed densely, or put in front of the object like a C++ `vptr`.
//!
//! | piece | what it is |
//! |---|---|
//! | [`FnSet`] | the vtable: a `Copy` struct whose fields are `fn` pointers |
//! | [`FnSetOf<T>`] | how to fill it for `T`, as a constant: no allocation, no `static` |
//! | [`This`] / [`ThisMut`] | the erased receiver a vtable function gets |
//! | [`Obj`] / [`ObjMut`] | fat pointer: `(data, &vtable)`, a hand-made `&dyn` |
//! | [`Virtual`] / [`Thin`] / [`ThinMut`] | vtable pointer stored before the value; one-word handle |
//! | [`TypeList`] / [`TypeRow`] / [`types!`] | a compile-time list of types, turned into vtables |
//! | [`JumpTable`] | dense `[V; N]`, built at compile time; `u8` lookup without bounds check |
//! | [`FnTable`] / [`Slot`] (`alloc`) | registry keyed by `K`, with stable slots for hot paths |
//!
//! ```
//! use functable::{FnSet, FnSetOf, Obj, This};
//!
//! trait Shape { fn area(&self) -> f64; }
//! struct Square(f64);
//! impl Shape for Square { fn area(&self) -> f64 { self.0 * self.0 } }
//!
//! #[derive(Clone, Copy)]
//! struct ShapeFns { area: fn(This<'_>) -> f64 }
//! impl FnSet for ShapeFns {}
//! impl<T: Shape> FnSetOf<T> for ShapeFns {
//!     // SAFETY: this vtable is only ever paired with a `T`.
//!     const VTABLE: &'static Self = &ShapeFns { area: |this| unsafe { this.cast::<T>() }.area() };
//! }
//!
//! let sq = Square(3.0);
//! let obj: Obj<'_, ShapeFns> = Obj::new(&sq);
//! assert_eq!((obj.vtable().area)(obj.this()), 9.0);
//! ```

#![no_std]

#[cfg(feature = "alloc")]
extern crate alloc;

mod jump;
mod list;
mod obj;
mod set;
#[cfg(feature = "alloc")]
mod table;
mod thin;
mod this;

pub use jump::JumpTable;
pub use list::{Nil, TypeList, TypeRow};
pub use obj::{Obj, ObjMut};
pub use set::{FnSet, FnSetOf};
#[cfg(feature = "alloc")]
pub use table::{FnTable, Slot};
pub use thin::{Thin, ThinMut, Virtual};
pub use this::{This, ThisMut};

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

#[cfg(doctest)]
#[doc = include_str!("../README.zh-CN.md")]
struct ReadmeZhDoctests;
