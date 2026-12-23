//! Fixed-point base-2 logarithms in integer arithmetic.
//!
//! The schedules of both schemes (WHIR's queries, OOD samples and grinding,
//! TensorRs's query count and matrix shape) are derived on both sides from
//! the 8- or 6-byte parameter header. A proof carries no schedule, so the
//! prover and every verifier must derive the same one bit for bit. IEEE 754
//! rounds `+ − × ÷` correctly, but not `log2` or `exp2`: two libm builds may
//! differ by an ulp, and an ulp across a `ceil` would be a different shape
//! and a rejected honest proof. Here every value is an `i128` with
//! [`FRAC`] fractional bits and every operation is integer arithmetic, so
//! the result is the same on every machine.
//!
//! Accuracy: `log2` of a ratio is exact to about `2^-46`, far below the
//! margins the schedules round across (`tests/schedule.rs` holds every
//! derived shape equal to the f64 derivation over a sweep).

use std::cmp::Ordering;
use std::ops::{Add, Neg, Sub};
use std::sync::OnceLock;

/// Fractional bits.
pub const FRAC: u32 = 48;
const ONE: i128 = 1 << FRAC;
/// The mantissa format of the inner loops: `[1, 2)` as `Q62`.
const M: u32 = 62;

/// A real number as `raw / 2^FRAC`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Fx(pub i128);

impl Fx {
    /// Stands for `log2 0`: below every finite value the schedules meet,
    /// and far enough from `i128::MIN` that no sum here overflows.
    pub const NEG_INF: Fx = Fx(i128::MIN / 4);
    pub const ZERO: Fx = Fx(0);

    pub fn int(n: i128) -> Fx {
        Fx(n << FRAC)
    }

    /// `n / 2`.
    pub fn half(n: i128) -> Fx {
        Fx(n << (FRAC - 1))
    }

    pub fn is_neg_inf(self) -> bool {
        self.0 <= i128::MIN / 8
    }

    /// `self · n`.
    pub fn times(self, n: i128) -> Fx {
        Fx(self.0 * n)
    }

    /// The least integer `≥ self`.
    pub fn ceil(self) -> i128 {
        (self.0 + ONE - 1) >> FRAC
    }

    /// The least integer `≥ self / d`, for `self ≥ 0` and `d > 0`: the
    /// quotient of the two raw values, rounded up exactly.
    pub fn ceil_div(self, d: Fx) -> i128 {
        assert!(
            self.0 >= 0 && d.0 > 0,
            "ceil_div of a negative or by a non-positive"
        );
        (self.0 + d.0 - 1) / d.0
    }

    pub fn max(self, o: Fx) -> Fx {
        if self >= o { self } else { o }
    }

    /// For reports and tests only: nothing derived depends on it.
    pub fn to_f64(self) -> f64 {
        if self.is_neg_inf() {
            return f64::NEG_INFINITY;
        }
        self.0 as f64 / ONE as f64
    }
}

impl Add for Fx {
    type Output = Fx;
    fn add(self, o: Fx) -> Fx {
        Fx(self.0 + o.0)
    }
}

impl Sub for Fx {
    type Output = Fx;
    fn sub(self, o: Fx) -> Fx {
        Fx(self.0 - o.0)
    }
}

impl Neg for Fx {
    type Output = Fx;
    fn neg(self) -> Fx {
        Fx(-self.0)
    }
}

fn floor_log2(x: u128) -> i128 {
    127 - i128::from(x.leading_zeros())
}

/// `num / (den · 2^k)` as `Q62`, for `num, den < 2^64`.
fn mantissa(num: u128, den: u128, k: i128) -> u128 {
    if k >= 0 {
        (num << M) / (den << k)
    } else {
        (num << (i128::from(M) - k)) / den
    }
}

/// `log2(num / den)`, rounded down at `2^-FRAC` (errors of the repeated
/// squaring add a few units more, always the same ones).
pub fn log2_ratio(mut num: u128, mut den: u128) -> Fx {
    assert!(num > 0 && den > 0, "log2 of zero");
    let mut e: i128 = 0;
    while num >= 1 << 64 {
        num >>= 1;
        e += 1;
    }
    while den >= 1 << 64 {
        den >>= 1;
        e -= 1;
    }
    let mut k = floor_log2(num) - floor_log2(den);
    let mut y = mantissa(num, den, k);
    if y < 1 << M {
        k -= 1;
        y = mantissa(num, den, k);
    }
    // y ∈ [1, 2): each squaring yields the next fractional bit
    let mut frac: i128 = 0;
    for _ in 0..FRAC {
        y = (y * y) >> M;
        frac <<= 1;
        if y >= 2 << M {
            y >>= 1;
            frac |= 1;
        }
    }
    Fx(((e + k) << FRAC) + frac)
}

/// `log2 n`.
pub fn log2_int(n: u128) -> Fx {
    log2_ratio(n, 1)
}

/// `log2((2^s_0 + 2^s_1 + …) / 2^d)` with each exponent in the same scale:
/// a sum of powers of two whose terms below `2^-120` relative to the
/// denominator are dropped (they move nothing at `2^-FRAC`).
pub fn log2_pow_sum(exps: &[i128], d: i128) -> Fx {
    const S: i128 = 120;
    let shift = S - d; // the scale in which the denominator is 2^S
    let num: u128 = exps
        .iter()
        .map(|&x| x + shift)
        .filter(|&x| x >= 0)
        .map(|x| 1u128 << x)
        .sum();
    log2_ratio(num, 1 << S)
}

fn isqrt(n: u128) -> u128 {
    if n < 2 {
        return n;
    }
    let mut x = 1u128 << (floor_log2(n) / 2 + 1);
    loop {
        let y = (x + n / x) / 2;
        if y >= x {
            return x;
        }
        x = y;
    }
}

/// `2^(2^-j)` as `Q62`, `j = 0..=FRAC`, each the integer square root of
/// the one before.
fn roots() -> &'static [u128; FRAC as usize + 1] {
    static R: OnceLock<[u128; FRAC as usize + 1]> = OnceLock::new();
    R.get_or_init(|| {
        let mut r = [0u128; FRAC as usize + 1];
        r[0] = 2 << M;
        for j in 1..r.len() {
            r[j] = isqrt(r[j - 1] << M);
        }
        r
    })
}

/// `2^x` as `Q62`, for `x ≤ 0` (zero below `2^-63`).
fn exp2_q62(x: Fx) -> u128 {
    debug_assert!(x.0 <= 0);
    if x.is_neg_inf() {
        return 0;
    }
    let n = x.0 >> FRAC; // floor
    let f = x.0 - (n << FRAC); // [0, 1)
    let r = roots();
    let mut y: u128 = 1 << M;
    for j in 1..=FRAC {
        if (f >> (FRAC - j)) & 1 == 1 {
            y = (y * r[j as usize]) >> M;
        }
    }
    let s = -n;
    if s >= 64 { 0 } else { y >> s }
}

/// `log2(2^a + 2^b)`.
pub fn log2_add(a: Fx, b: Fx) -> Fx {
    if a.is_neg_inf() {
        return b;
    }
    if b.is_neg_inf() {
        return a;
    }
    let (hi, lo) = match a.cmp(&b) {
        Ordering::Less => (b, a),
        _ => (a, b),
    };
    hi + log2_ratio((1 << M) + exp2_q62(lo - hi), 1 << M)
}
