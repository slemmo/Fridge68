//! The 68882's elementary functions and packed decimal, worked out with
//! 128-bit mantissas and rounded once at the end. The chip's own results can
//! differ from these in the last bits of an extended number.

use crate::float80::*;

const BIAS: i32 = 0x3fff;

const fn k(e: i32, m: u128) -> Num {
    Num { s: false, e: BIAS + e, m }
}
const ONE_N: Num = k(0, 1 << 127);
const PI_2: Num = k(0, 0xc90fdaa22168c234c4c6628b80dc1cd1);
const PI_2_LOW: Num = k(-130, 0xa4093822299f31d0082efa98ec4e6c89);
const LN2: Num = k(-1, 0xb17217f7d1cf79abc9e3b39803f2f6af);
const LN10: Num = k(1, 0x935d8dddaaa8ac16ea56d62b82d30a28);
const LOG10_2: Num = k(-2, 0x9a209a84fbcff7988f8959ac0b7c9178);
const LOG10_E: Num = k(-2, 0xde5bd8a937287195355baaafad33dc32);
const LOG2_E: Num = k(0, 0xb8aa3b295c17f0bbbe87fed0691d3e88);
const E: Num = k(1, 0xadf85458a2bb4a9aafdc5620273d3cf1);

fn high_product(a: u128, b: u128) -> u128 {
    let (ah, al, bh, bl) = (a >> 64, a & u64::MAX as u128, b >> 64, b & u64::MAX as u128);
    let (m1, m2, l) = (ah * bl, al * bh, al * bl);
    let mid = (m1 & u64::MAX as u128) + (m2 & u64::MAX as u128) + (l >> 64);
    ah * bh + (m1 >> 64) + (m2 >> 64) + (mid >> 64)
}
fn mul(a: Num, b: Num) -> Num {
    Num { s: a.s != b.s, e: a.e + b.e - BIAS + 1, m: high_product(a.m, b.m) }.norm().unwrap()
}
fn neg(a: Num) -> Num {
    Num { s: !a.s, ..a }
}
/// Sums may vanish, which these functions treat as a very small number.
fn add(a: Num, b: Num) -> Num {
    add_num(a, b).unwrap_or(Num { s: false, e: -(1 << 20), m: 1 << 127 })
}
fn sub(a: Num, b: Num) -> Num {
    add(a, neg(b))
}
fn div(a: Num, b: Num) -> Num {
    // A 64-bit reciprocal, then Newton's step.
    let y = 1u128 << 127;
    let r = y / ((b.m >> 64) + 1);
    let mut x = Num { s: b.s, e: 2 * BIAS - b.e, m: r << 63 }.norm().unwrap();
    x.e = BIAS - (b.e - BIAS) - 1 + (r >> 64 != 0) as i32;
    x.m = r << r.leading_zeros();
    for _ in 0..2 {
        let err = sub(ONE_N, mul(b, x));
        x = add(x, mul(x, err));
    }
    mul(a, x)
}
fn small(n: u32) -> Num {
    let k = (n as u128).leading_zeros();
    Num { s: false, e: BIAS + 127 - k as i32, m: (n as u128) << k }
}
fn div_small(a: Num, n: u32) -> Num {
    let n = n as u128;
    let k = n.leading_zeros();
    let (q, r) = (a.m / n, a.m % n);
    // 128 - k bits were lost; bring some of the remainder back.
    let up = 127 - k;
    let q = if up == 0 { q } else { q << up | (r << up) / n };
    Num { s: a.s, e: a.e - up as i32, m: q }.norm().unwrap()
}
fn sqrt(a: Num) -> Num {
    let r = sqrt_num(Num { s: false, ..a });
    // One more step for the lower half.
    let r = add(r, div(a, r));
    Num { e: r.e - 1, ..r }
}
fn tiny(t: Num, sum: Num) -> bool {
    t.e < sum.e - 130
}
fn double(a: Num) -> Num {
    Num { e: a.e + 1, ..a }
}
fn halve(a: Num) -> Num {
    Num { e: a.e - 1, ..a }
}
/// The nearest integer, for arguments below 2^63.
fn nearest(a: Num) -> i64 {
    let whole = a.e - BIAS + 1;
    if whole < 0 {
        return 0;
    }
    if whole == 0 {
        return if a.s { -1 } else { 1 };
    }
    let whole = whole.min(63);
    let v = (a.m >> (128 - whole)) as i64 + (a.m >> (127 - whole) & 1) as i64;
    if a.s { -v } else { v }
}
fn integer(n: i64) -> Option<Num> {
    Num { s: n < 0, e: BIAS + 127, m: n.unsigned_abs() as u128 }.norm()
}

