//! `#[vtable]`: the trait implemented for the handles, generic code over both static and dynamic
//! dispatch, batch calls over `Buckets`, and threads.

// `label` returns a literal on purpose: it tests a method whose return borrows `self`.
#![allow(clippy::unnecessary_literal_bound)]

use functable::{Buckets, Obj, ObjMut, Thin, ThinMut, Virtual, vtable};

/// Every method takes `&self`, so the shared handles (`Obj`, `Thin`) implement it too; the
/// supertraits make them cross threads.
#[vtable]
pub trait Shape: Send + Sync {
    fn area(&self) -> f64;
    #[batch]
    fn scaled(&self, k: f64) -> f64;
    fn label(&self) -> &str;
    /// Left out of the vtable (as for `dyn`); the handles use the default body.
    fn unit() -> f64
    where
        Self: Sized,
    {
        1.0
    }
    const KIND: &'static str = "shape";
}

#[derive(Debug, PartialEq)]
struct Square(f64);
#[derive(Debug, PartialEq)]
struct Circle(f64);

impl Shape for Square {
    fn area(&self) -> f64 {
        self.0 * self.0
    }
    fn scaled(&self, k: f64) -> f64 {
        self.area() * k
    }
    fn label(&self) -> &str {
        "square"
    }
}

impl Shape for Circle {
    fn area(&self) -> f64 {
        3.0 * self.0 * self.0
    }
    fn scaled(&self, k: f64) -> f64 {
        self.area() * k
    }
    fn label(&self) -> &str {
        "circle"
    }
}

/// Written once, generic: monomorphised for a concrete type, dynamic through a handle.
fn total<S: Shape>(xs: &[S]) -> f64 {
    xs.iter().map(Shape::area).sum()
}

fn run_all<J: Job>(xs: &mut [J], step: u64) {
    for x in xs {
        x.run(step);
    }
}

#[test]
fn generic_code_takes_concrete_types_and_handles() {
    let squares = [Square(1.0), Square(2.0)];
    assert_eq!(total(&squares), 5.0); // static dispatch

    let c = Circle(1.0);
    let objs: [Obj<'_, ShapeVtable>; 3] = [Obj::new(&squares[0]), Obj::new(&c), Obj::new(&squares[1])];
    assert_eq!(total(&objs), 8.0); // dynamic dispatch, same function
    assert_eq!(objs.map(|o| o.label().len()), [6, 6, 6]);
    assert_eq!(<Obj<'_, ShapeVtable> as Shape>::unit(), 1.0);
    assert_eq!(<Obj<'_, ShapeVtable> as Shape>::KIND, "shape");
}

#[test]
fn thin_handles() {
    let v: Virtual<'_, ShapeVtable, Square> = Virtual::new(Square(3.0));
    let t: Thin<'_, ShapeVtable> = v.thin();
    assert_eq!((t.area(), t.scaled(2.0), t.label()), (9.0, 18.0, "square"));
}

#[test]
fn batch_over_buckets() {
    let mut b: Buckets<ShapeVtable> = Buckets::new();
    b.extend([Square(1.0), Square(2.0)]);
    b.extend([Circle(1.0)]);

    // one indirect call per type, monomorphised loop inside; results a chunk at a time
    let mut out = Vec::new();
    b.scaled(10.0, |xs| out.extend_from_slice(xs));
    assert_eq!(out, [10.0, 40.0, 30.0]); // bucket order: squares, then circles

    // typed access goes straight to generic code, monomorphised
    assert_eq!(total(b.slice::<Square>()), 5.0);
    // and every value as a handle
    assert_eq!(b.iter().map(|o| o.area()).sum::<f64>(), 8.0);
}

#[test]
fn shared_handles_cross_threads() {
    let (sq, ci) = (Square(1.0), Circle(1.0));
    let objs: Vec<Obj<'_, ShapeVtable>> = vec![Obj::new(&sq), Obj::new(&ci)];
    let sum: f64 = std::thread::scope(|s| {
        let hs: Vec<_> = objs.iter().map(|o| s.spawn(move || o.area())).collect();
        hs.into_iter().map(|h| h.join().unwrap()).sum()
    });
    assert_eq!(sum, 4.0);
}

/// A `&mut self` method: only the exclusive handles (`ObjMut`, `ThinMut`) implement it.
#[vtable]
pub trait Job: Send + Sync {
    #[batch]
    fn run(&mut self, step: u64);
    fn done(&self) -> u64;
}

struct Counter(u64);
struct Doubler(u64);

impl Job for Counter {
    fn run(&mut self, step: u64) {
        self.0 += step;
    }
    fn done(&self) -> u64 {
        self.0
    }
}

impl Job for Doubler {
    fn run(&mut self, step: u64) {
        self.0 += 2 * step;
    }
    fn done(&self) -> u64 {
        self.0
    }
}

#[test]
fn exclusive_handles() {
    let (mut c, mut d) = (Counter(1), Doubler(1));
    {
        let mut objs: [ObjMut<'_, JobVtable>; 2] = [ObjMut::new(&mut c), ObjMut::new(&mut d)];
        run_all(&mut objs, 1);
        assert_eq!(objs[0].done() + objs[1].done(), 2 + 3);
        // `ObjMut` is `Send`: hand one to another thread
        let [a, _] = objs;
        std::thread::scope(|s| {
            s.spawn(move || {
                let mut a = a;
                a.run(10);
            });
        });
    }
    assert_eq!((c.0, d.0), (12, 3));

    let mut v: Virtual<'_, JobVtable, Counter> = Virtual::new(Counter(0));
    let mut m: ThinMut<'_, JobVtable> = v.thin_mut();
    m.run(5);
    assert_eq!(m.done(), 5);
}

#[test]
fn parallel_batch() {
    let mut b: Buckets<JobVtable> = Buckets::new();
    b.extend((0..1000).map(Counter));
    b.extend((0..1000).map(Doubler));
    // every type's values cut into chunks, each chunk run on its own thread
    std::thread::scope(|s| {
        for g in b.groups_mut() {
            for mut chunk in g.chunks_mut(128) {
                s.spawn(move || {
                    let v = chunk.vtable();
                    (v.run_batch)(chunk.items_mut(), 1);
                });
            }
        }
    });
    let sums: (u64, u64) = (
        b.slice::<Counter>().iter().map(|c| c.0).sum(),
        b.slice::<Doubler>().iter().map(|d| d.0).sum(),
    );
    assert_eq!(sums, (499_500 + 1000, 499_500 + 2000));

    // the whole container moves to another thread
    let total = std::thread::spawn(move || {
        b.run(1);
        b.iter_mut().map(|o| o.done()).sum::<u64>()
    })
    .join()
    .unwrap();
    assert_eq!(total, 2 * 499_500 + 2 * (1000 + 2000));
}
