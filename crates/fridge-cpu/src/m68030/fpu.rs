//! The 68882 as the 68030 sees it, coprocessor 1, and the 68040's own unit.

use super::exec::{allowed, ALL, CONTROL_ALT};
use super::{Abort, Bus32, Cpu, Ea, Why, R};
use crate::float80::{self as f, compare, Ctx, Mode, Prec, X};
use std::cmp::Ordering;

const N: u32 = 1 << 27;
const Z: u32 = 1 << 26;
const I: u32 = 1 << 25;
const NAN: u32 = 1 << 24;

/// First byte and size of the state frame of an idle 68882.
const VERSION: u32 = 0x1f38;

#[derive(Clone, Debug)]
pub struct Fpu {
    pub present: bool,
    /// 68040: leave what the chip does not do to Motorola's software package in
    /// the ROM. Otherwise it is worked out here, with the same results.
    pub leave_to_software: bool,
    pub fp: [X; 8],
    pub fpcr: u32,
    pub fpsr: u32,
    pub fpiar: u32,
    /// Nothing has run since a reset: FSAVE writes a null frame.
    null: bool,
    /// An exception to report before the next instruction.
    pending: u8,
    /// The 68882 calculates beside the processor, until this moment.
    busy: u64,
    /// The register that the result goes to.
    target: usize,
}
impl Default for Fpu {
    fn default() -> Self {
        Fpu {
            present: true,
            leave_to_software: false,
            fp: [f::NAN; 8],
            fpcr: 0,
            fpsr: 0,
            fpiar: 0,
            null: true,
            pending: 0,
            busy: 0,
            target: 0,
        }
    }
}

impl Fpu {
    fn set_cc(&mut self, v: X) {
        let mut cc = if v.sign() { N } else { 0 };
        if v.is_nan() {
            cc |= NAN;
        } else if v.is_inf() {
            cc |= I;
        } else if v.is_zero() {
            cc |= Z;
        }
        self.fpsr = self.fpsr & !0x0f00_0000 | cc;
    }
    /// Record an operation's exceptions; returns the vector of an enabled one.
    fn finish(&mut self, exc: u32) -> u8 {
        self.fpsr = self.fpsr & !0xff00 | exc;
        let mut a = 0;
        if exc & (f::BSUN | f::SNAN | f::OPERR) != 0 {
            a |= 0x80;
        }
        if exc & f::OVFL != 0 {
            a |= 0x40;
        }
        if exc & f::UNFL != 0 && exc & f::INEX2 != 0 {
            a |= 0x20;
        }
        if exc & f::DZ != 0 {
            a |= 0x10;
        }
        if exc & (f::INEX1 | f::INEX2 | f::OVFL) != 0 {
            a |= 0x08;
        }
        self.fpsr |= a;
        // Highest priority first: BSUN, SNAN, OPERR, OVFL, UNFL, DZ, INEX.
        const VECTORS: [u8; 8] = [48, 54, 52, 53, 51, 50, 49, 49];
        match (exc & self.fpcr & 0xff00) >> 8 {
            0 => 0,
            on => VECTORS[on.leading_zeros() as usize - 24],
        }
    }
    /// One of the 32 conditions. Sets BSUN where a NaN is unexpected.
    fn condition(&mut self, cc: u32) -> bool {
        let s = self.fpsr;
        let (n, z, nan) = (s & N != 0, s & Z != 0, s & NAN != 0);
        if cc & 0x10 != 0 && nan {
            self.fpsr |= f::BSUN | 0x80;
        }
        match cc & 15 {
            0 => false,
            1 => z,
            2 => !(nan || z || n),
            3 => z || !(nan || n),
            4 => n && !(nan || z),
            5 => z || n && !nan,
            6 => !(nan || z),
            7 => !nan,
            8 => nan,
            9 => nan || z,
            10 => nan || !(n || z),
            11 => nan || z || !n,
            12 => nan || n && !z,
            13 => nan || z || n,
            14 => !z,
            _ => true,
        }
    }
}

/// Bytes in memory for each operand format.
const SIZES: [u32; 8] = [4, 4, 12, 12, 2, 8, 1, 12];

