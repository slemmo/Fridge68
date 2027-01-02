//! Floating point of the PowerPC: IEEE doubles and singles, with every flag of
//! the FPSCR.
//!
//! `Exact` works every operation out in integers. Most operations can take the
//! host's own instructions instead, which round the same way; then only the two
//! flags that tell about the rounding are left for later (`Last`), because hardly
//! any program looks at them.

pub const RN: u32 = 3;
pub const NI: u32 = 4;
pub const XE: u32 = 8;
pub const ZE: u32 = 0x10;
pub const UE: u32 = 0x20;
pub const OE: u32 = 0x40;
pub const VE: u32 = 0x80;
pub const VXCVI: u32 = 1 << 8;
pub const VXSQRT: u32 = 1 << 9;
pub const VXSOFT: u32 = 1 << 10;
pub const FPRF: u32 = 0x1f << 12;
pub const FI: u32 = 1 << 17;
pub const FR: u32 = 1 << 18;
pub const VXVC: u32 = 1 << 19;
pub const VXIMZ: u32 = 1 << 20;
pub const VXZDZ: u32 = 1 << 21;
pub const VXIDI: u32 = 1 << 22;
pub const VXISI: u32 = 1 << 23;
pub const VXSNAN: u32 = 1 << 24;
pub const XX: u32 = 1 << 25;
pub const ZX: u32 = 1 << 26;
pub const UX: u32 = 1 << 27;
pub const OX: u32 = 1 << 28;
pub const VX: u32 = 1 << 29;
pub const FEX: u32 = 1 << 30;
pub const FX: u32 = 1 << 31;
pub const ALL_VX: u32 = VXSNAN | VXISI | VXIDI | VXZDZ | VXIMZ | VXVC | VXSOFT | VXSQRT | VXCVI;
/// What stays until the program clears it.
pub const STICKY: u32 = ALL_VX | OX | UX | ZX | XX;
/// What the program can't set directly.
pub const SUMMARY: u32 = VX | FEX;

const SIGN: u64 = 1 << 63;
const INF: u64 = 0x7ff << 52;
const QUIET: u64 = 1 << 51;
const FRACTION: u64 = (1 << 52) - 1;
const DEFAULT_NAN: u64 = INF | QUIET;

#[inline(always)]
pub fn is_nan(v: u64) -> bool {
    v & !SIGN > INF
}
#[inline(always)]
pub fn is_snan(v: u64) -> bool {
    is_nan(v) && v & QUIET == 0
}
#[inline(always)]
fn is_inf(v: u64) -> bool {
    v & !SIGN == INF
}
#[inline(always)]
fn is_zero(v: u64) -> bool {
    v & !SIGN == 0
}

/// A single in memory as the register holds it, without a change to its value.
#[inline(always)]
pub fn widen(v: u32) -> u64 {
    let (sign, e, f) = ((v as u64 & 0x8000_0000) << 32, v >> 23 & 0xff, v as u64 & 0x7f_ffff);
    match e {
        1..=254 => sign | (e as u64 + 896) << 52 | f << 29,
        255 => sign | INF | f << 29,
        _ if f == 0 => sign,
        _ => {
            let up = f.leading_zeros() as u64 - 40;
            sign | (897 - up) << 52 | (f << up & 0x7f_ffff) << 29
        }
    }
}
/// What Store Floating-Point Single writes.
#[inline(always)]
pub fn narrow(v: u64) -> u32 {
    let e = (v >> 52 & 0x7ff) as u32;
    if !(1..=896).contains(&e) {
        return (v >> 32) as u32 & 0xc000_0000 | (v >> 29) as u32 & 0x3fff_ffff;
    }
    let sign = (v >> 32) as u32 & 0x8000_0000;
    if e < 874 {
        return sign;
    }
    sign | ((v & FRACTION | 1 << 52) >> (29 + 897 - e)) as u32
}

