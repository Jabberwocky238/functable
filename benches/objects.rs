//! Scheme 4: a heterogeneous collection (four shape types, shuffled), summed by area.
//!
//! | way | what is called |
//! |---|---|
//! | `enum` | `match` on an enum, shuffled (closed set, handlers inlined): the baseline |
//! | `buckets` | hand-written: one `Vec<T>` per type, a monomorphic loop each (the reference) |
//! | `Buckets batch` | [`Buckets`] + generated `ShapeBatch::area`: one indirect call per type, results a chunk at a time |
//! | `Buckets slices` | [`Buckets::slice`] per type into generic code: monomorphic, inlined |
//!
//! `cargo bench --bench objects`.

// Timing inputs only: f64 precision is plenty.
#![allow(clippy::cast_precision_loss)]

use std::hint::black_box;
use std::time::Instant;

use functable::{Buckets, vtable};

#[vtable]
trait Shape {
    #[batch]
    fn area(&self) -> f64;
}

struct Square(f64);
struct Circle(f64);
struct Rect(f64, f64);
struct Tri(f64, f64);

impl Shape for Square {
    fn area(&self) -> f64 {
        self.0 * self.0
    }
}
impl Shape for Circle {
    fn area(&self) -> f64 {
        3.0 * self.0 * self.0
    }
}
impl Shape for Rect {
    fn area(&self) -> f64 {
        self.0 * self.1
    }
}
impl Shape for Tri {
    fn area(&self) -> f64 {
        self.0 * self.1 / 2.0
    }
}

enum AnyShape {
    Square(Square),
    Circle(Circle),
    Rect(Rect),
    Tri(Tri),
}

impl AnyShape {
    fn area(&self) -> f64 {
        match self {
            AnyShape::Square(s) => s.area(),
            AnyShape::Circle(s) => s.area(),
            AnyShape::Rect(s) => s.area(),
            AnyShape::Tri(s) => s.area(),
        }
    }
}

/// Per-type storage: the shapes split by type up front.
struct ByType {
    squares: Vec<Square>,
    circles: Vec<Circle>,
    rects: Vec<Rect>,
    tris: Vec<Tri>,
}

fn sum<T: Shape>(xs: &[T]) -> f64 {
    xs.iter().map(Shape::area).sum()
}

impl ByType {
    fn new(n: usize) -> Self {
        let f = |i: usize| f64::from(u32::try_from(i % 10).unwrap());
        ByType {
            squares: (0..n).map(|i| Square(f(i))).collect(),
            circles: (0..n).map(|i| Circle(f(i + 1))).collect(),
            rects: (0..n).map(|i| Rect(f(i), f(i + 2))).collect(),
            tris: (0..n).map(|i| Tri(f(i + 3), f(i))).collect(),
        }
    }

    fn total(&self) -> f64 {
        sum(&self.squares) + sum(&self.circles) + sum(&self.rects) + sum(&self.tris)
    }

    /// Every shape as an `Obj`, in a shuffled order (xorshift, fixed seed).
    fn shuffled_enums(&self) -> Vec<AnyShape> {
        let mut v: Vec<AnyShape> = Vec::new();
        v.extend(self.squares.iter().map(|s| AnyShape::Square(Square(s.0))));
        v.extend(self.circles.iter().map(|s| AnyShape::Circle(Circle(s.0))));
        v.extend(self.rects.iter().map(|s| AnyShape::Rect(Rect(s.0, s.1))));
        v.extend(self.tris.iter().map(|s| AnyShape::Tri(Tri(s.0, s.1))));
        shuffle(&mut v);
        v
    }
}

fn shuffle<T>(v: &mut [T]) {
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    for i in (1..v.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let j = usize::try_from(x % (i as u64 + 1)).unwrap();
        v.swap(i, j);
    }
}