/// 68040 clocks beyond the first. The functions in software take as long as
/// Motorola's package needs, roughly.
fn clocks4(op: u32) -> u32 {
    match op {
        0x00 | 0x18 | 0x1a | 0x40 | 0x44 | 0x58 | 0x5a | 0x5c | 0x5e | 0x38 | 0x3a => 1,
        0x20 | 0x24 | 0x60 | 0x64 => 37,
        0x22 | 0x28 | 0x62 | 0x66 | 0x68 | 0x6c => 2,
        0x23 | 0x27 | 0x63 | 0x67 => 4,
        0x04 | 0x41 | 0x45 => 102,
        0x01 | 0x03 | 0x1e | 0x1f | 0x26 => 300,
        0x21 | 0x25 => 700,
        _ => 1000,
    }
}
/// The operations the 68040 leaves to software.
fn in_software(op: u32) -> bool {
    op < 0x40 && !matches!(op, 0x00 | 0x04 | 0x18 | 0x1a | 0x20 | 0x22 | 0x23 | 0x24 | 0x27 | 0x28 | 0x38 | 0x3a)
}

/// 68882 clocks that an operation takes beside the processor and what comes
/// next, register to register. The time before that is `HEAD`. From Motorola's
/// tables, or typical values for the functions.
fn tail(op: u32) -> u32 {
    match op {
        0x00 => 0,
        0x18 | 0x1a => 17,
        0x3a => 12,
        0x01 | 0x03 => 36,
        0x02 | 0x19 => 600,
        0x04 => 89,
        0x06 | 0x08 => 540,
        0x09 => 640,
        0x0a | 0x0c | 0x1c => 420,
        0x0d => 680,
        0x0e | 0x1d => 373,
        0x0f => 460,
        0x10..=0x12 => 510,
        0x14..=0x16 => 560,
        0x1e | 0x1f | 0x26 => 28,
        0x20 => 87,
        0x21 | 0x25 => 75,
        0x22 | 0x28 => 35,
        0x23 => 55,
        0x24 => 53,
        0x27 => 43,
        0x30..=0x37 => 433,
        _ => 17,
    }
}
/// Clocks to start an operation.
const HEAD: u32 = 21;
/// More clocks of the start for an operand from memory or a data register: a
/// coprocessor cycle for each long word, and the conversion.
const OPERAND: [u32; 8] = [25, 17, 15, 40, 25, 19, 25, 15];

impl<const G: u32> Cpu<G> {
    fn no_coprocessor<T>(&mut self) -> R<T> {
        self.trap(Why::Before(11))
    }
    /// Wait for the end of the calculation.
    fn fpu_wait<B: Bus32>(&mut self, bus: &mut B) {
        if !Self::M040 {
            let left = self.fpu.busy.saturating_sub(bus.processor_clocks());
            if left != 0 {
                bus.idle(left as u32);
            }
        }
    }
    /// Report an exception the previous instruction left behind.
    fn fpu_ready(&mut self) -> R<()> {
        self.fpu.null = false;
        if self.fpu.pending != 0 {
            let v = std::mem::take(&mut self.fpu.pending);
            return self.trap(Why::Before(v));
        }
        Ok(())
    }

