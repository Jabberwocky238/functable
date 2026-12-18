//! `#[derive(FnSet)]`: every kind of field, and the generated sets used through the library.

use functable::{FnSet, FnSetOf, JumpTable, Obj, ObjMut, Thin, This, ThisMut, TypeRow, Virtual};

trait Shape {
    const SIDES: u32;
    fn area(&self) -> f64;
    fn grow(&mut self, by: f64);
    fn unit(size: f64) -> Self;
    fn label(&self) -> &'static str;
}

struct Square(f64);
struct Tri(f64);

impl Shape for Square {
    const SIDES: u32 = 4;
    fn area(&self) -> f64 {
        self.0 * self.0
    }
    fn grow(&mut self, by: f64) {
        self.0 += by;
    }
    fn unit(size: f64) -> Self {
        Square(size)
    }
    fn label(&self) -> &'static str {
        "square"
    }
}

impl Shape for Tri {
    const SIDES: u32 = 3;
    fn area(&self) -> f64 {
        self.0 * self.0 / 2.0
    }
    fn grow(&mut self, by: f64) {
        self.0 += 2.0 * by;
    }
    fn unit(size: f64) -> Self {
        Tri(size)
    }
    fn label(&self) -> &'static str {
        "tri"
    }
}

/// Every kind of field at once.
#[derive(Clone, Copy, FnSet)]
#[fnset(T: Shape)]
struct ShapeFns {
    /// `This` receiver → `T::area(&T)`.
    area: fn(This<'_>) -> f64,
    /// `ThisMut` receiver plus an argument → `T::grow(&mut T, by)`.
    grow: fn(ThisMut<'_>, f64),
    /// Renamed: the field is `name`, the method `label`.
    #[fnset(method = label)]
    name: fn(This<'_>) -> &'static str,
    /// Any expression.
    #[fnset(with = || T::SIDES)]
    sides: fn() -> u32,
    /// Any expression, building a value of `T` and measuring it.
    #[fnset(with = |s| T::unit(s).area())]
    unit_area: fn(f64) -> f64,
}

#[test]
fn every_field_kind() {
    let sq = Square(3.0);
    let o: Obj<'_, ShapeFns> = Obj::new(&sq);
    let (v, this) = o.parts();
    assert_eq!((v.area)(this), 9.0);
    assert_eq!((v.name)(this), "square");
    assert_eq!((v.sides)(), 4);
    assert_eq!((v.unit_area)(2.0), 4.0);

    let mut tri = Tri(1.0);
    let mut m: ObjMut<'_, ShapeFns> = ObjMut::new(&mut tri);
    let v = m.vtable();
    (v.grow)(m.this_mut(), 1.0);
    (v.grow)(m.this_mut(), 0.5);
    assert_eq!((v.area)(m.as_obj().this()), 8.0);
    assert_eq!(tri.0, 4.0);
}

#[test]
fn with_thin_handles() {
    let a: Virtual<'_, ShapeFns, Square> = Virtual::new(Square(2.0));
    let b: Virtual<'_, ShapeFns, Tri> = Virtual::new(Tri(2.0));
    let hs: [Thin<'_, ShapeFns>; 2] = [a.thin(), b.thin()];
    assert_eq!(hs.map(|h| (h.vtable().name)(h.this())), ["square", "tri"]);
}

/// Plain associated functions (no receiver), filled into a jump table.
trait Insn {
    fn exec(acc: i64, arg: i64) -> i64;
}
struct Add;
struct Neg;
struct Bad;
impl Insn for Add {
    fn exec(a: i64, b: i64) -> i64 {
        a + b
    }
}
impl Insn for Neg {
    fn exec(a: i64, _: i64) -> i64 {
        -a
    }
}
impl Insn for Bad {
    fn exec(_: i64, _: i64) -> i64 {
        0
    }
}

#[derive(Clone, Copy, FnSet)]
#[fnset(I: Insn)]
struct InsnFns {
    exec: fn(i64, i64) -> i64,
}

#[test]
fn associated_fns_in_jump_table() {
    const OPS: JumpTable<InsnFns, 256> = JumpTable::from_row(
        <functable::types![Add, Neg] as TypeRow<InsnFns, 256>>::ROW,
        <InsnFns as FnSetOf<Bad>>::OF,
    );
    let acc = [(0u8, 4), (1, 0), (9, 0)]
        .iter()
        .fold(1, |acc, &(op, arg)| (OPS.byte(op).exec)(acc, arg));
    assert_eq!(acc, 0);
    assert_eq!((OPS.byte(0).exec)(1, 4), 5);
    assert_eq!((OPS.byte(1).exec)(5, 0), -5);
}

/// A higher-ranked bound and a higher-ranked field.
struct Cx<'a>(&'a str);
trait Named<'a> {
    fn name(cx: &Cx<'a>) -> &'a str;
}
impl<'a> Named<'a> for Square {
    fn name(cx: &Cx<'a>) -> &'a str {
        cx.0
    }
}

#[derive(Clone, Copy, FnSet)]
#[fnset(T: for<'b> Named<'b>)]
struct NamedFns {
    name: for<'a> fn(&Cx<'a>) -> &'a str,
}

#[test]
fn higher_ranked() {
    let text = String::from("hi");
    let f = <NamedFns as FnSetOf<Square>>::OF;
    assert_eq!((f.name)(&Cx(&text)), "hi");
}

/// A receiver function returning a borrow of the receiver needs `T: 'static` (the field is
/// `for<'a> fn(This<'a>) -> &'a ..`, valid for every `'a`); the bound is written in the attribute.
trait Title {
    fn title(&self) -> &str;
}
struct Book(String);
impl Title for Book {
    fn title(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, FnSet)]
#[fnset(T: Title + 'static)]
struct TitleFns {
    title: for<'a> fn(This<'a>) -> &'a str,
}

#[test]
fn borrow_of_receiver() {
    let b = Book("Dune".into());
    let o: Obj<'_, TitleFns> = Obj::new(&b);
    assert_eq!((o.vtable().title)(o.this()), "Dune");
}

/// A generic vtable struct: its own parameters are kept beside `T`.
trait Conv<X> {
    fn conv(x: X) -> X;
}
struct Double;
impl Conv<i32> for Double {
    fn conv(x: i32) -> i32 {
        x * 2
    }
}

#[derive(Clone, Copy, FnSet)]
#[fnset(T: Conv<X>)]
struct ConvFns<X: Copy + 'static> {
    conv: fn(X) -> X,
}

#[test]
fn generic_vtable_struct() {
    let f = <ConvFns<i32> as FnSetOf<Double>>::OF;
    assert_eq!((f.conv)(21), 42);
}

/// Without `#[fnset(..)]` only `FnSet` is derived; `FnSetOf` is written by hand.
#[derive(Clone, Copy, FnSet)]
struct Manual {
    f: fn() -> u8,
}
impl FnSetOf<u8> for Manual {
    const VTABLE: &'static Self = &Manual { f: || 7 };
}

#[test]
fn only_fn_set() {
    assert_eq!((<Manual as FnSetOf<u8>>::OF.f)(), 7);
}