/// The library container holding the same shapes.
fn lib_buckets(b: &ByType) -> Buckets<ShapeVtable> {
    let mut lib = Buckets::new();
    lib.extend(b.squares.iter().map(|s| Square(s.0)));
    lib.extend(b.circles.iter().map(|s| Circle(s.0)));
    lib.extend(b.rects.iter().map(|s| Rect(s.0, s.1)));
    lib.extend(b.tris.iter().map(|s| Tri(s.0, s.1)));
    lib
}

fn time(name: &str, run: &dyn Fn() -> f64) -> f64 {
    let mut best = u128::MAX;
    let mut out = 0.0;
    for _ in 0..7 {
        let t = Instant::now();
        out = run();
        best = best.min(t.elapsed().as_micros());
    }
    println!("{name:<14} {best:>8} µs   result {out}");
    out
}

/// Sums the collection every way through `each`; returns every result.
fn all_ways(n: usize, each: &dyn Fn(&str, &dyn Fn() -> f64) -> f64) -> Vec<f64> {
    let b = ByType::new(n);
    let enums = b.shuffled_enums();
    let lib = lib_buckets(&b);
    vec![
        each("enum", &|| black_box(&enums).iter().map(AnyShape::area).sum()),
        each("buckets", &|| black_box(&b).total()),
        each("Buckets batch", &|| {
            let mut total = 0.0;
            ShapeBatch::area(black_box(&lib), |xs| total += xs.iter().sum::<f64>());
            total
        }),
        each("Buckets slices", &|| {
            let lib = black_box(&lib);
            sum(lib.slice::<Square>()) + sum(lib.slice::<Circle>()) + sum(lib.slice::<Rect>()) + sum(lib.slice::<Tri>())
        }),
    ]
}

/// Sums in different orders differ in the last bits; compare loosely.
fn agree(r: &[f64]) -> bool {
    r.iter().all(|x| (x - r[0]).abs() <= 1e-9 * r[0].abs())
}

fn object_ways_agree() {
    let r = all_ways(1_000, &|_, run| run());
    assert!(agree(&r), "{r:?}");
}

fn object_timing() {
    let r = all_ways(1_000_000, &time);
    assert!(agree(&r), "{r:?}");
}

/// Filling: `Buckets::extend` per type against pushing into one `Vec` per type by hand.
fn push_timing() {
    const N: usize = 1_000_000;
    let time = |name: &str, run: &dyn Fn() -> usize| {
        let mut best = u128::MAX;
        for _ in 0..7 {
            let t = Instant::now();
            black_box(run());
            best = best.min(t.elapsed().as_micros());
        }
        println!("{name:<14} {best:>8} µs");
    };
    time("Buckets extend", &|| {
        let mut lib: Buckets<ShapeVtable> = Buckets::new();
        lib.extend((0..N / 4).map(|i| Square(black_box(i as f64))));
        lib.extend((0..N / 4).map(|i| Circle(black_box(i as f64))));
        lib.extend((0..N / 4).map(|i| { let x = black_box(i as f64); Rect(x, x) }));
        lib.extend((0..N / 4).map(|i| { let x = black_box(i as f64); Tri(x, x) }));
        lib.len()
    });
    time("Vec per type", &|| {
        let mut b = ByType { squares: Vec::new(), circles: Vec::new(), rects: Vec::new(), tris: Vec::new() };
        for i in 0..N {
            let x = black_box(i as f64);
            match i % 4 {
                0 => b.squares.push(Square(x)),
                1 => b.circles.push(Circle(x)),
                2 => b.rects.push(Rect(x, x)),
                _ => b.tris.push(Tri(x, x)),
            }
        }
        b.squares.len() + b.circles.len() + b.rects.len() + b.tris.len()
    });
}

/// `cargo bench` times; `cargo test` only checks.
fn main() {
    if std::env::args().any(|a| a == "--bench") {
        object_timing();
        push_timing();
    } else {
        object_ways_agree();
    }
}