/// The value is `m * 2^e`, and bit 0 also stands for anything smaller.
#[derive(Clone, Copy)]
struct Exact {
    sign: bool,
    e: i32,
    m: u128,
}
/// Where the top bit of a normalized mantissa is.
const TOP: u32 = 124;
impl Exact {
    fn of(v: u64) -> Self {
        let e = (v >> 52 & 0x7ff) as i32;
        let m = (v & FRACTION) as u128;
        let (e, m) = if e == 0 { (1, m) } else { (e, m | 1 << 52) };
        Self { sign: v & SIGN != 0, e: e - 1075, m }.normal()
    }
    fn normal(mut self) -> Self {
        if self.m != 0 {
            let up = self.m.leading_zeros() as i32 - (127 - TOP as i32);
            if up >= 0 {
                self.m <<= up;
            } else {
                self.m = self.m >> -up | (self.m & ((1 << -up) - 1) != 0) as u128;
            }
            self.e -= up;
        }
        self
    }
    fn times(self, o: Self) -> Self {
        // 53 bits each.
        let m = (self.m >> (TOP - 52)) * (o.m >> (TOP - 52));
        Self { sign: self.sign != o.sign, e: self.e + o.e + 2 * (TOP as i32 - 52), m }.normal()
    }
    /// Neither is 0.
    fn plus(self, o: Self) -> Self {
        let (a, b) = if (self.e, self.m) >= (o.e, o.m) { (self, o) } else { (o, self) };
        let d = (a.e - b.e) as u32;
        let m = match d {
            0 => b.m,
            1..=126 => b.m >> d | (b.m & ((1 << d) - 1) != 0) as u128,
            _ => 1,
        };
        let m = if a.sign == b.sign { a.m + m } else { a.m - m };
        Self { m, ..a }.normal()
    }
    fn over(self, o: Self) -> Self {
        let (a, b) = (self.m, o.m >> (TOP - 52));
        let m = a / b << 1 | (a % b != 0) as u128;
        Self { sign: self.sign != o.sign, e: self.e - o.e - (TOP as i32 - 52) - 1, m }.normal()
    }
    /// Round, and say what happened: FI, FR, XX, OX, UX.
    fn round(self, single: bool, fpscr: u32) -> (u64, u32) {
        let sign = if self.sign { SIGN } else { 0 };
        if self.m == 0 {
            return (sign, 0);
        }
        let (bits, least, most) = if single { (24, -126, 127) } else { (53, -1022, 1023) };
        // The exponent of the top bit.
        let mut e = self.e + TOP as i32;
        let mut flags = 0;
        let mut m = self.m;
        let tiny = e < least;
        if tiny && fpscr & UE != 0 {
            e += if single { 192 } else { 1536 };
            flags |= UX;
        } else if tiny {
            let down = (least - e) as u32;
            m = if down > TOP { 1 } else { m >> down | (m & ((1 << down) - 1) != 0) as u128 };
            e = least;
        }
        let cut = TOP + 1 - bits;
        let (rest, half) = (m & ((1 << cut) - 1), 1u128 << (cut - 1));
        m >>= cut;
        if rest != 0 {
            flags |= FI | XX;
            let up = match fpscr & RN {
                0 => rest > half || rest == half && m & 1 != 0,
                1 => false,
                2 => !self.sign,
                _ => self.sign,
            };
            if up {
                flags |= FR;
                m += 1;
                if m >> bits != 0 {
                    m >>= 1;
                    e += 1;
                }
            }
            if tiny && fpscr & UE == 0 {
                flags |= UX;
            }
        }
        if e > most {
            flags |= OX;
            if fpscr & OE == 0 {
                flags |= FI | XX;
                let to_inf = match fpscr & RN {
                    0 => true,
                    1 => false,
                    2 => !self.sign,
                    _ => self.sign,
                };
                let huge = if single { widen(0x7f7f_ffff) } else { INF - 1 };
                flags = if to_inf { flags | FR } else { flags & !FR };
                return (sign | if to_inf { INF } else { huge }, flags);
            }
            e -= if single { 192 } else { 1536 };
        }
        // As a double, whose own small numbers have no top bit.
        let m = (m as u64) << (53 - bits);
        let v = if single {
            let e = e - m.leading_zeros() as i32 + 11;
            let m = m << (m.leading_zeros() - 11);
            if m == 0 {
                0
            } else {
                ((e + 1023) as u64) << 52 | m & FRACTION
            }
        } else if m >> 52 == 0 {
            m
        } else {
            ((e + 1023) as u64) << 52 | m & FRACTION
        };
        (sign | v, flags)
    }
}

/// Which operation: a + b, a * c, a * c + b and so on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Madd,
    Msub,
    Nmadd,
    Nmsub,
    /// To a single.
    Round,
}

