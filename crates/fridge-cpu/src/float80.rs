//! 80-bit extended arithmetic with the rounding, special values and status
//! bits of the 68881 and 68882.

use crate::state;
use std::cmp::Ordering;

/// The register image: sign and exponent, then the mantissa with its explicit
/// integer bit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct X {
    pub se: u16,
    pub m: u64,
}

// Exception status bits, as in the FPSR.
pub const BSUN: u32 = 0x8000;
pub const SNAN: u32 = 0x4000;
pub const OPERR: u32 = 0x2000;
pub const OVFL: u32 = 0x1000;
pub const UNFL: u32 = 0x0800;
pub const DZ: u32 = 0x0400;
pub const INEX2: u32 = 0x0200;
pub const INEX1: u32 = 0x0100;

pub const NAN: X = X { se: 0x7fff, m: u64::MAX };
pub const ZERO: X = X { se: 0, m: 0 };
pub const ONE: X = X { se: 0x3fff, m: 1 << 63 };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prec {
    Ext,
    Single,
    Double,
    /// 24 bits of mantissa with the full exponent range.
    SingleMantissa,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Nearest,
    Zero,
    Down,
    Up,
}
/// Rounding control, and the exceptions collected on the way.
#[derive(Clone, Copy, Debug)]
pub struct Ctx {
    pub prec: Prec,
    pub mode: Mode,
    pub exc: u32,
}
impl Ctx {
    pub fn new(prec: Prec, mode: Mode) -> Self {
        Ctx { prec, mode, exc: 0 }
    }
    pub fn from_fpcr(v: u32) -> Self {
        let prec = [Prec::Ext, Prec::Single, Prec::Double, Prec::Double][v as usize >> 6 & 3];
        let mode = [Mode::Nearest, Mode::Zero, Mode::Down, Mode::Up][v as usize >> 4 & 3];
        Self::new(prec, mode)
    }
}

/// A finite number that is not zero: `m` has its top bit set and the value is
/// m / 2^127 * 2^(e - 16383).
#[derive(Clone, Copy, Debug)]
pub struct Num {
    pub s: bool,
    pub e: i32,
    pub m: u128,
}

impl X {
    pub fn sign(self) -> bool {
        self.se >> 15 != 0
    }
    fn exp(self) -> u16 {
        self.se & 0x7fff
    }
    pub fn is_nan(self) -> bool {
        self.exp() == 0x7fff && self.m << 1 != 0
    }
    pub fn is_inf(self) -> bool {
        self.exp() == 0x7fff && self.m << 1 == 0
    }
    pub fn is_snan(self) -> bool {
        self.is_nan() && self.m >> 62 & 1 == 0
    }
    pub fn is_zero(self) -> bool {
        self.exp() != 0x7fff && self.m == 0
    }
    pub fn zero(s: bool) -> X {
        X { se: (s as u16) << 15, m: 0 }
    }
    pub fn inf(s: bool) -> X {
        X { se: (s as u16) << 15 | 0x7fff, m: 0 }
    }
    pub fn neg(self) -> X {
        X { se: self.se ^ 0x8000, m: self.m }
    }
    pub fn abs(self) -> X {
        X { se: self.se & 0x7fff, m: self.m }
    }
    /// Finite and not zero only.
    pub fn num(self) -> Num {
        let k = self.m.leading_zeros();
        Num { s: self.sign(), e: self.exp() as i32 - k as i32, m: (self.m as u128) << (64 + k) }
    }
    pub fn from_i32(v: i32) -> X {
        if v == 0 {
            return ZERO;
        }
        let m = v.unsigned_abs() as u64;
        let k = m.leading_zeros();
        X { se: (0x3fff + 63 - k) as u16 | ((v < 0) as u16) << 15, m: m << k }
    }
    pub fn from_f32_bits(v: u32) -> X {
        let (s, e, f) = ((v >> 31) as u16, v >> 23 & 0xff, (v & 0x7f_ffff) as u64);
        Self::widen(s, e, f << 40, 0xff, 0x3f80)
    }
    pub fn from_f64_bits(v: u64) -> X {
        let (s, e, f) = ((v >> 63) as u16, (v >> 52) as u32 & 0x7ff, v & 0xf_ffff_ffff_ffff);
        Self::widen(s, e, f << 11, 0x7ff, 0x3c00)
    }
    fn widen(s: u16, e: u32, f: u64, max: u32, bias: u32) -> X {
        let s = s << 15;
        if e == max {
            return X { se: s | 0x7fff, m: if f == 0 { 0 } else { f | 1 << 63 } };
        }
        if e != 0 {
            return X { se: s | (e + bias) as u16, m: f | 1 << 63 };
        }
        if f == 0 {
            return X { se: s, m: 0 };
        }
        let k = f.leading_zeros();
        X { se: s | (bias + 1 - k) as u16, m: f << k }
    }
}

