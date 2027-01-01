use crate::{error, Str};
use crate::thread::world;

/// Integer division that rounds down, as in Ruby.
#[inline]
#[track_caller]
pub fn idiv(a: i64, b: i64) -> i64 {
    if b == 0 {
        error("ZeroDivisionError", "divided by 0");
    }
    let q = match a.checked_div(b) {
        Some(q) => q,
        None => error("OverflowError", "the result does not fit in 64 bits"),
    };
    if a % b != 0 && (a < 0) != (b < 0) { q - 1 } else { q }
}
/// Remainder with the sign of the divisor, as in Ruby.
#[inline]
#[track_caller]
pub fn imod(a: i64, b: i64) -> i64 {
    if b == 0 {
        error("ZeroDivisionError", "divided by 0");
    }
    let r = a.wrapping_rem(b);
    if r != 0 && (r < 0) != (b < 0) { r + b } else { r }
}
#[inline]
pub fn fmod(a: f64, b: f64) -> f64 {
    let r = a % b;
    if r != 0.0 && (r < 0.0) != (b < 0.0) { r + b } else { r }
}
#[track_caller]
pub fn ipow(a: i64, b: i64) -> i64 {
    if b < 0 {
        error("ArgumentError", "negative exponent; use a Float base");
    }
    match u32::try_from(b).ok().and_then(|b| a.checked_pow(b)) {
        Some(v) => v,
        None if a == 0 || a == 1 => a,
        None if a == -1 => if b % 2 == 0 { 1 } else { -1 },
        None => error("OverflowError", "the result does not fit in 64 bits"),
    }
}
#[track_caller]
pub fn shift(a: i64, by: i64) -> i64 {
    if by < 0 {
        a >> (-by).min(63)
    } else if a == 0 || (by < 63 && (a << by) >> by == a) {
        a << by.min(63)
    } else {
        error("OverflowError", "the result does not fit in 64 bits")
    }
}
#[track_caller]
pub fn to_int(f: f64) -> i64 {
    if f.is_nan() || f.abs() >= 9.3e18 {
        error("OverflowError", format!("{} does not fit in an Int", float_to_s(f)));
    }
    f as i64
}
pub fn round_to(f: f64, digits: i64) -> f64 {
    let m = 10f64.powi(digits as i32);
    let r = (f * m).round() / m;
    if r.is_finite() { r } else { f }
}
pub fn cmp<T: PartialOrd>(a: T, b: T) -> i64 {
    if a < b { -1 } else if a > b { 1 } else { 0 }
}
/// One step of a sum that keeps the rounding error apart (Kahan-Babuska), as Ruby's `sum` does.
pub fn sum_error(total: f64, x: f64) -> f64 {
    let t = total + x;
    if !t.is_finite() {
        0.0
    } else if total.abs() >= x.abs() {
        (total - t) + x
    } else {
        (x - t) + total
    }
}
pub fn float_to_s(f: f64) -> Str {
    if f.is_nan() {
        return Str::lit("NaN");
    }
    if f.is_infinite() {
        return Str::lit(if f > 0.0 { "Infinity" } else { "-Infinity" });
    }
    let a = f.abs();
    if a != 0.0 && !(1e-4..1e15).contains(&a) {
        let s = format!("{f:e}");
        let (m, e) = s.split_once('e').unwrap();
        let e: i32 = e.parse().unwrap();
        let dot = if m.contains('.') { "" } else { ".0" };
        return Str::from(format!("{m}{dot}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs()));
    }
    Str::from(format!("{f:?}"))
}
pub fn to_base(n: i64, base: i64) -> Str {
    let base = base.clamp(2, 36) as u64;
    let mut v = n.unsigned_abs();
    let mut out = vec![];
    while v > 0 || out.is_empty() {
        out.push(char::from_digit((v % base) as u32, base as u32).unwrap());
        v /= base;
    }
    if n < 0 {
        out.push('-');
    }
    Str::from(out.into_iter().rev().collect::<String>())
}
/// Values of `a.step(b, by)`.
#[track_caller]
pub fn step(a: i64, b: i64, by: i64) -> impl Iterator<Item = i64> {
    if by == 0 {
        error("ArgumentError", "step cannot be 0");
    }
    std::iter::successors(Some(a), move |x| x.checked_add(by)).take_while(move |x| if by > 0 { *x <= b } else { *x >= b })
}

pub(crate) fn new_seed() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    if let Some(v) = crate::replay::known(|| "seed".into()) {
        return v;
    }
    crate::replay::keep(std::collections::hash_map::RandomState::new().build_hasher().finish() | 1)
}

fn next_random() -> u64 {
    // SplitMix64
    let s = &world().seed;
    s.set(s.get().wrapping_add(0x9e3779b97f4a7c15));
    let mut z = s.get();
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}
pub fn srand(seed: i64) {
    world().seed.set(seed as u64);
}
pub fn rand_float() -> f64 {
    (next_random() >> 11) as f64 / (1u64 << 53) as f64
}
#[track_caller]
pub fn rand_int(n: i64) -> i64 {
    if n <= 0 {
        error("ArgumentError", "rand needs a positive limit");
    }
    ((next_random() as u128 * n as u128) >> 64) as i64
}
