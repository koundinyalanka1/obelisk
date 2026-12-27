//! VU1 elementary functions. Use the coefficients and operation order
//! in the VU User's Manual (EFU instruction tables and operation sequences).
//! Keep intermediate results in the PS2 exponent range.
use super::{pack, sqrt, unpack};
use crate::float::{divider, reduced_product};

fn narrow(x: f64) -> f64 {
    unpack(pack(x))
}
fn root(x: f64) -> f64 {
    unpack(divider(sqrt(x)))
}
fn reciprocal(x: f64) -> u32 {
    divider(1.0 / x)
}

// Align two packed operands with one guard bit. Unlike truncating
// after the sum, this discards low bits *before* cancellation. The
// widened fractions have 29 more bits than a PS2 fraction.
fn add(mut a: f64, mut b: f64) -> f64 {
    let e = |v: f64| ((v.to_bits() >> 52) & 2047) as i32;
    if e(b) > e(a) {
        (a, b) = (b, a);
    }
    let k = e(a) - e(b);
    if k > 24 {
        a
    } else if k == 0 {
        a + b
    } else {
        let mask = u64::MAX << (28 + k);
        a + f64::from_bits(b.to_bits() & mask)
    }
}
// Model a lost low correction on an unshifted negative Booth digit
// (11). The shifted digit (10) keeps its correction in this estimate.
// The coefficient is the second operand, including 1 times the offset.
fn term(power: f64, coefficient: u32) -> f64 {
    narrow(reduced_product(
        power,
        unpack(coefficient),
        coefficient & 3 == 3,
    ))
}

// Build powers in order. The constant term is accumulated
// before the final product, so adding it to the first product would
// change cancellation at either end of the interval.
fn series(x: f64, step: f64, offset: u32, terms: &[u32]) -> u32 {
    let (&last, rest) = terms.split_last().unwrap();
    let mut power = x;
    let mut sum = term(power, terms[0]);
    for &coefficient in &rest[1..] {
        power = narrow(power * step);
        sum = narrow(add(sum, term(power, coefficient)));
    }
    if offset != 0 {
        sum = narrow(add(sum, term(1.0, offset)));
    }
    power = narrow(power * step);
    pack(add(sum, term(power, last)))
}
fn sine(x: f64) -> u32 {
    series(
        x,
        narrow(x * x),
        0,
        &[0x3f800000, 0xbe2aaaa4, 0x3c08873e, 0xb94fb21f, 0x362e9c14],
    )
}
fn angle(y: f64, x: f64) -> u32 {
    let a = narrow(add(y, -x));
    let b = narrow(add(y, x));
    let t = if b == 0.0 {
        unpack(0x7fffffff | pack(a * b))
    } else {
        unpack(divider(a / b))
    };
    series(
        t,
        narrow(t * t),
        0x3f490fdb,
        &[
            0x3f7ffff5, 0xbeaaa61c, 0x3e4c40a6, 0xbe0e6c63, 0x3dc577df, 0xbd6501c4, 0x3cb31652,
            0xbb84d7e7,
        ],
    )
}
fn exponential(x: f64) -> u32 {
    let base = unpack(series(
        x,
        x,
        0x3f800000,
        &[
            0x3e7fffa8, 0x3d0007f4, 0x3b29d3ff, 0x3933e553, 0x36b63510, 0x353961ac,
        ],
    ));
    let square = narrow(base * base);
    reciprocal(narrow(square * square))
}

pub(super) fn evaluate(op: u32, words: [u32; 4], lane: usize) -> u32 {
    let v = words.map(unpack);
    let [x, y, z, w] = v;
    match op {
        0x70..=0x73 => {
            let sum = narrow(add(
                narrow(add(narrow(x * x), narrow(y * y))),
                narrow(z * z),
            ));
            match op {
                0x70 => pack(sum),
                0x71 => reciprocal(sum),
                0x72 => divider(sqrt(sum)),
                _ => reciprocal(root(sum)),
            }
        }
        0x74 => angle(y, x),
        0x75 => angle(z, x),
        0x76 => pack(add(narrow(add(narrow(add(x, y)), z)), w)),
        0x78 => divider(sqrt(v[lane])),
        0x79 => reciprocal(root(v[lane])),
        0x7a => reciprocal(v[lane]),
        0x7c => sine(v[lane]),
        0x7d => angle(v[lane], 1.0),
        0x7e => exponential(v[lane]),
        _ => unreachable!(),
    }
}