impl Num {
    /// Put the leading bit back on top.
    pub fn norm(mut self) -> Option<Num> {
        if self.m == 0 {
            return None;
        }
        let k = self.m.leading_zeros();
        self.m <<= k;
        self.e -= k as i32;
        Some(self)
    }
}

/// Shift right, keeping a trace of what falls off in the lowest bit.
fn sticky(m: u128, n: u32) -> u128 {
    if n == 0 {
        m
    } else if n > 127 {
        (m != 0) as u128
    } else {
        m >> n | (m << (128 - n) != 0) as u128
    }
}

/// Round `m` to `bits` significant places from the top. Returns the mantissa,
/// whether it overflowed into the next power of two, and whether it is exact.
fn round_bits(s: bool, m: u128, bits: u32, mode: Mode) -> (u128, bool, bool) {
    let low = 128 - bits;
    let rem = m & ((1 << low) - 1);
    let kept = m - rem;
    if rem == 0 {
        return (kept, false, true);
    }
    let half = 1 << (low - 1);
    let up = match mode {
        Mode::Nearest => rem > half || rem == half && kept >> low & 1 != 0,
        Mode::Zero => false,
        Mode::Down => s,
        Mode::Up => !s,
    };
    if !up {
        return (kept, false, false);
    }
    match kept.checked_add(1 << low) {
        Some(v) => (v, false, false),
        None => (1 << 127, true, false),
    }
}

impl Ctx {
    /// Round an exact (or sticky) value to the selected precision and range.
    pub fn round(&mut self, n: Num) -> X {
        let (bits, emin, emax) = match self.prec {
            Prec::Ext => (64, 0, 0x7ffe),
            Prec::Double => (53, 0x3c01, 0x43fe),
            Prec::Single => (24, 0x3f81, 0x407e),
            Prec::SingleMantissa => (24, 0, 0x7ffe),
        };
        let Num { s, mut e, mut m } = n;
        if e < emin {
            self.exc |= UNFL;
            m = sticky(m, (emin - e) as u32);
            e = emin;
        }
        let (mut m, carry, exact) = round_bits(s, m, bits, self.mode);
        if !exact {
            self.exc |= INEX2;
        }
        e += carry as i32;
        if e > emax {
            self.exc |= OVFL;
            let away = match self.mode {
                Mode::Nearest => true,
                Mode::Zero => false,
                Mode::Down => s,
                Mode::Up => !s,
            };
            if away {
                return X::inf(s);
            }
            return X { se: (s as u16) << 15 | emax as u16, m: (u128::MAX << (128 - bits) >> 64) as u64 };
        }
        if m == 0 {
            return X::zero(s);
        }
        // Small singles and doubles are normal numbers in a register.
        let k = (m.leading_zeros() as i32).min(e);
        m <<= k;
        e -= k;
        X { se: (s as u16) << 15 | e as u16, m: (m >> 64) as u64 }
    }
    pub fn round_x(&mut self, v: X) -> X {
        if v.is_nan() || v.is_inf() || v.is_zero() {
            return self.special(v);
        }
        self.round(v.num())
    }
    /// NaNs become quiet; zeros and infinities get their usual form.
    pub fn special(&mut self, v: X) -> X {
        if v.is_nan() {
            if v.is_snan() {
                self.exc |= SNAN;
            }
            X { se: v.se, m: v.m | 1 << 62 }
        } else if v.is_inf() {
            X::inf(v.sign())
        } else {
            X::zero(v.sign())
        }
    }
    /// The result of a two-operand instruction if either is a NaN. The
    /// destination's is preferred.
    fn nans(&mut self, d: X, s: X) -> Option<X> {
        if !d.is_nan() && !s.is_nan() {
            return None;
        }
        if d.is_snan() || s.is_snan() {
            self.exc |= SNAN;
        }
        let v = if d.is_nan() { d } else { s };
        Some(X { se: v.se, m: v.m | 1 << 62 })
    }
    pub fn invalid(&mut self) -> X {
        self.exc |= OPERR;
        NAN
    }