/// The result, or none if the operation is invalid and that is enabled. With it
/// the flags; those of the kind VX alone without result.
pub fn exact(op: Op, single: bool, a: u64, b: u64, c: u64, fpscr: u32) -> (Option<u64>, u32) {
    use Op::*;
    let flip = if matches!(op, Sub | Msub | Nmsub) { SIGN } else { 0 };
    let fused = matches!(op, Madd | Msub | Nmadd | Nmsub);
    let uses = match op {
        Mul => [a, a, c],
        Round => [b, b, b],
        Add | Sub | Div => [a, b, b],
        _ => [a, b, c],
    };
    let mut bad = 0;
    if uses.iter().any(|&v| is_snan(v)) {
        bad |= VXSNAN;
    }
    if (fused || op == Mul) && (is_zero(a) && is_inf(c) || is_inf(a) && is_zero(c)) {
        bad |= VXIMZ;
    }
    let invalid = |bad: u32, v: u64| (if fpscr & VE != 0 { None } else { Some(v) }, bad);
    if let Some(&n) = uses.iter().find(|&&v| is_nan(v)) {
        let n = n | QUIET;
        let n = if single && op == Round { n & !0x1fff_ffff } else { n };
        return if bad != 0 { invalid(bad, n) } else { (Some(n), 0) };
    }
    if bad != 0 {
        return invalid(bad, DEFAULT_NAN);
    }
    let end = |v: u64| if matches!(op, Nmadd | Nmsub) { v ^ SIGN } else { v };
    let sum = |x: u64, y: u64| {
        // At least one of them is infinite.
        if is_inf(x) && is_inf(y) && (x ^ y) & SIGN != 0 {
            invalid(VXISI, DEFAULT_NAN)
        } else {
            (Some(end(if is_inf(x) { x } else { y })), 0)
        }
    };
    let product_sign = (a ^ c) & SIGN;
    match op {
        Round if is_inf(b) => return (Some(b), 0),
        Add | Sub if is_inf(a) || is_inf(b) => return sum(a, b ^ flip),
        Mul if is_inf(a) || is_inf(c) => return (Some(product_sign | INF), 0),
        Div => {
            let sign = (a ^ b) & SIGN;
            match (is_inf(a), is_inf(b), is_zero(a), is_zero(b)) {
                (true, true, ..) => return invalid(VXIDI, DEFAULT_NAN),
                (_, _, true, true) => return invalid(VXZDZ, DEFAULT_NAN),
                (true, ..) => return (Some(sign | INF), 0),
                (_, _, _, true) => return (if fpscr & ZE != 0 { None } else { Some(sign | INF) }, ZX),
                (_, true, ..) | (_, _, true, _) => return (Some(sign), 0),
                _ => {}
            }
        }
        _ if fused && (is_inf(a) || is_inf(c)) => return sum(product_sign | INF, b ^ flip),
        _ if fused && is_inf(b) => return (Some(end(b ^ flip)), 0),
        _ => {}
    }
    let (x, y, z) = (Exact::of(a), Exact::of(b ^ flip), Exact::of(c));
    let add = |x: Exact, y: Exact| match (x.m, y.m) {
        (0, 0) if x.sign == y.sign => x,
        (0, 0) => Exact { sign: fpscr & RN == 3, ..x },
        (0, _) => y,
        (_, 0) => x,
        _ => {
            let s = x.plus(y);
            if s.m == 0 {
                Exact { sign: fpscr & RN == 3, ..s }
            } else {
                s
            }
        }
    };
    let r = match op {
        Round => y,
        Add | Sub => add(x, y),
        Mul => x.times(z),
        Div => x.over(y),
        _ => add(x.times(z), y),
    };
    let (v, flags) = r.round(single, fpscr);
    (Some(end(v)), flags)
}

