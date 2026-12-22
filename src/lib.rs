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
//! | [`switch!`] | a closed list of types dispatched by position: a literal `match`, handlers inlined |
//! | [`TypeList`] / [`TypeRow`] / [`types!`] | a compile-time list of types, turned into vtables |
//! | [`JumpTable`] | dense `[V; N]`, built at compile time; `u8` lookup without bounds check |
//! | [`Buckets`] (`alloc`) | values stored by type, for batch dispatch; [`ThisSlice`] is a batch receiver |
//! | [`Threads`] | which types a set admits, hence which handles cross threads |
//! | [`Execute`]; [`Executor`] / [`Split`] (`alloc`) | the interface executors implement; `Split` stores its tasks without `Box<dyn>` |
//! | [`Dependency`] / [`BoxExecute`] (`alloc`) | what a task waits for: a place in the batch, or a boxed task of any type |
//! | [`After`] (`alloc`) | a task plus dependencies: gives a plain closure some |
//! | [`SingleThreadExecutor`] (`alloc`), `MultiThreadExecutor` (`std`) | the executors: the calling thread, a lock-free thread pool |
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
//! b.extend([Square(1.0), Square(2.0)]);
//! b.extend([Circle(1.0)]);
//! let mut out = Vec::new();
//! ShapeBatch::scaled(&b, 10.0, |xs| out.extend_from_slice(xs)); // a chunk at a time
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
//! ## `switch!`
//!
//! A closed list of types, dispatched by position (an opcode, a tag): the macro writes the
//! `match` out, and in arm `i` the closure's parameter is `<V as FnSetOf<Ti>>::OF`, a constant,
//! so every call through it is direct and inlined. The code is what a hand-written `match` on
//! the opcode gives, as fast; nothing is reached through recursion or a table.
//!
//! ```text
//! switch!(index, V, [T0, T1, ...], Default, |v| body)  // R; any other index runs Default
//! switch!(index, V, [T0, T1, ...], |v| body)           // Option<R>; any other index: None
//! ```
//!
//! ```
//! use functable::{FnSet, switch};
//!
//! trait Op { fn apply(x: i64) -> i64; }
//! struct Inc; struct Double; struct Nop;
//! impl Op for Inc { fn apply(x: i64) -> i64 { x + 1 } }
//! impl Op for Double { fn apply(x: i64) -> i64 { x * 2 } }
//! impl Op for Nop { fn apply(x: i64) -> i64 { x } }
//!
//! #[derive(Clone, Copy, FnSet)]
//! #[fnset(Op)]
//! struct OpFns { apply: fn(i64) -> i64 }
//!
//! let mut x = 3;
//! for op in [0u8, 1, 1, 9] {
//!     x = switch!(op, OpFns, [Inc, Double], Nop, |v| (v.apply)(x)); // 9: `Nop`
//! }
//! assert_eq!(x, 16);
//! assert_eq!(switch!(2usize, OpFns, [Inc, Double], |v| (v.apply)(1)), None);
//! ```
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
mod after;
#[cfg(feature = "alloc")]
mod boxed;
#[cfg(feature = "alloc")]
mod buckets;
#[cfg(feature = "alloc")]
mod exec;
#[cfg(feature = "alloc")]
mod executors;
#[cfg(feature = "alloc")]
mod graph;
mod jump;
mod list;
mod obj;
mod set;
#[cfg(feature = "alloc")]
mod table;
mod task;
mod thin;
mod this;

#[cfg(feature = "alloc")]
pub use after::After;
#[cfg(feature = "alloc")]
pub use boxed::{BoxExecute, Dependency};
#[cfg(feature = "alloc")]
pub use buckets::{Bucket, BucketMut, Buckets};
#[cfg(feature = "alloc")]
pub use exec::{Executor, Split};
#[cfg(feature = "std")]
pub use executors::MultiThreadExecutor;
#[cfg(feature = "alloc")]
pub use executors::SingleThreadExecutor;
pub use jump::JumpTable;
pub use list::{Nil, TypeList, TypeRow};
pub use obj::{Obj, ObjMut};
pub use functable_macros::{FnSet, switch, vtable};
pub use set::{Admits, FnSet, FnSetOf, Local, Shared, Threading, Threads};
pub use task::Execute;
#[cfg(feature = "alloc")]
pub use table::{FnTable, Slot};
pub use thin::{Thin, ThinMut, Virtual};
pub use this::{This, ThisMut, ThisSlice, ThisSliceMut};

#[cfg(all(doctest, feature = "std"))]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

#[cfg(all(doctest, feature = "std"))]
#[doc = include_str!("../README.zh-CN.md")]
struct ReadmeZhDoctests;