    pub fn add(&mut self, d: X, s: X) -> X {
        if let Some(v) = self.nans(d, s) {
            return v;
        }
        match (d.is_inf(), s.is_inf()) {
            (true, true) if d.sign() != s.sign() => return self.invalid(),
            (true, _) => return X::inf(d.sign()),
            (_, true) => return X::inf(s.sign()),
            _ => {}
        }
        match (d.is_zero(), s.is_zero()) {
            (true, true) if d.sign() == s.sign() => return X::zero(d.sign()),
            (true, true) => return X::zero(self.mode == Mode::Down),
            (true, _) => return self.round(s.num()),
            (_, true) => return self.round(d.num()),
            _ => {}
        }
        match add_num(d.num(), s.num()) {
            Some(n) => self.round(n),
            None => X::zero(self.mode == Mode::Down),
        }
    }
    pub fn sub(&mut self, d: X, s: X) -> X {
        if s.is_nan() {
            self.add(d, s)
        } else {
            self.add(d, s.neg())
        }
    }
    pub fn mul(&mut self, d: X, s: X) -> X {
        if let Some(v) = self.nans(d, s) {
            return v;
        }
        let sign = d.sign() != s.sign();
        if d.is_inf() || s.is_inf() {
            return if d.is_zero() || s.is_zero() { self.invalid() } else { X::inf(sign) };
        }
        if d.is_zero() || s.is_zero() {
            return X::zero(sign);
        }
        let (a, b) = (d.num(), s.num());
        let m = (a.m >> 64) * (b.m >> 64);
        let n = Num { s: sign, e: a.e + b.e - 0x3fff + 1, m }.norm().unwrap();
        self.round(n)
    }
    pub fn div(&mut self, d: X, s: X) -> X {
        if let Some(v) = self.nans(d, s) {
            return v;
        }
        let sign = d.sign() != s.sign();
        match (d.is_inf(), s.is_inf()) {
            (true, true) => return self.invalid(),
            (true, _) => return X::inf(sign),
            (_, true) => return X::zero(sign),
            _ => {}
        }
        if s.is_zero() {
            if d.is_zero() {
                return self.invalid();
            }
            self.exc |= DZ;
            return X::inf(sign);
        }
        if d.is_zero() {
            return X::zero(sign);
        }
        let (a, b) = (d.num(), s.num());
        let y = b.m >> 64;
        let x = a.m >> 1; // so that the first quotient fits 64 bits
        let (q1, r1) = (x / y, x % y);
        let (q2, r2) = ((r1 << 64) / y, (r1 << 64) % y);
        let m = q1 << 64 | q2 | (r2 != 0) as u128;
        let n = Num { s: sign, e: a.e - b.e + 0x3fff, m }.norm().unwrap();
        self.round(n)
    }
    pub fn sqrt(&mut self, v: X) -> X {
        if v.is_nan() || v.is_zero() {
            return self.special(v);
        }
        if v.sign() {
            return self.invalid();
        }
        if v.is_inf() {
            return X::inf(false);
        }
        self.round(sqrt_num(v.num()))
    }
    /// FMOD and FREM. The second result is the quotient byte of the FPSR.
    pub fn remainder(&mut self, d: X, s: X, nearest: bool) -> (X, u8) {
        if let Some(v) = self.nans(d, s) {
            return (v, 0);
        }
        if d.is_inf() || s.is_zero() {
            return (self.invalid(), 0);
        }
        let sign = d.sign() != s.sign();
        let qs = (sign as u8) << 7;
        if d.is_zero() || s.is_inf() {
            return (self.round_x(d), qs);
        }
        let (a, b) = (d.num(), s.num());
        let y = b.m >> 64;
        let mut r = a.m >> 64;
        let mut q = 0u32;
        let mut n = a.e - b.e;
        if n < 0 {
            if n < -1 || !nearest {
                return (self.round(a), qs);
            }
            // Between a quarter and one of the divisor: compare with half.
            let twice_over = r > y; // |a| = r / 2, half of b = y / 2
            if !twice_over {
                return (self.round(a), qs);
            }
            let diff = Num { s: !a.s, e: b.e, m: (2 * y - r) << 63 };
            let v = diff.norm().map_or(X::zero(a.s), |n| self.round(n));
            return (v, qs | 1);
        }
        loop {
            q <<= 1;
            if r >= y {
                r -= y;
                q |= 1;
            }
            if n == 0 {
                break;
            }
            r <<= 1;
            n -= 1;
        }
        let mut s = a.s;
        if nearest && (2 * r > y || 2 * r == y && q & 1 != 0) {
            r = y - r;
            s = !s;
            q = q.wrapping_add(1);
        }
        let v = Num { s, e: b.e, m: r << 64 }.norm().map_or(X::zero(a.s), |n| self.round(n));
        (v, qs | (q & 0x7f) as u8)
    }
    /// Round to an integer in the given direction, then to the precision.
    pub fn int(&mut self, v: X, mode: Mode) -> X {
        if v.is_nan() || v.is_inf() || v.is_zero() {
            return self.special(v);
        }
        let n = v.num();
        if n.e >= 0x3fff + 63 {
            return self.round(n);
        }
        let (i, exact) = int_num(n, mode);
        if !exact {
            self.exc |= INEX2;
        }
        match i {
            Some(n) => self.round(n),
            None => X::zero(v.sign()),
        }
    }
    pub fn scale(&mut self, d: X, s: X) -> X {
        if let Some(v) = self.nans(d, s) {
            return v;
        }
        if s.is_inf() {
            return self.invalid();
        }
        if d.is_inf() || d.is_zero() {
            return self.special(d);
        }
        let mut n = d.num();
        if !s.is_zero() {
            let k = s.num();
            let by = if k.e < 0x3fff {
                0
            } else if k.e >= 0x3fff + 16 {
                1 << 17
            } else {
                (k.m >> (127 - (k.e - 0x3fff))) as i32
            };
            n.e += if k.s { -by } else { by };
        }
        self.round(n)
    }
    pub fn getexp(&mut self, v: X) -> X {
        if v.is_nan() || v.is_zero() {
            return self.special(v);
        }
        if v.is_inf() {
            return self.invalid();
        }
        X::from_i32(v.num().e - 0x3fff)
    }
    pub fn getman(&mut self, v: X) -> X {
        if v.is_nan() || v.is_zero() {
            return self.special(v);
        }
        if v.is_inf() {
            return self.invalid();
        }
        let n = v.num();
        X { se: (n.s as u16) << 15 | 0x3fff, m: (n.m >> 64) as u64 }
    }