/// e^r - 1 for |r| below 0.7.
fn expm1_small(r: Num) -> Num {
    let (mut t, mut sum) = (r, r);
    for i in 2..60 {
        t = div_small(mul(t, r), i);
        if tiny(t, sum) {
            break;
        }
        sum = add(sum, t);
    }
    sum
}
/// e^x as (mantissa near 1, power of two).
fn exp(x: Num) -> Num {
    let n = nearest(mul(x, LOG2_E));
    let r = match integer(n) {
        Some(k) => sub(x, mul(k, LN2)),
        None => x,
    };
    let v = add(ONE_N, expm1_small(r));
    Num { e: v.e + n as i32, ..v }
}
fn expm1(x: Num) -> Num {
    if x.e < BIAS - 1 { expm1_small(x) } else { sub(exp(x), ONE_N) }
}
/// Inverse hyperbolic tangent by its series, for small arguments.
fn atanh_series(x: Num) -> Num {
    let x2 = mul(x, x);
    let (mut p, mut sum) = (x, x);
    for i in 1..80 {
        p = mul(p, x2);
        let t = div_small(p, 2 * i + 1);
        if tiny(t, sum) {
            break;
        }
        sum = add(sum, t);
    }
    sum
}
fn ln(x: Num) -> Num {
    let (mut n, mut m) = (x.e - BIAS, Num { s: false, e: BIAS, m: x.m });
    if m.m > 0xb504f333f9de6484597d89b3754abe9f {
        n += 1;
        m.e -= 1;
    }
    let up = add_num(m, neg(ONE_N));
    let part = up.map(|u| double(atanh_series(div(u, add(m, ONE_N)))));
    let whole = integer(n as i64).map(|n| mul(n, LN2));
    match (part, whole) {
        (Some(a), Some(b)) => add(a, b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => unreachable!("ln 1 is handled by the caller"),
    }
}
/// ln(1 + x)
fn ln1p(x: Num) -> Num {
    if x.e < BIAS - 2 { double(atanh_series(div(x, add(x, small(2))))) } else { ln(add(x, ONE_N)) }
}
fn atan(x: Num) -> Num {
    let a = Num { s: false, ..x };
    let v = if a.e >= BIAS {
        sub(PI_2, atan_small(div(ONE_N, a)))
    } else {
        atan_small(a)
    };
    Num { s: x.s, ..v }
}
fn atan_small(x: Num) -> Num {
    // atan x = 2 atan(x / (1 + sqrt(1 + x^2))), three times
    let (mut x, mut times) = (x, 0);
    while x.e >= BIAS - 4 {
        x = div(x, add(ONE_N, sqrt(add(ONE_N, mul(x, x)))));
        times += 1;
    }
    let x2 = neg(mul(x, x));
    let (mut p, mut sum) = (x, x);
    for i in 1..60 {
        p = mul(p, x2);
        let t = div_small(p, 2 * i + 1);
        if tiny(t, sum) {
            break;
        }
        sum = add(sum, t);
    }
    Num { e: sum.e + times, ..sum }
}
/// Sine and cosine.
fn sin_cos(x: Num) -> (Num, Num) {
    let (mut r, mut q) = (x, 0);
    if x.e >= BIAS - 1 {
        if x.e < BIAS + 62 {
            q = nearest(div(x, PI_2));
        } else {
            // Take out multiples of 2 pi the way the chip does, by subtraction.
            let y = double(double(PI_2));
            let (mut left, d) = (x.m >> 1, y.m >> 1);
            for _ in 0..=(x.e - y.e) {
                if left >= d {
                    left -= d;
                }
                left <<= 1;
            }
            r = Num { s: x.s, e: y.e, m: left }.norm().unwrap_or(Num { s: false, e: 0, m: 1 << 127 });
            q = nearest(div(r, PI_2));
        }
        if let Some(n) = integer(q) {
            r = sub(sub(r, mul(n, PI_2)), mul(n, PI_2_LOW));
        }
    }
    let r2 = neg(mul(r, r));
    let series = |first: Num, from: u32| {
        let (mut t, mut sum) = (first, first);
        let mut i = from;
        while i < 60 {
            t = div_small(mul(t, r2), i * (i + 1));
            if tiny(t, sum) {
                break;
            }
            sum = add(sum, t);
            i += 2;
        }
        sum
    };
    let (s, c) = (series(r, 2), series(ONE_N, 1));
    match q & 3 {
        0 => (s, c),
        1 => (c, neg(s)),
        2 => (neg(s), neg(c)),
        _ => (neg(c), s),
    }
}

impl Ctx {
    fn inexact(&mut self, n: Num) -> X {
        // The true value is never exactly representable.
        self.round(Num { m: n.m | 1, ..n })
    }
    fn overflow(&mut self, s: bool) -> X {
        self.round(Num { s, e: 1 << 20, m: 1 << 127 | 1 })
    }
    fn underflow(&mut self, s: bool) -> X {
        self.round(Num { s, e: -(1 << 20), m: 1 << 127 | 1 })
    }

    /// The function selected by the command word's opmode.
    pub fn function(&mut self, op: u32, v: X) -> X {
        if v.is_nan() {
            return self.special(v);
        }
        let s = v.sign();
        if v.is_inf() {
            return match op {
                0x02 | 0x08 | 0x10 | 0x11 | 0x12 => match (op, s) {
                    (0x08, true) => ONE.neg(),
                    (0x02 | 0x08, _) => X::inf(s),
                    (_, true) => ZERO,
                    _ => X::inf(false),
                },
                0x06 | 0x14..=0x16 if !s => X::inf(false),
                0x09 => X { se: (s as u16) << 15 | 0x3fff, m: 1 << 63 },
                0x0a => self.inexact(Num { s, ..PI_2 }),
                0x19 => X::inf(false),
                _ => self.invalid(),
            };
        }
        if v.is_zero() {
            return match op {
                0x10..=0x12 | 0x19 | 0x1d => ONE,
                0x14..=0x16 => {
                    self.exc |= DZ;
                    X::inf(true)
                }
                0x1c => self.inexact(PI_2),
                _ => X::zero(s),
            };
        }
        let x = v.num();
        let below_one = x.e < BIAS;
        let one = x.e == BIAS && x.m == 1 << 127;
        // Where f(x) = x to more places than there are.
        if x.e < BIAS - 66 && matches!(op, 0x02 | 0x06 | 0x08 | 0x09 | 0x0a | 0x0c | 0x0d | 0x0e | 0x0f) {
            return self.inexact(x);
        }
        let huge = x.e > BIAS + 15;
        match op {
            0x02 | 0x08 | 0x10 | 0x11 | 0x12 | 0x19 if huge => match (op, s) {
                (0x02, _) => self.overflow(s),
                (0x19, _) => self.overflow(false),
                (0x08, true) => self.inexact(sub(k(-100, 1 << 127), ONE_N)),
                (_, false) => self.overflow(false),
                _ => self.underflow(false),
            },
            0x02 => {
                let a = expm1(Num { s: false, ..x });
                // (a + a / (a + 1)) / 2
                let v = halve(add(a, div(a, add(a, ONE_N))));
                self.inexact(Num { s, ..v })
            }
            0x19 => {
                let a = exp(x);
                self.inexact(halve(add(a, div(ONE_N, a))))
            }
            0x09 => {
                if x.e > BIAS + 7 {
                    return self.inexact(Num { s, ..sub(ONE_N, k(-100, 1 << 127)) });
                }
                let a = expm1(double(Num { s: false, ..x }));
                self.inexact(Num { s, ..div(a, add(a, small(2))) })
            }
            0x08 => self.inexact(expm1(x)),
            0x10 => self.inexact(exp(x)),
            0x11 | 0x12 => {
                // Whole powers are exact.
                let n = nearest(x);
                let whole = integer(n).is_some_and(|i| i.s == x.s && i.e == x.e && i.m == x.m);
                if whole && op == 0x11 {
                    return self.round(Num { s: false, e: BIAS + n as i32, m: 1 << 127 });
                }
                if whole && (0..=38).contains(&n) {
                    return self.round(power_of_ten(n as i32));
                }
                let r = match integer(n).filter(|_| op == 0x11) {
                    Some(i) => add_num(x, neg(i)).unwrap(),
                    None => x,
                };
                let mut v = exp(mul(r, if op == 0x11 { LN2 } else { LN10 }));
                if op == 0x11 {
                    v.e += n as i32;
                }
                self.inexact(v)
            }
            0x06 => {
                if s && one {
                    self.exc |= DZ;
                    return X::inf(true);
                }
                if s && !below_one {
                    return self.invalid();
                }
                self.inexact(ln1p(x))
            }
            0x14..=0x16 => {
                if s {
                    return self.invalid();
                }
                if one {
                    return ZERO;
                }
                if op == 0x16 && x.m == 1 << 127 {
                    return X::from_i32(x.e - BIAS);
                }
                let v = ln(x);
                self.inexact(match op {
                    0x14 => v,
                    0x15 => mul(v, LOG10_E),
                    _ => mul(v, LOG2_E),
                })
            }
            0x0a => self.inexact(atan(x)),
            0x0c | 0x0d | 0x1c if !below_one => {
                if !one {
                    return self.invalid();
                }
                match (op, s) {
                    (0x0c, _) => self.inexact(Num { s, ..PI_2 }),
                    (0x1c, false) => ZERO,
                    (0x1c, true) => self.inexact(double(PI_2)),
                    _ => {
                        self.exc |= DZ;
                        X::inf(s)
                    }
                }
            }
            0x0c => {
                let c = sqrt(mul(sub(ONE_N, x), add(ONE_N, x)));
                self.inexact(atan(div(x, c)))
            }
            0x1c => {
                let t = sqrt(div(sub(ONE_N, x), add(ONE_N, x)));
                self.inexact(double(atan(t)))
            }
            0x0d => {
                let a = Num { s: false, ..x };
                let v = if a.e < BIAS - 3 {
                    atanh_series(a)
                } else {
                    halve(ln(div(add(ONE_N, a), sub(ONE_N, a))))
                };
                self.inexact(Num { s, ..v })
            }
            0x0e => self.inexact(sin_cos(x).0),
            0x1d => self.inexact(sin_cos(x).1),
            0x0f => {
                let (a, b) = sin_cos(x);
                self.inexact(div(a, b))
            }
            _ => unreachable!(),
        }
    }
    /// Sine and cosine of one argument, for FSINCOS.
    pub fn sincos(&mut self, v: X) -> (X, X) {
        let c = self.function(0x1d, v);
        (self.function(0x0e, v), c)
    }

    /// The constants in the chip's ROM.
    pub fn constant(&mut self, n: u32) -> X {
        let v = match n {
            0 => double(PI_2),
            0x0b => {
                // This one is stored without rounding up.
                Num { m: LOG10_2.m, ..LOG10_2 }
            }
            0x0c => E,
            0x0d => LOG2_E,
            0x0e => LOG10_E,
            0x30 => LN2,
            0x31 => LN10,
            0x32 => ONE_N,
            0x33..=0x3f => power_of_ten(1 << (n - 0x33)),
            _ => return ZERO,
        };
        self.round(v)
    }

    // ---- packed decimal ------------------------------------------------------------------

    pub fn from_packed(&mut self, w: [u32; 3]) -> X {
        let s = w[0] >> 31 != 0;
        if w[0] >> 16 & 0x7fff == 0x7fff {
            return X { se: (s as u16) << 15 | 0x7fff, m: (w[1] as u64) << 32 | w[2] as u64 };
        }
        let mut m = (w[0] & 15) as u64;
        for w in [w[1], w[2]] {
            for i in (0..8).rev() {
                m = m * 10 + (w >> (4 * i) & 15) as u64;
            }
        }
        let e = (w[0] >> 24 & 15) as i32 * 100 + (w[0] >> 20 & 15) as i32 * 10 + (w[0] >> 16 & 15) as i32;
        let e = if w[0] >> 30 & 1 != 0 { -e } else { e } - 16;
        let Some(n) = (Num { s, e: BIAS + 127, m: m as u128 }).norm() else { return X::zero(s) };
        let (v, exact) = match e {
            0 => (n, true),
            1.. => (mul(n, power_of_ten(e)), e <= 27),
            _ => (div(n, power_of_ten(-e)), false),
        };
        let mut c = Ctx::new(Prec::Ext, self.mode);
        // Division leaves noise far below the result; 0.5 must stay 0.5.
        let near = v.m.checked_add(1 << 12).map_or(v, |m| Num { m: m & !0x1fff, ..v });
        let clean = !exact && near.m << 64 == 0;
        let r = c.round(if clean { near } else { v });
        if c.exc & INEX2 != 0 {
            self.exc |= INEX1;
        }
        r
    }
    /// `factor` positive: significant digits. Otherwise digits after the point.
    pub fn to_packed(&mut self, v: X, factor: i32) -> [u32; 3] {
        let top = (v.sign() as u32) << 31;
        if v.is_nan() || v.is_inf() {
            let v = self.special(v);
            return [top | 0x7fff_0000, (v.m >> 32) as u32, v.m as u32];
        }
        if v.is_zero() {
            return [top, 0, 0];
        }
        let x = Num { s: false, ..v.num() };
        // Guess the decimal exponent, then correct it.
        let mut e = ((x.e - BIAS) as f64 * std::f64::consts::LOG10_2 + (x.m as f64 / 2f64.powi(127)).log10()).floor() as i32;
        let mut factor = factor;
        if factor > 17 {
            factor = 17;
            self.exc |= OPERR;
        }
        loop {
            let digits = if factor > 0 { factor } else { (e + 1 - factor).clamp(1, 17) };
            let shift = digits - 1 - e;
            let scaled = if shift >= 0 { mul(x, power_of_ten(shift)) } else { div(x, power_of_ten(-shift)) };
            let whole = scaled.e - BIAS + 1;
            let (mut n, rest) = if whole <= 0 {
                (0, scaled.m)
            } else {
                (scaled.m >> (128 - whole), scaled.m << whole)
            };
            // Allow for the noise of the scaling.
            let exact = rest < 1 << 80 || rest > u128::MAX - (1 << 80);
            if rest > u128::MAX - (1 << 80) {
                n += 1;
            }
            if n >= 10u128.pow(digits as u32) {
                e += 1;
                continue;
            }
            if n < 10u128.pow(digits as u32 - 1) {
                e -= 1;
                continue;
            }
            if !exact {
                self.exc |= INEX2;
                let half = 1u128 << 127;
                let tie = rest.abs_diff(half) < 1 << 80;
                n += match self.mode {
                    Mode::Nearest => (if tie { n & 1 != 0 } else { rest > half }) as u128,
                    Mode::Zero => 0,
                    Mode::Down => v.sign() as u128,
                    Mode::Up => !v.sign() as u128,
                };
                if n == 10u128.pow(digits as u32) {
                    n /= 10;
                    e += 1;
                }
            }
            let mut n = n * 10u128.pow(17 - digits as u32);
            let mut out = [0u32; 3];
            for i in 0..16 {
                out[2 - i / 8] |= ((n % 10) as u32) << (4 * (i % 8));
                n /= 10;
            }
            let a = e.unsigned_abs();
            out[0] = top
                | ((e < 0) as u32) << 30
                | (a / 100 % 10) << 24
                | (a / 10 % 10) << 20
                | (a % 10) << 16
                | (a / 1000) << 12
                | n as u32;
            if a > 999 {
                self.exc |= OPERR;
            }
            return out;
        }
    }
}

fn power_of_ten(n: i32) -> Num {
    let mut v = ONE_N;
    let mut p = small(10);
    let mut n = n;
    while n > 0 {
        if n & 1 != 0 {
            v = mul(v, p);
        }
        p = mul(p, p);
        n >>= 1;
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn x(v: f64) -> X {
        X::from_f64_bits(v.to_bits())
    }
    fn f(v: X) -> f64 {
        f64::from_bits(Ctx::new(Prec::Double, Mode::Nearest).to_f64_bits(v))
    }
    fn close(a: f64, b: f64) -> bool {
        // macOS's own tan is almost two units in the last place off at 60.502.
        a == b || (a - b).abs() <= b.abs() * 4.5e-16
    }

    #[test]
    fn functions_agree_with_the_host() {
        type F = fn(f64) -> f64;
        let all: [(u32, F, f64, f64); 21] = [
            (0x02, f64::sinh, -50.0, 50.0),
            (0x06, f64::ln_1p, -0.99, 50.0),
            (0x06, f64::ln_1p, -1e-5, 1e-5),
            (0x08, f64::exp_m1, -20.0, 20.0),
            (0x08, f64::exp_m1, -1e-6, 1e-6),
            (0x09, f64::tanh, -8.0, 8.0),
            (0x0a, f64::atan, -20.0, 20.0),
            (0x0a, f64::atan, -1.0, 1.0),
            (0x0c, f64::asin, -1.0, 1.0),
            (0x0d, f64::atanh, -0.1, 0.1),
            (0x0e, f64::sin, -100.0, 100.0),
            (0x0f, f64::tan, -100.0, 100.0),
            (0x10, f64::exp, -300.0, 300.0),
            (0x11, f64::exp2, -300.0, 300.0),
            (0x14, f64::ln, 0.0, 10.0),
            (0x15, f64::log10, 0.0, 1e10),
            (0x16, f64::log2, 0.0, 3.0),
            (0x19, f64::cosh, -50.0, 50.0),
            (0x1c, f64::acos, -1.0, 1.0),
            (0x1d, f64::cos, -100.0, 100.0),
            (0x1d, f64::cos, -1e15, 1e15),
        ];
        for (op, host, lo, hi) in all {
            for i in 1..400 {
                let a = lo + (hi - lo) * i as f64 / 400.0 + (hi - lo) * 1e-5;
                let r = f(Ctx::new(Prec::Ext, Mode::Nearest).function(op, x(a)));
                assert!(close(r, host(a)), "op {op:02x} of {a}: {r} but {}", host(a));
            }
        }
    }
    #[test]
    fn arithmetic_agrees_with_the_host() {
        let mut seed = 1u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for i in 0..200_000 {
            let (mut a, mut b) = (f64::from_bits(next()), f64::from_bits(next()));
            if i & 1 != 0 {
                // Near each other, for cancellation.
                a = (next() >> 40) as f64 / 1024.0;
                b = (next() >> 44) as f64 / 64.0 - 1000.0;
            }
            if !a.is_finite() || !b.is_finite() {
                continue;
            }
            let mut c = Ctx::new(Prec::Double, Mode::Nearest);
            for (got, want) in [
                (c.add(x(a), x(b)), a + b),
                (c.sub(x(a), x(b)), a - b),
                (c.mul(x(a), x(b)), a * b),
                (c.div(x(a), x(b)), a / b),
                (c.sqrt(x(a.abs())), a.abs().sqrt()),
            ] {
                assert_eq!(f(got).to_bits(), want.to_bits(), "{a:e} {b:e}: {:e}, not {want:e}", f(got));
            }
            if (a / b).abs() < 1e300 {
                assert_eq!(f(c.remainder(x(a), x(b), false).0), a % b, "{a:e} rem {b:e}");
            }
            assert_eq!(compare(x(a), x(b)), a.partial_cmp(&b).unwrap());
        }
    }
    #[test]
    fn packed_decimal() {
        let mut c = Ctx::new(Prec::Ext, Mode::Nearest);
        assert_eq!(c.to_packed(x(-1234.5), 17), [0x8003_0001, 0x2345_0000, 0]);
        assert_eq!(c.exc, 0);
        assert_eq!(c.to_packed(x(0.001), 3), [0x4003_0001, 0, 0]);
        assert_eq!(c.to_packed(x(99.96), -1), [0x0002_0001, 0, 0]);
        for v in [0.5, 1.0, 1e10, 123456789.0, 0.1, 1e-200, 9.99e250] {
            let mut c = Ctx::new(Prec::Ext, Mode::Nearest);
            let p = c.to_packed(x(v), 17);
            assert_eq!(f(c.from_packed(p)), v, "{p:x?}");
        }
        let mut c = Ctx::new(Prec::Ext, Mode::Nearest);
        assert_eq!(c.from_packed([0x4001_0005, 0, 0]), x(0.5));
        assert_eq!(c.exc, 0);
    }
}
