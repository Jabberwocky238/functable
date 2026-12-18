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
//! | `#[derive(Clone, Copy, FnSet)]` | writes [`FnSet`] and the blanket [`FnSetOf<T>`], no `unsafe` |
//! | [`FnSetOf<T>`] | how to fill it for `T`, as a constant: no allocation, no `static` |
//! | [`This`] / [`ThisMut`] | the erased receiver a vtable function gets |
//! | [`Obj`] / [`ObjMut`] | fat pointer: `(data, &vtable)`, a hand-made `&dyn` |
//! | [`Virtual`] / [`Thin`] / [`ThinMut`] | vtable pointer stored before the value; one-word handle |
//! | [`TypeList`] / [`TypeRow`] / [`types!`] | a compile-time list of types, turned into vtables |
//! | [`JumpTable`] | dense `[V; N]`, built at compile time; `u8` lookup without bounds check |
//! | [`Buckets`] (`alloc`) | values stored by type, for batch dispatch; [`ThisSlice`] is a batch receiver |
//! | [`Threads`] | which types a set admits, hence which handles cross threads |
//! | [`Execute`] / [`Executor`] / [`Split`] (`alloc`) | the interface executors implement; `Split` stores its tasks without `Box<dyn>` |
//! | [`FnTable`] / [`Slot`] (`alloc`) | registry keyed by `K`, with stable slots for hot paths |
//!
//! ```
//! use functable::{FnSet, Obj, This};
//!
//! trait Shape { fn area(&self) -> f64; }
//! struct Square(f64);
//! impl Shape for Square { fn area(&self) -> f64 { self.0 * self.0 } }
//!
//! #[derive(Clone, Copy, FnSet)]
//! #[fnset(Shape)]
//! struct ShapeFns { area: fn(This<'_>) -> f64 }
//!
//! let sq = Square(3.0);
//! let obj: Obj<'_, ShapeFns> = Obj::new(&sq);
//! assert_eq!((obj.vtable().area)(obj.this()), 9.0);
//! ```

//!
//! # `#[vtable]`: traits and generics
//!
//! On a trait, `#[vtable]` writes its vtable (`<Trait>Vtable`) and implements the trait for the
//! handles, so **generic code takes both**: a concrete type (monomorphised, inlined) and a handle
//! (dynamic, through the vtable). Write the logic once as `fn f<S: Shape>(..)`; it stays on the
//! fast path whenever the type is known, and falls back to function pointers only where it is not.
//!
//! ```
//! use functable::{vtable, Buckets, Obj};
//!
//! #[vtable]
//! trait Shape {
//!     fn area(&self) -> f64;
//!     #[batch]
//!     fn scaled(&self, k: f64) -> f64;
//! }
//! struct Square(f64);
//! struct Circle(f64);
//! impl Shape for Square {
//!     fn area(&self) -> f64 { self.0 * self.0 }
//!     fn scaled(&self, k: f64) -> f64 { self.area() * k }
//! }
//! impl Shape for Circle {
//!     fn area(&self) -> f64 { 3.0 * self.0 * self.0 }
//!     fn scaled(&self, k: f64) -> f64 { self.area() * k }
//! }
//!
//! fn total<S: Shape>(xs: &[S]) -> f64 { xs.iter().map(Shape::area).sum() }
//!
//! let squares = [Square(1.0), Square(2.0)];
//! assert_eq!(total(&squares), 5.0);                 // static: monomorphised
//!
//! let c = Circle(1.0);
//! let mixed: [Obj<'_, ShapeVtable>; 2] = [Obj::new(&squares[0]), Obj::new(&c)];
//! assert_eq!(total(&mixed), 4.0);                   // dynamic: same function
//!
//! // batch: values stored by type, one indirect call per type (`ShapeBatch` is generated)
//! let mut b: Buckets<ShapeVtable> = Buckets::new();
//! b.push(Square(1.0)); b.push(Circle(1.0)); b.push(Square(2.0));
//! let mut out = vec![0.0; b.len()];
//! ShapeBatch::scaled(&b, 10.0, &mut out);
//! assert_eq!(out, [10.0, 40.0, 30.0]);              // bucket order: squares, then circles
//! assert_eq!(total(b.slice::<Square>()), 5.0);      // typed access: monomorphised
//! ```
//!
//! What it generates, for `trait Shape`:
//!
//! | item | what |
//! |---|---|
//! | `ShapeVtable` | the vtable: a field per method (`This` / `ThisMut` receiver), plus `<m>_batch` per `#[batch]` method |
//! | `impl FnSetOf<T: Shape>` | fills it; `T: 'static` is required when a method returns a borrow of `self` |
//! | `impl Shape for ObjMut / ThinMut` | always |
//! | `impl Shape for Obj / Thin` | when every method takes `&self` (they only lend `&T`) |
//! | `trait ShapeBatch` + `impl` for `Buckets<ShapeVtable>` | when some method has `#[batch]`; arguments are passed to every value, so they must be `Copy` |
//! | `type Threads` | from the supertraits: `trait Shape: Send + Sync` makes the handles cross threads |
//!
//! The rules are those of `dyn`: a method that takes no `self`, is generic, or uses `Self` in its
//! signature cannot be in the vtable; give it `where Self: Sized` and a default body (the handles
//! use the default). Consts need a default too. For a table that is not one-method-per-entry
//! (functions without receiver, entries from several traits), use `#[derive(FnSet)]`.
//!
//! ```compile_fail
//! #[functable::vtable]
//! trait Bad { fn make() -> u32; }   // no `self`: not in a vtable without `where Self: Sized`
//! ```
//!
//! ```compile_fail,E0277
//! use functable::{vtable, Obj};
//! #[vtable]
//! trait Job { fn run(&mut self); }
//! impl Job for u32 { fn run(&mut self) { *self += 1; } }
//! fn go<J: Job>(j: &mut J) { j.run() }
//! let x = 1u32;
//! go(&mut Obj::<JobVtable>::new(&x)); // `Obj` lends `&T`: no `&mut self` methods, use `ObjMut`
//! ```

#![no_std]

#[cfg(feature = "alloc")]
extern crate alloc;

#[cfg(feature = "alloc")]
mod buckets;
#[cfg(feature = "alloc")]
mod exec;
mod jump;
mod list;
mod obj;
mod set;
#[cfg(feature = "alloc")]
mod table;
mod thin;
mod this;

#[cfg(feature = "alloc")]
pub use buckets::{Bucket, BucketMut, Buckets};
#[cfg(feature = "alloc")]
pub use exec::{Execute, Executor, Split};
pub use jump::JumpTable;
pub use list::{Nil, TypeList, TypeRow};
pub use obj::{Obj, ObjMut};
pub use functable_macros::{FnSet, vtable};
pub use set::{Admits, FnSet, FnSetOf, Local, Shared, Threading, Threads};
#[cfg(feature = "alloc")]
pub use table::{FnTable, Slot};
pub use thin::{Thin, ThinMut, Virtual};
pub use this::{This, ThisMut, ThisSlice, ThisSliceMut};

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

#[cfg(doctest)]
#[doc = include_str!("../README.zh-CN.md")]
struct ReadmeZhDoctests;
