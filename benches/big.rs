//! A table of 100 functions: dispatch by an opcode drawn from `0..100`, on a random stream (the
//! branch cannot predict) and on a cyclic one (it can).
//!
//! | way | how the handler is reached |
//! |---|---|
//! | `match` | a hand-written `match` with 100 arms (the baseline) |
//! | `switch` | [`switch!`] over the 100 types |
//! | `jump` | [`JumpTable`]: an indirect call through the `fn` pointer at `ops[op]` |
//!
//! Handler `K` is `H<K>`, a different function per `K`; every instruction carries an operand
//! read from memory, as in an interpreter. The arms are written out below on
//! purpose, as a user would write them.
//!
//! `cargo bench --bench big`

// The arms are written out (too_many_lines); arm 0 and `_` run the same handler on purpose.
#![allow(clippy::too_many_lines, clippy::match_same_arms)]

use std::hint::black_box;
use std::time::Instant;

use functable::{FnSet, FnSetOf, JumpTable, TypeRow, switch};

trait Op {
    fn run(acc: u64, x: u64) -> u64;
}

struct H<const K: u64>;

impl<const K: u64> Op for H<K> {
    #[inline]
    fn run(acc: u64, x: u64) -> u64 {
        acc.rotate_left(u32::try_from(K % 63 + 1).unwrap()) ^ x.wrapping_mul(2 * K + 1)
    }
}

#[derive(Clone, Copy, FnSet)]
#[fnset(Op)]
struct OpFns {
    run: fn(u64, u64) -> u64,
}

type All = functable::types![H<0>, H<1>, H<2>, H<3>, H<4>, H<5>, H<6>, H<7>, H<8>, H<9>, H<10>, H<11>, H<12>, H<13>, H<14>, H<15>, H<16>, H<17>, H<18>, H<19>, H<20>, H<21>, H<22>, H<23>, H<24>, H<25>, H<26>, H<27>, H<28>, H<29>, H<30>, H<31>, H<32>, H<33>, H<34>, H<35>, H<36>, H<37>, H<38>, H<39>, H<40>, H<41>, H<42>, H<43>, H<44>, H<45>, H<46>, H<47>, H<48>, H<49>, H<50>, H<51>, H<52>, H<53>, H<54>, H<55>, H<56>, H<57>, H<58>, H<59>, H<60>, H<61>, H<62>, H<63>, H<64>, H<65>, H<66>, H<67>, H<68>, H<69>, H<70>, H<71>, H<72>, H<73>, H<74>, H<75>, H<76>, H<77>, H<78>, H<79>, H<80>, H<81>, H<82>, H<83>, H<84>, H<85>, H<86>, H<87>, H<88>, H<89>, H<90>, H<91>, H<92>, H<93>, H<94>, H<95>, H<96>, H<97>, H<98>, H<99>];

const OPS: JumpTable<OpFns, 256> =
    JumpTable::from_row(<All as TypeRow<OpFns, 256>>::ROW, <OpFns as FnSetOf<H<0>>>::OF);

