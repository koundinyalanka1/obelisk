//! VU1 elementary functions. Keep intermediate results in the PS2
//! exponent range. The polynomials approximate the functions, not the
//! original coefficient ROM. They are independent of the host math library.
use super::{pack, sqrt, unpack};
use crate::float::divider;

fn narrow(x: f64) -> f64 {
    unpack(pack(x))
}
fn root(x: f64) -> f64 {
    unpack(divider(sqrt(x)))
}
fn reciprocal(x: f64) -> u32 {
    divider(1.0 / x)
}

// Sum successive powers after limiting each product and addition. The
// input words are finite even with an all-ones exponent.
fn series(mut sum: f64, mut power: f64, step: f64, coefficients: &[u32]) -> f64 {
    for &coefficient in coefficients {
        sum = narrow(sum + narrow(power * unpack(coefficient)));
        power = narrow(power * step);
    }
    sum
}

// Coefficients below are polynomial interpolants at Chebyshev nodes,
// in ascending powers, rounded once to 24 significant bits.
fn sine(x: f64) -> u32 {
    // (sin(sqrt(z)) - sqrt(z)) / z^(3/2), 0 <= z <= (pi/2)^2.
    let z = narrow(x * x);
    pack(series(
        x,
        narrow(x * z),
        z,
        &[0xbe2aaaaa, 0x3c088827, 0xb94fdb43, 0x3630d0c5],
    ))
}

fn angle(y: f64, x: f64) -> u32 {
    // atan(y/x) = pi/4 + atan((y-x)/(y+x)) for positive ratios.
    // atan(sqrt(z)) / sqrt(z), 0 <= z <= 1.
    let a = narrow(y - x);
    let b = narrow(y + x);
    let t = if b == 0.0 {
        unpack(0x7fffffff | pack(a * b))
    } else {
        unpack(divider(a / b))
    };
    pack(series(
        unpack(0x3f490fda),
        t,
        narrow(t * t),
        &[
            0x3f7ffffe, 0xbeaaa8ac, 0x3e4c7631, 0xbe0f64c9, 0x3dca1d47, 0xbd70f778, 0x3cc2cf5d,
            0xbb956a4f,
        ],
    ))
}

fn exponential(x: f64) -> u32 {
    // (exp(x/4)-1)/x on [-1,1]. Square twice and invert for exp(-x).
    let base = series(
        1.0,
        x,
        x,
        &[
            0x3e800000, 0x3d000000, 0x3b2aaa8d, 0x392aaa9c, 0x3708d6a1, 0x34b65975,
        ],
    );
    let square = narrow(base * base);
    reciprocal(narrow(square * square))
}

pub(super) fn evaluate(op: u32, words: [u32; 4], lane: usize) -> u32 {
    let v = words.map(unpack);
    let [x, y, z, w] = v;
    match op {
        0x70..=0x73 => {
            let sum = narrow(narrow(narrow(x * x) + narrow(y * y)) + narrow(z * z));
            match op {
                0x70 => pack(sum),
                0x71 => reciprocal(sum),
                0x72 => divider(sqrt(sum)),
                _ => reciprocal(root(sum)),
            }
        }
        0x74 => angle(y, x),
        0x75 => angle(z, x),
        0x76 => pack(narrow(narrow(x + y) + z) + w),
        0x78 => divider(sqrt(v[lane])),
        0x79 => reciprocal(root(v[lane])),
        0x7a => reciprocal(v[lane]),
        0x7c => sine(v[lane]),
        0x7d => angle(v[lane], 1.0),
        0x7e => exponential(v[lane]),
        _ => unreachable!(),
    }
}