/// The host's own result, if it is surely the same one for rounding to nearest.
#[inline(always)]
pub fn quick(op: Op, single: bool, a: u64, b: u64, c: u64) -> Option<u64> {
    use Op::*;
    let (x, y, z) = (f64::from_bits(a), f64::from_bits(b), f64::from_bits(c));
    // Two roundings are only right if both inputs were singles.
    if single && op != Round {
        let used = if op == Mul {
            a | c
        } else if matches!(op, Add | Sub | Div) {
            a | b
        } else {
            a | b | c
        };
        if used & 0x1fff_ffff != 0 {
            return None;
        }
    }
    let r = match op {
        Add => x + y,
        Sub => x - y,
        Mul => x * z,
        Div => x / y,
        Round => y,
        _ if single => {
            // The product is exact. Make the sum odd if it is not, so that the
            // second rounding sees that something is left.
            let p = x * z;
            let y = if matches!(op, Msub | Nmsub) { -y } else { y };
            let s = p + y;
            let t = s - p;
            let left = (p - (s - t)) + (y - t);
            if !s.is_finite() || s == 0.0 {
                return None;
            }
            let bits = s.to_bits();
            let odd = if left == 0.0 || bits & 1 != 0 {
                bits
            } else if (left > 0.0) == (s > 0.0) {
                bits + 1
            } else {
                bits - 1
            };
            f64::from_bits(odd)
        }
        Madd | Nmadd => x.mul_add(z, y),
        _ => x.mul_add(z, -y),
    };
    let r = if single { r as f32 as f64 } else { r };
    let (least, most) = if single { (2.4e-38, f32::MAX as f64) } else { (4.5e-308, f64::MAX) };
    if !(least..=most).contains(&r.abs()) && !(r == 0.0 && matches!(op, Add | Sub)) {
        return None;
    }
    Some(if matches!(op, Nmadd | Nmsub) { (-r).to_bits() } else { r.to_bits() })
}

/// The class of a result, in its place in the FPSCR.
#[inline(always)]
pub fn class(v: u64, single: bool) -> u32 {
    let minus = v & SIGN != 0;
    let e = v >> 52 & 0x7ff;
    let small = if single { e < 897 } else { e == 0 };
    let c = match (e, minus) {
        (0x7ff, _) if v & FRACTION != 0 => 0x11,
        (0x7ff, false) => 5,
        (0x7ff, true) => 9,
        _ if is_zero(v) => 2 | (minus as u32) << 4,
        _ => (4 << minus as u32) | (small as u32) << 4,
    };
    c << 12
}

/// To a whole number, as Convert to Integer Word does it. The value and flags.
pub fn to_integer(v: u64, fpscr: u32, chop: bool) -> (Option<u64>, u32) {
    let mode = if chop { 1 } else { fpscr & RN };
    let bad =
        |v: u32, more: u32| (if fpscr & VE != 0 { None } else { Some(0xfff8_0000_0000_0000 | v as u64) }, VXCVI | more);
    if is_nan(v) {
        return bad(0x8000_0000, if is_snan(v) { VXSNAN } else { 0 });
    }
    let x = f64::from_bits(v);
    let r = match mode {
        0 => x.round_ties_even(),
        1 => x.trunc(),
        2 => x.ceil(),
        _ => x.floor(),
    };
    if r > i32::MAX as f64 {
        return bad(0x7fff_ffff, 0);
    }
    if r < i32::MIN as f64 {
        return bad(0x8000_0000, 0);
    }
    let flags = if r == x { 0 } else { FI | XX | if r.abs() > x.abs() { FR } else { 0 } };
    let minus_zero = (r == 0.0 && v & SIGN != 0) as u64;
    (Some(0xfff8_0000_0000_0000 | minus_zero << 32 | r as i32 as u32 as u64), flags)
}