fn run_match(code: &[(u8, u64)]) -> u64 {
    let mut acc = 1;
    for &(op, x) in code {
        acc = match op {
            0 => <H<0> as Op>::run(acc, x),
            1 => <H<1> as Op>::run(acc, x),
            2 => <H<2> as Op>::run(acc, x),
            3 => <H<3> as Op>::run(acc, x),
            4 => <H<4> as Op>::run(acc, x),
            5 => <H<5> as Op>::run(acc, x),
            6 => <H<6> as Op>::run(acc, x),
            7 => <H<7> as Op>::run(acc, x),
            8 => <H<8> as Op>::run(acc, x),
            9 => <H<9> as Op>::run(acc, x),
            10 => <H<10> as Op>::run(acc, x),
            11 => <H<11> as Op>::run(acc, x),
            12 => <H<12> as Op>::run(acc, x),
            13 => <H<13> as Op>::run(acc, x),
            14 => <H<14> as Op>::run(acc, x),
            15 => <H<15> as Op>::run(acc, x),
            16 => <H<16> as Op>::run(acc, x),
            17 => <H<17> as Op>::run(acc, x),
            18 => <H<18> as Op>::run(acc, x),
            19 => <H<19> as Op>::run(acc, x),
            20 => <H<20> as Op>::run(acc, x),
            21 => <H<21> as Op>::run(acc, x),
            22 => <H<22> as Op>::run(acc, x),
            23 => <H<23> as Op>::run(acc, x),
            24 => <H<24> as Op>::run(acc, x),
            25 => <H<25> as Op>::run(acc, x),
            26 => <H<26> as Op>::run(acc, x),
            27 => <H<27> as Op>::run(acc, x),
            28 => <H<28> as Op>::run(acc, x),
            29 => <H<29> as Op>::run(acc, x),
            30 => <H<30> as Op>::run(acc, x),
            31 => <H<31> as Op>::run(acc, x),
            32 => <H<32> as Op>::run(acc, x),
            33 => <H<33> as Op>::run(acc, x),
            34 => <H<34> as Op>::run(acc, x),
            35 => <H<35> as Op>::run(acc, x),
            36 => <H<36> as Op>::run(acc, x),
            37 => <H<37> as Op>::run(acc, x),
            38 => <H<38> as Op>::run(acc, x),
            39 => <H<39> as Op>::run(acc, x),
            40 => <H<40> as Op>::run(acc, x),
            41 => <H<41> as Op>::run(acc, x),
            42 => <H<42> as Op>::run(acc, x),
            43 => <H<43> as Op>::run(acc, x),
            44 => <H<44> as Op>::run(acc, x),
            45 => <H<45> as Op>::run(acc, x),
            46 => <H<46> as Op>::run(acc, x),
            47 => <H<47> as Op>::run(acc, x),
            48 => <H<48> as Op>::run(acc, x),
            49 => <H<49> as Op>::run(acc, x),
            50 => <H<50> as Op>::run(acc, x),
            51 => <H<51> as Op>::run(acc, x),
            52 => <H<52> as Op>::run(acc, x),
            53 => <H<53> as Op>::run(acc, x),
            54 => <H<54> as Op>::run(acc, x),
            55 => <H<55> as Op>::run(acc, x),
            56 => <H<56> as Op>::run(acc, x),
            57 => <H<57> as Op>::run(acc, x),
            58 => <H<58> as Op>::run(acc, x),
            59 => <H<59> as Op>::run(acc, x),
            60 => <H<60> as Op>::run(acc, x),
            61 => <H<61> as Op>::run(acc, x),
            62 => <H<62> as Op>::run(acc, x),
            63 => <H<63> as Op>::run(acc, x),
            64 => <H<64> as Op>::run(acc, x),
            65 => <H<65> as Op>::run(acc, x),
            66 => <H<66> as Op>::run(acc, x),
            67 => <H<67> as Op>::run(acc, x),
            68 => <H<68> as Op>::run(acc, x),
            69 => <H<69> as Op>::run(acc, x),
            70 => <H<70> as Op>::run(acc, x),
            71 => <H<71> as Op>::run(acc, x),
            72 => <H<72> as Op>::run(acc, x),
            73 => <H<73> as Op>::run(acc, x),
            74 => <H<74> as Op>::run(acc, x),
            75 => <H<75> as Op>::run(acc, x),
            76 => <H<76> as Op>::run(acc, x),
            77 => <H<77> as Op>::run(acc, x),
            78 => <H<78> as Op>::run(acc, x),
            79 => <H<79> as Op>::run(acc, x),
            80 => <H<80> as Op>::run(acc, x),
            81 => <H<81> as Op>::run(acc, x),
            82 => <H<82> as Op>::run(acc, x),
            83 => <H<83> as Op>::run(acc, x),
            84 => <H<84> as Op>::run(acc, x),
            85 => <H<85> as Op>::run(acc, x),
            86 => <H<86> as Op>::run(acc, x),
            87 => <H<87> as Op>::run(acc, x),
            88 => <H<88> as Op>::run(acc, x),
            89 => <H<89> as Op>::run(acc, x),
            90 => <H<90> as Op>::run(acc, x),
            91 => <H<91> as Op>::run(acc, x),
            92 => <H<92> as Op>::run(acc, x),
            93 => <H<93> as Op>::run(acc, x),
            94 => <H<94> as Op>::run(acc, x),
            95 => <H<95> as Op>::run(acc, x),
            96 => <H<96> as Op>::run(acc, x),
            97 => <H<97> as Op>::run(acc, x),
            98 => <H<98> as Op>::run(acc, x),
            99 => <H<99> as Op>::run(acc, x),
            _ => <H<0> as Op>::run(acc, x),
        };
    }
    acc
}