    pub(super) fn op_fpu<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        if !self.fpu.present {
            return if Self::M040 { self.no_fpu(bus, op) } else { self.no_coprocessor() };
        }
        match op >> 6 & 7 {
            0 => self.fpu_general(bus, op),
            1 => {
                let w = self.fetch(bus)?;
                let at = self.pc;
                self.fpu_wait(bus);
                match op >> 3 & 7 {
                    1 => {
                        self.fpu_ready()?;
                        let d = self.fetch(bus)? as i16 as u32;
                        let yes = self.fpu_condition(w)?;
                        self.clk(bus, 14);
                        self.dbcc(bus, op as usize & 7, yes, at.wrapping_add(d))
                    }
                    7 if matches!(op & 7, 2..=4) => {
                        self.fpu_ready()?;
                        match op & 7 {
                            2 => _ = self.fetch(bus)?,
                            3 => _ = self.fetch32(bus)?,
                            _ => {}
                        }
                        self.clk(bus, 14);
                        if self.fpu_condition(w)? {
                            self.trap(Why::After(7))
                        } else {
                            Ok(())
                        }
                    }
                    _ => {
                        if !allowed(op, 0x1fd) {
                            return self.no_coprocessor();
                        }
                        self.fpu_ready()?;
                        let yes = self.fpu_condition(w)?;
                        self.clk(bus, 14);
                        let ea = self.ea(bus, op, 1)?;
                        self.store(bus, ea, 1, if yes { 0xff } else { 0 })
                    }
                }
            }
            k @ (2 | 3) => {
                self.fpu_wait(bus);
                self.fpu_ready()?;
                let at = self.pc;
                let d = if k == 2 { self.fetch(bus)? as i16 as u32 } else { self.fetch32(bus)? };
                self.clk(bus, 14);
                if self.fpu_condition(op)? {
                    self.jump(at.wrapping_add(d));
                }
                Ok(())
            }
            4 if Self::M040 => self.fsave4(bus, op),
            4 => self.fsave(bus, op),
            5 => self.frestore(bus, op),
            _ => self.no_coprocessor(),
        }
    }
    /// A 68LC040 still reads the whole instruction, for the software that
    /// takes over.
    fn no_fpu<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let mode = op >> 3 & 7;
        let mut size = 0;
        let mut operand = true;
        match op >> 6 & 7 {
            0 => {
                let w = self.fetch(bus)?;
                match w >> 13 {
                    0 => operand = false,
                    2 if w >> 10 & 7 == 7 => operand = false,
                    2 | 3 => size = SIZES[w as usize >> 10 & 7],
                    4 | 5 => size = 4 * (w >> 10 & 7).count_ones(),
                    6 | 7 => size = 12 * (w & 0xff).count_ones(),
                    _ => return self.no_coprocessor(),
                }
            }
            1 => {
                self.fetch(bus)?;
                match (mode, op & 7) {
                    (1, _) | (7, 2) => {
                        self.fetch(bus)?;
                        operand = false;
                    }
                    (7, 3) => {
                        self.fetch32(bus)?;
                        operand = false;
                    }
                    (7, 4) => operand = false,
                    _ => size = 1,
                }
            }
            2 => {
                self.fetch(bus)?;
                operand = false;
            }
            3 => {
                self.fetch32(bus)?;
                operand = false;
            }
            4 | 5 if !self.s => return self.trap(Why::Before(8)),
            4 | 5 => size = 4,
            _ => return self.no_coprocessor(),
        }
        let at = match (operand, mode) {
            (true, 7) if op & 7 == 4 => {
                let at = self.pc;
                for _ in 0..size.div_ceil(2) {
                    self.fetch(bus)?;
                }
                at
            }
            (true, 2..) => match self.ea(bus, op, size)? {
                Ea::M(a, _) => a,
                _ => 0,
            },
            _ => 0,
        };
        self.trap(Why::NoFpu(at))
    }
    fn fpu_condition(&mut self, cc: u32) -> R<bool> {
        // The 68882 ignores bit 5.
        self.fpu.fpiar = self.start;
        let yes = self.fpu.condition(cc);
        if cc & 0x10 != 0 && self.fpu.fpsr & NAN != 0 && self.fpu.fpcr & f::BSUN != 0 {
            return self.trap(Why::Before(48));
        }
        Ok(yes)
    }

    fn fsave<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        self.fpu_wait(bus);
        if !self.s {
            return self.trap(Why::Before(8));
        }
        if !allowed(op, CONTROL_ALT | 0x10) {
            return self.no_coprocessor();
        }
        let size = if self.fpu.null { 4 } else { 4 + (VERSION & 0xff) };
        let Ea::M(a, fc) = self.ea(bus, op, size)? else { unreachable!() };
        self.clk(bus, 14);
        if self.fpu.null {
            return self.wr(bus, a, fc, 4, 0);
        }
        self.wr(bus, a, fc, 4, VERSION << 16)?;
        for i in (4..size).step_by(4) {
            // The last word holds the bus interface flags. Bit 27 is clear
            // while an exception waits to be reported.
            let v = if i + 4 < size {
                0
            } else if self.fpu.pending != 0 {
                0x7000_0000 | self.fpu.pending as u32
            } else {
                0x7800_0000
            };
            self.wr(bus, a.wrapping_add(i), fc, 4, v)?;
        }
        self.fpu.pending = 0;
        Ok(())
    }
    /// The 68040's frames: null, or a single long word if nothing is going on.
    fn fsave4<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        if !self.s {
            return self.trap(Why::Before(8));
        }
        if !allowed(op, CONTROL_ALT | 0x10) {
            return self.no_coprocessor();
        }
        let Ea::M(a, fc) = self.ea(bus, op, 4)? else { unreachable!() };
        self.clk4(bus, 2);
        self.wr(bus, a, fc, 4, if self.fpu.null { 0 } else { 0x4100_0000 })
    }
    fn frestore<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        self.fpu_wait(bus);
        if !self.s {
            return self.trap(Why::Before(8));
        }
        if !allowed(op, 0x7e4 | 8) {
            return self.no_coprocessor();
        }
        let post = op >> 3 & 7 == 3;
        let (a, fc) = if post {
            (self.a[op as usize & 7], self.fcd())
        } else {
            let Ea::M(a, fc) = self.ea(bus, op, 4)? else { unreachable!() };
            (a, fc)
        };
        self.clk(bus, 14);
        let word = self.rd(bus, a, fc, 4)?;
        let size = if word >> 24 == 0 {
            self.fpu = Fpu { leave_to_software: self.fpu.leave_to_software, ..Fpu::default() };
            0
        } else {
            let size = word >> 16 & 0xff;
            let known = if Self::M040 {
                word >> 24 == 0x41 && matches!(size, 0 | 0x30 | 0x60)
            } else {
                word >> 24 == VERSION >> 8 && matches!(size, 0x18 | 0x38 | 0xb4 | 0xd4)
            };
            if !known {
                return self.trap(Why::Before(14));
            }
            let mut last = 0;
            for i in (4..size + 4).step_by(4) {
                last = self.rd(bus, a.wrapping_add(i), fc, 4)?;
            }
            self.fpu.null = false;
            self.fpu.pending = if !Self::M040 && last & 0x0800_0000 == 0 && last as u8 >= 48 { last as u8 } else { 0 };
            size
        };
        if post {
            self.a[op as usize & 7] = a.wrapping_add(size + 4);
        }
        Ok(())
    }

    fn fpu_general<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let w = self.fetch(bus)?;
        match w >> 13 {
            0 | 2 => {
                self.fpu_ready()?;
                let (from, to, code) = (w >> 10 & 7, w as usize >> 7 & 7, w & 0x7f);
                let mut c = Ctx::from_fpcr(self.fpu.fpcr);
                if w >> 13 == 2 && from == 7 {
                    self.fpu.fpiar = self.start;
                    if Self::M040 && self.fpu.leave_to_software {
                        return self.unimplemented(11, None);
                    }
                    self.clk(bus, 30);
                    self.clk4(bus, 300);
                    let v = c.constant(code);
                    return self.fpu_result(to, v, c.exc);
                }
                let rounded = Self::M040
                    && matches!(code, 0x40 | 0x41 | 0x44 | 0x45 | 0x58 | 0x5a | 0x5c | 0x5e | 0x60 | 0x62..=0x64 | 0x66..=0x68 | 0x6c);
                if code > 0x3a && !rounded || matches!(code, 5 | 7 | 0xb | 0x13 | 0x17 | 0x1b | 0x29..=0x2f | 0x39) {
                    return self.no_coprocessor();
                }
                self.operand = 0;
                let src = if w >> 13 == 0 {
                    self.fpu.fp[from as usize]
                } else {
                    let v = self.fpu_read(bus, op, from, &mut c)?;
                    self.clk(bus, OPERAND[from as usize]);
                    v
                };
                self.fpu.fpiar = self.start;
                if !Self::M040 {
                    let conflict = self.fpu.target == to || w >> 13 == 0 && self.fpu.target == from as usize;
                    // FMOVE does not read the register that it replaces.
                    if conflict && (code != 0 || w >> 13 == 0 && self.fpu.target == from as usize) {
                        self.fpu_wait(bus);
                    }
                    self.clk(bus, HEAD);
                    let tail = tail(code);
                    if tail != 0 {
                        // It starts to calculate when the last one is done.
                        self.fpu_wait(bus);
                        self.fpu.busy = bus.processor_clocks() + tail as u64;
                        self.fpu.target = to;
                    }
                }
                if Self::M040 {
                    if self.fpu.leave_to_software {
                        if in_software(code) {
                            return self.unimplemented(11, Some(self.operand));
                        }
                        let odd = |x: X| x.m >> 63 == 0 && x.se & 0x7fff != 0x7fff && !x.is_zero();
                        if w >> 13 == 2 && from == 3 || odd(src) {
                            return self.unimplemented(55, None);
                        }
                    }
                    self.clk4(bus, clocks4(code));
                    if rounded {
                        c.prec = if code & 4 == 0 { Prec::Single } else { Prec::Double };
                    }
                }
                self.fpu_operate(code, src, to, w, c)
            }
            3 => {
                self.fpu_ready()?;
                self.fpu_store(bus, op, w)
            }
            4 | 5 => self.fpu_control(bus, op, w),
            6 | 7 => self.fmovem(bus, op, w),
            _ => self.no_coprocessor(),
        }
    }
    /// Have the software package do it. It finds the operand's address in the
    /// frame.
    fn unimplemented(&mut self, vector: u8, operand: Option<u32>) -> R<()> {
        self.fpu.fpsr &= !0xff00;
        self.trap(Why::Software(vector, operand))
    }
    fn fpu_result(&mut self, to: usize, v: X, exc: u32) -> R<()> {
        self.fpu.fp[to] = v;
        self.fpu.set_cc(v);
        self.fpu.pending = self.fpu.finish(exc);
        Ok(())
    }
    fn fpu_operate(&mut self, code: u32, s: X, to: usize, w: u32, mut c: Ctx) -> R<()> {
        let d = self.fpu.fp[to];
        let single = |v: X| if v.is_nan() { v } else { X { se: v.se, m: v.m & !0xff_ffff_ffff } };
        let v = match code {
            0x00 | 0x40 | 0x44 => c.round_x(s),
            // The sign of a NaN means nothing and stays.
            0x18 | 0x1a | 0x58 | 0x5a | 0x5c | 0x5e if s.is_nan() => c.round_x(s),
            0x01 => c.int(s, c.mode),
            0x03 => c.int(s, Mode::Zero),
            0x04 | 0x41 | 0x45 => c.sqrt(s),
            0x18 | 0x58 | 0x5c => {
                let v = c.round_x(s.abs());
                X { se: v.se & 0x7fff, ..v }
            }
            0x1a | 0x5a | 0x5e => c.round_x(s.neg()),
            0x1e => c.getexp(s),
            0x1f => c.getman(s),
            0x20 | 0x60 | 0x64 => c.div(d, s),
            0x21 | 0x25 => {
                let (v, q) = c.remainder(d, s, code == 0x25);
                if !v.is_nan() {
                    self.fpu.fpsr = self.fpu.fpsr & !0x00ff_0000 | (q as u32) << 16;
                }
                v
            }
            0x22 | 0x62 | 0x66 => c.add(d, s),
            0x23 | 0x63 | 0x67 => c.mul(d, s),
            0x24 | 0x27 => {
                c.prec = Prec::SingleMantissa;
                if code == 0x24 {
                    c.div(single(d), single(s))
                } else {
                    c.mul(single(d), single(s))
                }
            }
            0x26 => c.scale(d, s),
            0x28 | 0x68 | 0x6c => c.sub(d, s),
            0x30..=0x37 => {
                let (a, b) = c.sincos(s);
                self.fpu.fp[w as usize & 7] = b;
                a
            }
            0x38 => {
                let r = if d.is_nan() || s.is_nan() {
                    c.add(d, s)
                } else {
                    let order = compare(d, s);
                    // The sign of an equal result is that of the destination.
                    let neg = match order {
                        Ordering::Less => true,
                        Ordering::Greater => false,
                        Ordering::Equal => d.sign(),
                    };
                    if order == Ordering::Equal {
                        X::zero(neg)
                    } else {
                        X { se: (neg as u16) << 15 | 0x3fff, m: 1 << 63 }
                    }
                };
                self.fpu.set_cc(r);
                self.fpu.pending = self.fpu.finish(c.exc);
                return Ok(());
            }
            0x3a => {
                if s.is_snan() {
                    c.exc |= f::SNAN;
                }
                self.fpu.set_cc(s);
                self.fpu.pending = self.fpu.finish(c.exc);
                return Ok(());
            }
            _ => c.function(code, s),
        };
        self.fpu_result(to, v, c.exc)
    }

    /// Location of an operand of `size` bytes, or None if it is immediate.
    fn fpu_ea<B: Bus32>(&mut self, bus: &mut B, op: u32, size: u32) -> R<Option<(u32, u8)>> {
        if op & 0x3f == 0x3c {
            return Ok(None);
        }
        match self.ea(bus, op, size)? {
            Ea::M(a, fc) => {
                self.operand = a;
                Ok(Some((a, fc)))
            }
            _ => self.no_coprocessor(),
        }
    }
    fn fpu_read<B: Bus32>(&mut self, bus: &mut B, op: u32, format: u32, c: &mut Ctx) -> R<X> {
        let size = SIZES[format as usize];
        let mode = op >> 3 & 7;
        if mode == 1 || !allowed(op, ALL) {
            return self.no_coprocessor();
        }
        let mut v = [0u32; 3];
        if mode == 0 {
            if size > 4 {
                return self.no_coprocessor();
            }
            v[0] = self.d[op as usize & 7] & super::mask(size);
        } else {
            match self.fpu_ea(bus, op, size)? {
                None if size <= 2 => v[0] = self.fetch(bus)? & super::mask(size),
                None => {
                    for v in v.iter_mut().take(size as usize / 4) {
                        *v = self.fetch32(bus)?;
                    }
                }
                Some((a, fc)) if size < 4 => v[0] = self.rd(bus, a, fc, size)?,
                Some((a, fc)) => {
                    for i in 0..size / 4 {
                        v[i as usize] = self.rd(bus, a.wrapping_add(4 * i), fc, 4)?;
                    }
                }
            }
        }
        Ok(match format {
            0 => X::from_i32(v[0] as i32),
            1 => X::from_f32_bits(v[0]),
            2 => X { se: (v[0] >> 16) as u16, m: (v[1] as u64) << 32 | v[2] as u64 },
            3 => {
                self.clk(bus, 800);
                c.from_packed(v)
            }
            4 => X::from_i32(v[0] as i16 as i32),
            5 => X::from_f64_bits((v[0] as u64) << 32 | v[1] as u64),
            _ => X::from_i32(v[0] as i8 as i32),
        })
    }
    fn fpu_store<B: Bus32>(&mut self, bus: &mut B, op: u32, w: u32) -> R<()> {
        let format = w >> 10 & 7;
        let size = SIZES[format as usize];
        let in_register = op & 0x38 == 0;
        if !allowed(op, 0x1fd) || in_register && size > 4 {
            return self.no_coprocessor();
        }
        let v = self.fpu.fp[w as usize >> 7 & 7];
        if self.fpu.target == w as usize >> 7 & 7 {
            self.fpu_wait(bus);
        }
        let mut c = Ctx::from_fpcr(self.fpu.fpcr);
        c.prec = Prec::Ext;
        let mut out = [0u32; 3];
        self.fpu.fpiar = self.start;
        match format {
            0 | 4 | 6 => out[0] = c.to_int(v, size),
            1 => out[0] = c.to_f32_bits(v),
            2 => {
                let v = if v.is_snan() { c.special(v) } else { v };
                out = [(v.se as u32) << 16, (v.m >> 32) as u32, v.m as u32];
            }
            5 => {
                let v = c.to_f64_bits(v);
                (out[0], out[1]) = ((v >> 32) as u32, v as u32);
            }
            _ if Self::M040 && self.fpu.leave_to_software => {
                let Some((a, _)) = self.fpu_ea(bus, op, size)? else { unreachable!() };
                return self.unimplemented(55, Some(a));
            }
            _ => {
                let factor = if format == 7 { self.d[w as usize >> 4 & 7] } else { w };
                self.clk(bus, 1900);
                out = c.to_packed(v, ((factor << 25) as i32) >> 25);
            }
        }
        self.clk(
            bus,
            match format {
                2 => 40,
                1 | 5 => 50,
                _ => 80,
            },
        );
        self.clk4(bus, 2);
        if in_register {
            self.store(bus, Ea::D(op as usize & 7), size, out[0])?;
        } else {
            let Ea::M(a, fc) = self.ea(bus, op, size)? else { unreachable!() };
            if size < 4 {
                self.wr(bus, a, fc, size, out[0])?;
            } else {
                for i in 0..size / 4 {
                    self.wr(bus, a.wrapping_add(4 * i), fc, 4, out[i as usize])?;
                }
            }
        }
        self.fpu.pending = self.fpu.finish(c.exc);
        Ok(())
    }

    /// FMOVE and FMOVEM of the control registers.
    fn fpu_control<B: Bus32>(&mut self, bus: &mut B, op: u32, w: u32) -> R<()> {
        self.fpu_wait(bus);
        self.fpu.null = false;
        let list = w >> 10 & 7;
        let store = w & 0x2000 != 0;
        let n = list.count_ones();
        let mode = op >> 3 & 7;
        if n == 0 || mode == 0 && n > 1 || mode == 1 && list != 1 || store && !allowed(op, 0x1ff) {
            return self.no_coprocessor();
        }
        self.clk(bus, 14 + 4 * n);
        let mut place = match mode {
            0 | 1 => None,
            _ => self.fpu_ea(bus, op, 4 * n)?,
        };
        for bit in [4, 2, 1] {
            if list & bit == 0 {
                continue;
            }
            let r = op as usize & 7;
            if store {
                let v = match bit {
                    4 => self.fpu.fpcr,
                    2 => self.fpu.fpsr,
                    _ => self.fpu.fpiar,
                };
                match (mode, &mut place) {
                    (0, _) => self.d[r] = v,
                    (1, _) => self.a[r] = v,
                    (_, Some((a, fc))) => {
                        self.wr(bus, *a, *fc, 4, v)?;
                        *a = a.wrapping_add(4);
                    }
                    _ => unreachable!(),
                }
                continue;
            }
            let v = match (mode, &mut place) {
                (0, _) => self.d[r],
                (1, _) => self.a[r],
                (_, Some((a, fc))) => {
                    let v = self.rd(bus, *a, *fc, 4)?;
                    *a = a.wrapping_add(4);
                    v
                }
                _ => self.fetch32(bus)?,
            };
            match bit {
                4 => self.fpu.fpcr = v & 0xfff0,
                2 => self.fpu.fpsr = v & 0x0fff_fff8,
                _ => self.fpu.fpiar = v,
            }
        }
        Ok(())
    }
    /// FMOVEM of the data registers.
    fn fmovem<B: Bus32>(&mut self, bus: &mut B, op: u32, w: u32) -> R<()> {
        self.fpu_wait(bus);
        self.fpu.null = false;
        let store = w & 0x2000 != 0;
        let list = if w & 0x800 != 0 { self.d[w as usize >> 4 & 7] } else { w } & 0xff;
        let down = w & 0x1000 == 0;
        let mode = op >> 3 & 7;
        if !allowed(op, if store { CONTROL_ALT | 0x10 } else { 0x7e4 | 8 }) || store && down != (mode == 4) {
            return self.no_coprocessor();
        }
        let n = list.count_ones();
        let (mut a, fc) = match mode {
            3 => (self.a[op as usize & 7], self.fcd()),
            4 => (self.a[op as usize & 7].wrapping_sub(12 * n), self.fcd()),
            _ => match self.ea(bus, op, 4)? {
                Ea::M(a, fc) => (a, fc),
                _ => return Err(Abort),
            },
        };
        let first = a;
        self.clk(bus, 14 + 16 * n);
        self.clk4(bus, 2 + 3 * n);
        for i in 0..8 {
            // Bit 7 is FP0, except that a predecrement list is reversed. FP0
            // is at the lowest address either way.
            if list >> (if down { i } else { 7 - i }) & 1 == 0 {
                continue;
            }
            if store {
                let v = self.fpu.fp[i];
                for (j, v) in [(v.se as u32) << 16, (v.m >> 32) as u32, v.m as u32].into_iter().enumerate() {
                    self.wr(bus, a.wrapping_add(4 * j as u32), fc, 4, v)?;
                }
            } else {
                let e = self.rd(bus, a, fc, 4)?;
                let h = self.rd(bus, a.wrapping_add(4), fc, 4)? as u64;
                let l = self.rd(bus, a.wrapping_add(8), fc, 4)? as u64;
                self.fpu.fp[i] = X { se: (e >> 16) as u16, m: h << 32 | l };
            }
            a = a.wrapping_add(12);
        }
        match mode {
            3 => self.a[op as usize & 7] = a,
            4 => self.a[op as usize & 7] = first,
            _ => {}
        }
        Ok(())
    }
}