    // ---- storing in other formats -----------------------------------------------------

    pub fn to_f32_bits(&mut self, v: X) -> u32 {
        let s = (v.sign() as u32) << 31;
        if v.is_nan() {
            let v = self.special(v);
            return s | 0x7f80_0000 | (v.m << 1 >> 41) as u32;
        }
        self.prec = Prec::Single;
        let r = self.round_x(v);
        if r.is_inf() {
            return s | 0x7f80_0000;
        }
        if r.is_zero() {
            return s;
        }
        let e = r.exp() as i32 - 0x3f80;
        let m = (r.m >> 40) as u32;
        if e > 0 {
            s | (e as u32) << 23 | m & 0x7f_ffff
        } else {
            s | m >> (1 - e)
        }
    }
    pub fn to_f64_bits(&mut self, v: X) -> u64 {
        let s = (v.sign() as u64) << 63;
        if v.is_nan() {
            let v = self.special(v);
            return s | 0x7ff << 52 | v.m << 1 >> 12;
        }
        self.prec = Prec::Double;
        let r = self.round_x(v);
        if r.is_inf() {
            return s | 0x7ff << 52;
        }
        if r.is_zero() {
            return s;
        }
        let e = r.exp() as i32 - 0x3c00;
        let m = r.m >> 11;
        if e > 0 {
            s | (e as u64) << 52 | m & 0xf_ffff_ffff_ffff
        } else {
            s | m >> (1 - e)
        }
    }
    /// To a signed integer of `bytes` bytes.
    pub fn to_int(&mut self, v: X, bytes: u32) -> u32 {
        let max = (1u32 << (8 * bytes - 1)) - 1;
        let min = max + 1;
        if v.is_nan() {
            self.exc |= if v.is_snan() { SNAN } else { OPERR };
            return ((v.m | 1 << 62) >> (64 - 8 * bytes)) as u32;
        }
        if v.is_zero() {
            return 0;
        }
        if !v.is_inf() && v.num().e < 0x3fff + 33 {
            let (i, exact) = int_num(v.num(), self.mode);
            let i = i.map_or(0, |n| (n.m >> (127 - (n.e - 0x3fff))) as u64);
            if i <= max as u64 || v.sign() && i == min as u64 {
                if !exact {
                    self.exc |= INEX2;
                }
                let i = i as u32;
                return if v.sign() { i.wrapping_neg() } else { i } & (max | min);
            }
        }
        self.exc |= OPERR;
        if v.sign() {
            min
        } else {
            max
        }
    }
}