/// The estimate of 1 / b of the 603 and 604: here as good as can be, in the
/// precision that they promise.
pub fn reciprocal(v: u64, fpscr: u32) -> (Option<u64>, u32) {
    let sign = v & SIGN;
    match () {
        _ if is_snan(v) => (if fpscr & VE != 0 { None } else { Some(v | QUIET) }, VXSNAN),
        _ if is_nan(v) => (Some(v), 0),
        _ if is_inf(v) => (Some(sign), 0),
        _ if is_zero(v) => (if fpscr & ZE != 0 { None } else { Some(sign | INF) }, ZX),
        _ => {
            let (r, flags) = exact(Op::Div, true, 1f64.to_bits(), v, 0, fpscr & !(OE | UE));
            (r, flags & (OX | UX))
        }
    }
}
/// The estimate of 1 / sqrt(b).
pub fn reciprocal_root(v: u64, fpscr: u32) -> (Option<u64>, u32) {
    let sign = v & SIGN;
    match () {
        _ if is_snan(v) => (if fpscr & VE != 0 { None } else { Some(v | QUIET) }, VXSNAN),
        _ if is_nan(v) => (Some(v), 0),
        _ if is_zero(v) => (if fpscr & ZE != 0 { None } else { Some(sign | INF) }, ZX),
        _ if sign != 0 => (if fpscr & VE != 0 { None } else { Some(DEFAULT_NAN) }, VXSQRT),
        _ if is_inf(v) => (Some(0), 0),
        _ => (Some((1.0 / f64::from_bits(v).sqrt()).to_bits() & !0xffff_ffff), 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers that make trouble, and plain ones.
    fn number(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        let (kind, v) = (*seed >> 59, seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let sign = v & SIGN;
        match kind {
            0 => sign,
            1 => sign | INF,
            2 => sign | INF | v & FRACTION,
            3 => sign | v & FRACTION >> (v >> 52 & 31),
            4 => v,
            5 => widen((v >> 32) as u32),
            6 => sign | 1023 << 52 | v & 7,
            7 => sign | INF - 1 - (v & 3),
            8..=15 => ((v as i64 >> 40) as f32 as f64).to_bits(),
            16..=23 => sign | (1000 + (v >> 52 & 63)) << 52 | v & FRACTION,
            _ => widen((v >> 32) as u32 & 0x87ff_ffff | 0x3c00_0000),
        }
    }

    const OPS: [Op; 9] = [Op::Add, Op::Sub, Op::Mul, Op::Div, Op::Madd, Op::Msub, Op::Nmadd, Op::Nmsub, Op::Round];

    #[test]
    fn same_as_the_host() {
        let mut seed = 0x1234_5678_9abc_def1;
        let mut n = 0;
        for i in 0..3_000_000 {
            let (a, b, c) = (number(&mut seed), number(&mut seed), number(&mut seed));
            let op = OPS[i % 9];
            for single in [false, true] {
                if op == Op::Round && !single {
                    continue;
                }
                let (v, flags) = exact(op, single, a, b, c, 0);
                let v = v.unwrap();
                if let Some(q) = quick(op, single, a, b, c) {
                    n += 1;
                    assert_eq!(q, v, "{op:?} {single} {a:x} {b:x} {c:x}");
                    assert_eq!(flags & !(FI | FR | XX), 0);
                }
                let (x, y, z) = (f64::from_bits(a), f64::from_bits(b), f64::from_bits(c));
                let host = match op {
                    Op::Add => x + y,
                    Op::Sub => x - y,
                    Op::Mul => x * z,
                    Op::Div => x / y,
                    Op::Madd => x.mul_add(z, y),
                    Op::Msub => x.mul_add(z, -y),
                    Op::Nmadd => -x.mul_add(z, y),
                    Op::Nmsub => -x.mul_add(z, -y),
                    Op::Round => y as f32 as f64,
                };
                if !single || op == Op::Round {
                    assert!(host.to_bits() == v || host.is_nan() && is_nan(v), "{op:?} {a:x} {b:x} {c:x}: {v:x}");
                }
            }
        }
        assert!(n > 1_000_000, "{n}");
    }
    #[test]
    fn rounding_modes_enclose() {
        let mut seed = 99;
        for i in 0..500_000 {
            let (a, b, c) = (number(&mut seed), number(&mut seed), number(&mut seed));
            let op = [Op::Add, Op::Sub, Op::Mul, Op::Div, Op::Madd, Op::Msub, Op::Round][i % 7];
            let r = [0, 1, 2, 3].map(|rn| exact(op, i % 2 == 0, a, b, c, rn).0.map(f64::from_bits).unwrap());
            if r[0].is_nan() {
                continue;
            }
            assert!(r[3] <= r[0] && r[0] <= r[2] && r[1].abs() == r[2].abs().min(r[3].abs()), "{op:?} {r:?}");
        }
    }
    #[test]
    fn singles_in_memory() {
        for v in (0..u32::MAX).step_by(65_521).chain([1, 0x7f_ffff, 0x80_0000, 0x8000_0001]) {
            assert_eq!(narrow(widen(v)), v);
            let f = f32::from_bits(v);
            assert!(f.is_nan() || f64::from_bits(widen(v)) == f as f64);
        }
    }
}