fn run_switch(code: &[(u8, u64)]) -> u64 {
    let mut acc = 1;
    for &(op, x) in code {
        acc = switch!(
            op,
            OpFns,
            [H<0>, H<1>, H<2>, H<3>, H<4>, H<5>, H<6>, H<7>, H<8>, H<9>, H<10>, H<11>, H<12>, H<13>, H<14>, H<15>, H<16>, H<17>, H<18>, H<19>, H<20>, H<21>, H<22>, H<23>, H<24>, H<25>, H<26>, H<27>, H<28>, H<29>, H<30>, H<31>, H<32>, H<33>, H<34>, H<35>, H<36>, H<37>, H<38>, H<39>, H<40>, H<41>, H<42>, H<43>, H<44>, H<45>, H<46>, H<47>, H<48>, H<49>, H<50>, H<51>, H<52>, H<53>, H<54>, H<55>, H<56>, H<57>, H<58>, H<59>, H<60>, H<61>, H<62>, H<63>, H<64>, H<65>, H<66>, H<67>, H<68>, H<69>, H<70>, H<71>, H<72>, H<73>, H<74>, H<75>, H<76>, H<77>, H<78>, H<79>, H<80>, H<81>, H<82>, H<83>, H<84>, H<85>, H<86>, H<87>, H<88>, H<89>, H<90>, H<91>, H<92>, H<93>, H<94>, H<95>, H<96>, H<97>, H<98>, H<99>],
            H<0>,
            |v| (v.run)(acc, x)
        );
    }
    acc
}

fn run_jump(code: &[(u8, u64)]) -> u64 {
    let mut acc = 1;
    for &(op, x) in code {
        acc = (OPS.byte(op).run)(acc, x);
    }
    acc
}

/// Opcodes drawn at random; every instruction carries an operand read from memory.
fn random(n: usize) -> Vec<(u8, u64)> {
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (u8::try_from(x % 100).unwrap(), x >> 8)
        })
        .collect()
}

/// Opcodes `0, 1, ..., 99, 0, 1, ...`: the branch predicts.
fn cyclic(n: usize) -> Vec<(u8, u64)> {
    random(n).into_iter().enumerate().map(|(i, (_, x))| (u8::try_from(i % 100).unwrap(), x)).collect()
}

fn all_ways(code: &[(u8, u64)], each: &dyn Fn(&str, &dyn Fn() -> u64) -> u64) -> Vec<u64> {
    vec![
        each("match", &|| run_match(black_box(code))),
        each("switch", &|| run_switch(black_box(code))),
        each("jump", &|| run_jump(black_box(code))),
    ]
}

fn big_ways_agree() {
    for code in [random(10_000), cyclic(10_000)] {
        let r = all_ways(&code, &|_, run| run());
        assert!(r.iter().all(|&x| x == r[0]), "{r:?}");
    }
}

fn big_timing() {
    let time = |name: &str, run: &dyn Fn() -> u64| {
        let mut best = u128::MAX;
        let mut out = 0;
        for _ in 0..7 {
            let t = Instant::now();
            out = run();
            best = best.min(t.elapsed().as_micros());
        }
        println!("{name:<8} {best:>8} µs   result {out}");
        out
    };
    for (name, code) in [("random", random(10_000_000)), ("cyclic", cyclic(10_000_000))] {
        println!("-- {name}");
        all_ways(&code, &time);
    }
}

/// `cargo bench` times; `cargo test` only checks.
fn main() {
    if std::env::args().any(|a| a == "--bench") {
        big_timing();
    } else {
        big_ways_agree();
    }
}