pub fn compare(d: X, s: X) -> Ordering {
    let key = |v: X| -> (i32, i64, u128) {
        if v.is_zero() {
            return (0, 0, 0);
        }
        let (e, m) = if v.is_inf() { (1 << 20, 0) } else { (v.num().e as i64, v.num().m) };
        if v.sign() {
            (-1, -e, !m)
        } else {
            (1, e, m)
        }
    };
    key(d).cmp(&key(s))
}

/// Exact sum with a sticky lowest bit, or None for zero.
pub fn add_num(a: Num, b: Num) -> Option<Num> {
    let (a, b) = if (a.e, a.m) >= (b.e, b.m) { (a, b) } else { (b, a) };
    let gap = (a.e - b.e) as u32;
    // One spare bit on top for the carry.
    let (x, y) = (a.m >> 1 | a.m & 1, sticky(b.m, gap + 1));
    let m = if a.s == b.s { x + y } else { x - y };
    Num { s: a.s, e: a.e + 1, m }.norm()
}
pub fn sqrt_num(n: Num) -> Num {
    // value = m * 2^(e - bias - 127); make the exponent of the scaled integer even.
    let odd = (n.e - 0x3fff) & 1 != 0;
    let x = if odd { n.m } else { n.m >> 1 };
    let q = isqrt(x);
    let r = x - q * q;
    // 64 result bits, then whether the rest is above or below a half.
    let low = if r == 0 {
        0
    } else if r > q {
        1 << 63 | 1
    } else {
        1
    };
    Num { s: false, e: ((n.e - 0x3fff) >> 1) + 0x3fff, m: q << 64 | low }
}
fn isqrt(x: u128) -> u128 {
    let mut q = (x as f64).sqrt() as u128;
    // Newton's steps from a 53-bit start, then settle the last place.
    for _ in 0..2 {
        q = (q + x / q) / 2;
    }
    q = q.min(u64::MAX as u128);
    while q * q > x {
        q -= 1;
    }
    while q < u64::MAX as u128 && (q + 1) * (q + 1) <= x {
        q += 1;
    }
    q
}
fn int_num(n: Num, mode: Mode) -> (Option<Num>, bool) {
    let whole = n.e - 0x3fff + 1; // bits before the point
    if whole >= 128 {
        return (Some(n), true);
    }
    if whole <= 0 {
        // Below one: zero or one.
        let up = match mode {
            Mode::Nearest => whole == 0 && n.m > 1 << 127,
            Mode::Zero => false,
            Mode::Down => n.s,
            Mode::Up => !n.s,
        };
        return (up.then_some(Num { s: n.s, e: 0x3fff, m: 1 << 127 }), false);
    }
    let (m, carry, exact) = round_bits(n.s, n.m, whole as u32, mode);
    (Some(Num { s: n.s, e: n.e + carry as i32, m }), exact)
}

state!(X { se, m });
