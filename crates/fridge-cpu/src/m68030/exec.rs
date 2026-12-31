//! Integer instructions of the 68030.

use super::{mask, msb, Abort, Bus32, Cpu, Ea, Flags, Why, R};

/// Sets of addressing modes: bits 0..6 for modes 0..6, then 7.0 to 7.4.
pub(super) const ALL: u32 = 0xfff;
const DATA: u32 = 0xffd;
const DATA_ALT: u32 = 0x1fd;
const MEM_ALT: u32 = 0x1fc;
const ALTERABLE: u32 = 0x1ff;
const CONTROL: u32 = 0x7e4;
pub(super) const CONTROL_ALT: u32 = 0x1e4;

#[inline(always)]
pub(super) fn allowed(op: u32, set: u32) -> bool {
    let mode = op >> 3 & 7;
    let i = if mode == 7 { 7 + (op & 7) } else { mode };
    set >> i & 1 != 0
}
/// The usual size field; the caller excludes 3.
#[inline(always)]
fn size(op: u32) -> u32 {
    1 << (op >> 6 & 3)
}
#[inline(always)]
fn sext(v: u32, sz: u32) -> u32 {
    let k = 32 - 8 * sz;
    ((v << k) as i32 >> k) as u32
}

/// Clocks that the 68040 needs for both addresses of a MOVE to memory, beyond
/// one and those that `source` and `indexed` count. From the table in Motorola's
/// MC68040 Designer's Handbook.
#[inline(always)]
fn move_time(op: u32) -> u32 {
    let (from, to) = (op >> 3 & 7, op >> 6 & 7);
    let absolute = to == 7;
    let relative = op & 0x3f == 0x3a;
    if to == 6 {
        // (Ay) or the like: 4. (d16,PC): 8. Indexed: 8 or 9. Else 3.
        return match from {
            0 | 1 => 0,
            6 => 3,
            7 if relative => 3,
            7 if op & 7 == 3 => 2,
            7 if op & 7 == 4 => 0,
            _ => 1,
        };
    }
    match from {
        0 => 0,
        6 => 1 + (to != 2) as u32,
        7 if relative => (to == 5 || absolute) as u32,
        7 if op & 7 == 3 => (to != 2) as u32,
        1 | 2 => !(to == 2 || absolute) as u32,
        3..=5 => 1,
        _ => (to != 2) as u32,
    }
}

impl<const G: u32> Cpu<G> {
    #[cold]
    pub(super) fn trap<T>(&mut self, why: Why) -> R<T> {
        self.why = why;
        Err(Abort)
    }
    #[inline(always)]
    fn need(&mut self, op: u32, set: u32) -> R<()> {
        if allowed(op, set) {
            Ok(())
        } else {
            self.trap(Why::Before(4))
        }
    }
    #[inline(always)]
    fn privileged(&mut self) -> R<()> {
        if self.s {
            Ok(())
        } else {
            self.trap(Why::Before(8))
        }
    }

    // ---- effective addresses -----------------------------------------------------------

    /// Work out an operand location.
    #[inline(always)]
    pub(super) fn ea<B: Bus32>(&mut self, bus: &mut B, op: u32, sz: u32) -> R<Ea> {
        self.ea_mr(bus, op >> 3 & 7, op as usize & 7, sz)
    }
    #[inline(always)]
    pub(super) fn ea_mr<B: Bus32>(&mut self, bus: &mut B, mode: u32, r: usize, sz: u32) -> R<Ea> {
        let f = self.fcd();
        if matches!(mode, 2..=5) {
            self.settle(bus, r);
        }
        Ok(match mode {
            0 => Ea::D(r),
            1 => Ea::A(r),
            2 => {
                self.clk(bus, 1);
                Ea::M(self.a[r], f)
            }
            3 => {
                self.clk(bus, 2);
                let a = self.a[r];
                self.step_a(r, a.wrapping_add(if r == 7 && sz == 1 { 2 } else { sz }));
                Ea::M(a, f)
            }
            4 => {
                self.clk(bus, 2);
                let a = self.a[r].wrapping_sub(if r == 7 && sz == 1 { 2 } else { sz });
                self.step_a(r, a);
                Ea::M(a, f)
            }
            5 => {
                self.clk(bus, 2);
                Ea::M(self.a[r].wrapping_add(self.fetch(bus)? as i16 as u32), f)
            }
            6 => Ea::M(self.indexed(bus, self.a[r])?, f),
            _ => match r {
                0 => {
                    self.clk(bus, 2);
                    Ea::M(self.fetch(bus)? as i16 as u32, f)
                }
                1 => {
                    self.clk(bus, 2);
                    Ea::M(self.fetch32(bus)?, f)
                }
                2 => {
                    self.clk(bus, 2);
                    let base = self.pc;
                    Ea::M(base.wrapping_add(self.fetch(bus)? as i16 as u32), self.fcp())
                }
                3 => Ea::M(self.indexed(bus, self.pc)?, self.fcp()),
                4 => Ea::I(match sz {
                    1 => self.fetch(bus)? & 0xff,
                    2 => self.fetch(bus)?,
                    _ => self.fetch32(bus)?,
                }),
                _ => return self.trap(Why::Before(4)),
            },
        })
    }
    fn indexed<B: Bus32>(&mut self, bus: &mut B, base: u32) -> R<u32> {
        // Operands reached through the PC are fetched from program space.
        let w = self.fetch(bus)?;
        let r = (w >> 12) as usize & 7;
        let x = if w & 0x8000 != 0 { self.a[r] } else { self.d[r] };
        let x = if w & 0x800 != 0 { x } else { x as i16 as u32 } << (w >> 9 & 3);
        if w & 0x100 == 0 {
            self.clk(bus, 4);
            // The registers are read in the third clock: no wait for them.
            self.clk4(bus, 2);
            return Ok(base.wrapping_add(x).wrapping_add(w as i8 as u32));
        }
        self.clk(bus, 6);
        self.clk4(bus, 6);
        let mut at = if w & 0x80 != 0 { 0 } else { base };
        let x = if w & 0x40 != 0 { 0 } else { x };
        at = at.wrapping_add(match w >> 4 & 3 {
            2 => self.fetch(bus)? as i16 as u32,
            3 => self.fetch32(bus)?,
            _ => 0,
        });
        let select = w & 7;
        if select == 0 {
            return Ok(at.wrapping_add(x));
        }
        let outer = match select & 3 {
            2 => self.fetch(bus)? as i16 as u32,
            3 => self.fetch32(bus)?,
            _ => 0,
        };
        self.clk(bus, 4);
        self.clk4(bus, 4);
        let f = self.fcd();
        Ok(if select & 4 == 0 {
            self.rd(bus, at.wrapping_add(x), f, 4)?.wrapping_add(outer)
        } else {
            self.rd(bus, at, f, 4)?.wrapping_add(x).wrapping_add(outer)
        })
    }
    /// The address itself, for LEA, JMP and the like.
    #[inline(always)]
    fn address<B: Bus32>(&mut self, bus: &mut B, op: u32, set: u32) -> R<u32> {
        self.need(op, set)?;
        match self.ea(bus, op, 4)? {
            Ea::M(a, _) => Ok(a),
            _ => self.trap(Why::Before(4)),
        }
    }
    #[inline(always)]
    pub(super) fn load<B: Bus32>(&mut self, bus: &mut B, ea: Ea, sz: u32) -> R<u32> {
        match ea {
            Ea::D(r) => Ok(self.d[r] & mask(sz)),
            Ea::A(r) => Ok(self.a[r] & mask(sz)),
            Ea::I(v) => Ok(v),
            Ea::M(a, f) => self.rd(bus, a, f, sz),
        }
    }
    #[inline(always)]
    pub(super) fn store<B: Bus32>(&mut self, bus: &mut B, ea: Ea, sz: u32, v: u32) -> R<()> {
        match ea {
            Ea::D(r) => {
                self.set_d(r, sz, v);
                Ok(())
            }
            Ea::A(r) => {
                self.set_a(bus, r, v);
                Ok(())
            }
            Ea::M(a, f) => self.wr(bus, a, f, sz, v),
            Ea::I(_) => self.trap(Why::Before(4)),
        }
    }
    #[inline(always)]
    fn set_d(&mut self, r: usize, sz: u32, v: u32) {
        let m = mask(sz);
        self.d[r] = self.d[r] & !m | v & m;
    }
    /// Operand of an instruction that only reads.
    #[inline(always)]
    fn source<B: Bus32>(&mut self, bus: &mut B, op: u32, sz: u32, set: u32) -> R<u32> {
        self.need(op, set)?;
        if sz == 1 && op & 0x38 == 8 {
            return self.trap(Why::Before(4));
        }
        let ea = self.ea(bus, op, sz)?;
        if matches!(op & 0x3f, 0x3a | 0x3b) {
            self.clk4(bus, 2); // relative to the PC
        }
        self.load(bus, ea, sz)
    }

    // ---- arithmetic -----------------------------------------------------------------------

    #[inline(always)]
    fn logic(&mut self, sz: u32, v: u32) {
        self.f = Flags { n: v & msb(sz) != 0, z: v & mask(sz) == 0, v: false, c: false, x: self.f.x };
    }
    #[inline(always)]
    fn add(&mut self, sz: u32, d: u32, s: u32) -> u32 {
        let r = d.wrapping_add(s) & mask(sz);
        let h = msb(sz);
        let c = (s & d | (s | d) & !r) & h != 0;
        self.f = Flags { c, x: c, v: (s ^ r) & (d ^ r) & h != 0, z: r == 0, n: r & h != 0 };
        r
    }
    #[inline(always)]
    fn cmp(&mut self, sz: u32, d: u32, s: u32) -> u32 {
        let r = d.wrapping_sub(s) & mask(sz);
        let h = msb(sz);
        let c = (s & !d | (s | !d) & r) & h != 0;
        self.f = Flags { c, x: self.f.x, v: (s ^ d) & (d ^ r) & h != 0, z: r == 0, n: r & h != 0 };
        r
    }
    #[inline(always)]
    fn sub(&mut self, sz: u32, d: u32, s: u32) -> u32 {
        let r = self.cmp(sz, d, s);
        self.f.x = self.f.c;
        r
    }
    fn addx(&mut self, sz: u32, d: u32, s: u32) -> u32 {
        let z = self.f.z;
        let r = d.wrapping_add(s).wrapping_add(self.f.x as u32) & mask(sz);
        let h = msb(sz);
        let c = (s & d | (s | d) & !r) & h != 0;
        self.f = Flags { c, x: c, v: (s ^ r) & (d ^ r) & h != 0, z: z && r == 0, n: r & h != 0 };
        r
    }
    fn subx(&mut self, sz: u32, d: u32, s: u32) -> u32 {
        let z = self.f.z;
        let r = d.wrapping_sub(s).wrapping_sub(self.f.x as u32) & mask(sz);
        let h = msb(sz);
        let c = (s & !d | (s | !d) & r) & h != 0;
        self.f = Flags { c, x: c, v: (s ^ d) & (d ^ r) & h != 0, z: z && r == 0, n: r & h != 0 };
        r
    }
    fn abcd(&mut self, d: u32, s: u32) -> u32 {
        let ss = d + s + self.f.x as u32;
        let bc = ((d & s) | (!ss & d) | (!ss & s)) & 0x88;
        let dc = ((ss.wrapping_add(0x66) ^ ss) & 0x110) >> 1;
        let r = ss + ((bc | dc) - ((bc | dc) >> 2));
        self.f.c = (bc | (ss & !r)) & 0x80 != 0;
        self.f.x = self.f.c;
        self.f.v = !ss & r & 0x80 != 0;
        self.f.n = r & 0x80 != 0;
        self.f.z &= r & 0xff == 0;
        r & 0xff
    }
    fn sbcd(&mut self, d: u32, s: u32) -> u32 {
        let dd = d.wrapping_sub(s).wrapping_sub(self.f.x as u32);
        let bc = ((!d & s) | (dd & !d) | (dd & s)) & 0x88;
        let r = dd.wrapping_sub(bc - (bc >> 2));
        self.f.c = (bc | (!dd & r)) & 0x80 != 0;
        self.f.x = self.f.c;
        self.f.v = dd & !r & 0x80 != 0;
        self.f.n = r & 0x80 != 0;
        self.f.z &= r & 0xff == 0;
        r & 0xff
    }
    #[inline(always)]
    fn cond(&self, cc: u32) -> bool {
        let f = &self.f;
        match cc & 15 {
            0 => true,
            1 => false,
            2 => !f.c && !f.z,
            3 => f.c || f.z,
            4 => !f.c,
            5 => f.c,
            6 => !f.z,
            7 => f.z,
            8 => !f.v,
            9 => f.v,
            10 => !f.n,
            11 => f.n,
            12 => f.n == f.v,
            13 => f.n != f.v,
            14 => !f.z && f.n == f.v,
            _ => f.z || f.n != f.v,
        }
    }
    /// `kind`: 0 = arithmetic, 1 = logical, 2 = rotate through X, 3 = rotate.
    fn shift(&mut self, kind: u32, left: bool, sz: u32, v: u32, count: u32) -> u32 {
        let (m, h) = (mask(sz), msb(sz));
        let mut v = v & m;
        self.f.v = false;
        self.f.c = kind == 2 && self.f.x;
        let bits = sz * 8;
        if count != 0 {
            match (kind, left) {
                (0 | 1, true) => {
                    let w = (v as u64) << count.min(63);
                    self.f.c = count <= bits && (w >> bits) & 1 != 0;
                    self.f.x = self.f.c;
                    if kind == 0 {
                        // V: the sign bit changed at any point.
                        self.f.v = if count >= bits {
                            v != 0
                        } else {
                            let top = (((m as u64) << (bits - 1 - count)) as u32) & m;
                            let t = v & top;
                            t != 0 && t != top
                        };
                    }
                    v = if count >= bits { 0 } else { w as u32 & m };
                }
                (0, false) => {
                    let sv = sext(v, sz) as i32;
                    self.f.c = (sv >> (count - 1).min(31)) & 1 != 0;
                    self.f.x = self.f.c;
                    v = (sv >> count.min(31)) as u32 & m;
                }
                (1, false) => {
                    self.f.c = count <= bits && ((v as u64) >> (count - 1)) & 1 != 0;
                    self.f.x = self.f.c;
                    v = if count >= bits { 0 } else { v >> count };
                }
                (2, _) => {
                    // A rotation of bits + 1 positions, X on top.
                    let n = bits + 1;
                    let k = count % n;
                    let k = if left { k } else { (n - k) % n };
                    let all = v as u64 | (self.f.x as u64) << bits;
                    let r = (all << k | all >> (n - k)) & ((1 << n) - 1);
                    v = r as u32 & m;
                    self.f.x = r >> bits & 1 != 0;
                    self.f.c = self.f.x;
                }
                _ => {
                    let k = count % bits;
                    let k = if left { k } else { (bits - k) % bits };
                    if k != 0 {
                        v = (v << k | v >> (bits - k)) & m;
                    }
                    self.f.c = if left { v & 1 != 0 } else { v & h != 0 };
                }
            }
        }
        self.f.n = v & h != 0;
        self.f.z = v == 0;
        v
    }

    // ---- decoding ---------------------------------------------------------------------------

    #[inline(always)]
    pub(super) fn exec<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        match op >> 12 {
            0 => self.line0(bus, op),
            1 => self.op_move(bus, op, 1),
            2 => self.op_move(bus, op, 4),
            3 => self.op_move(bus, op, 2),
            4 => self.line4(bus, op),
            5 => self.line5(bus, op),
            6 => self.line6(bus, op),
            7 => {
                if op & 0x100 != 0 {
                    return self.trap(Why::Before(4));
                }
                self.clk(bus, 2);
                let v = op as i8 as u32;
                self.d[(op >> 9 & 7) as usize] = v;
                self.logic(4, v);
                Ok(())
            }
            8 | 0xc => self.line8c(bus, op),
            9 | 0xd => self.line9d(bus, op),
            0xa => self.trap(Why::Before(10)),
            0xb => self.lineb(bus, op),
            0xe => self.linee(bus, op),
            _ => match op >> 9 & 7 {
                2 | 3 if Self::M040 => self.line_f4(bus, op),
                0 if !Self::M040 => self.op_mmu(bus, op),
                1 => self.op_fpu(bus, op),
                _ => self.trap(Why::Before(11)),
            },
        }
    }

    #[inline(always)]
    fn op_move<B: Bus32>(&mut self, bus: &mut B, op: u32, sz: u32) -> R<()> {
        let (mode, r) = (op >> 6 & 7, (op >> 9 & 7) as usize);
        if mode == 7 && r > 1 || mode == 1 && sz == 1 {
            return self.trap(Why::Before(4));
        }
        self.clk(bus, 2);
        if Self::M040 && mode > 1 {
            self.clk4(bus, move_time(op));
        }
        let v = self.source(bus, op, sz, ALL)?;
        match mode {
            0 => self.set_d(r, sz, v),
            1 => {
                self.set_a(bus, r, sext(v, sz));
                return Ok(());
            }
            _ => {
                let to = self.ea_mr(bus, mode, r, sz)?;
                self.logic(sz, v);
                return self.store(bus, to, sz, v);
            }
        }
        self.logic(sz, v);
        Ok(())
    }

    fn line0<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        if op & 0x138 == 0x108 {
            return self.movep(bus, op);
        }
        if op & 0x100 != 0 {
            let n = self.d[(op >> 9 & 7) as usize];
            return self.bit(bus, op, n);
        }
        let kind = op >> 9 & 7;
        if kind == 4 {
            let n = self.fetch(bus)? & 0xff;
            return self.bit(bus, op, n);
        }
        if op >> 6 & 3 == 3 {
            return match kind {
                0..=2 => self.cmp2(bus, op),
                5..=7 => self.cas(bus, op),
                _ => self.trap(Why::Before(4)),
            };
        }
        let sz = size(op);
        if kind == 7 {
            return self.moves(bus, op, sz);
        }
        if op & 0x3f == 0x3c && matches!(kind, 0 | 1 | 5) {
            // To the condition codes or the status register.
            if sz == 4 {
                return self.trap(Why::Before(4));
            }
            if sz == 2 {
                self.privileged()?;
            }
            let v = self.fetch(bus)?;
            self.clk(bus, 8);
            let old = self.sr() as u32;
            let new = match kind {
                0 => old | v,
                1 => old & v,
                _ => old ^ v,
            };
            if sz == 1 {
                self.set_ccr(new as u8);
            } else {
                self.set_sr(new as u16);
                self.changed_flow = true;
            }
            return Ok(());
        }
        self.need(op, if kind == 6 { DATA & 0x7ff } else { DATA_ALT })?;
        self.clk(bus, 2);
        let s = match sz {
            1 => self.fetch(bus)? & 0xff,
            2 => self.fetch(bus)?,
            _ => self.fetch32(bus)?,
        };
        if matches!(op >> 3 & 7, 3..=5) || op & 0x3e == 0x38 {
            self.clk4(bus, 1);
        }
        let ea = self.ea(bus, op, sz)?;
        let d = self.load(bus, ea, sz)?;
        let r = match kind {
            0 => d | s,
            1 => d & s,
            5 => d ^ s,
            2 => {
                let r = self.sub(sz, d, s);
                return self.store(bus, ea, sz, r);
            }
            3 => {
                let r = self.add(sz, d, s);
                return self.store(bus, ea, sz, r);
            }
            _ => {
                self.cmp(sz, d, s);
                return Ok(());
            }
        };
        self.logic(sz, r);
        self.store(bus, ea, sz, r)
    }
    fn movep<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let (dn, f) = ((op >> 9 & 7) as usize, self.fcd());
        let a = self.a[op as usize & 7].wrapping_add(self.fetch(bus)? as i16 as u32);
        let n = if op & 0x40 != 0 { 4 } else { 2 };
        self.clk(bus, 6);
        if op & 0x80 != 0 {
            for i in 0..n {
                self.wr(bus, a.wrapping_add(2 * i), f, 1, self.d[dn] >> (8 * (n - 1 - i)) & 0xff)?;
            }
        } else {
            let mut v = 0;
            for i in 0..n {
                v = v << 8 | self.rd(bus, a.wrapping_add(2 * i), f, 1)?;
            }
            self.set_d(dn, n, v);
        }
        Ok(())
    }
    fn bit<B: Bus32>(&mut self, bus: &mut B, op: u32, n: u32) -> R<()> {
        let kind = op >> 6 & 3;
        let set = match (kind, op & 0x100 != 0) {
            (0, true) => DATA,
            (0, false) => DATA & 0x7ff,
            _ => DATA_ALT,
        };
        self.need(op, set)?;
        self.clk(bus, 4);
        let sz = if op & 0x38 == 0 { 4 } else { 1 };
        let ea = self.ea(bus, op, sz)?;
        let v = self.load(bus, ea, sz)?;
        let b = 1 << (n & (sz * 8 - 1));
        self.f.z = v & b == 0;
        let r = match kind {
            0 => return Ok(()),
            1 => v ^ b,
            2 => v & !b,
            _ => v | b,
        };
        self.store(bus, ea, sz, r)
    }
    fn cmp2<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let sz = 1 << (op >> 9 & 3);
        self.need(op, CONTROL)?;
        let w = self.fetch(bus)?;
        let Ea::M(a, f) = self.ea(bus, op, sz)? else { unreachable!() };
        let (lo, hi) = (self.rd(bus, a, f, sz)?, self.rd(bus, a.wrapping_add(sz), f, sz)?);
        self.clk(bus, 14);
        let r = (w >> 12) as usize & 7;
        let (v, lo, hi) =
            if w & 0x8000 != 0 { (self.a[r], sext(lo, sz), sext(hi, sz)) } else { (self.d[r] & mask(sz), lo, hi) };
        // Unsigned distances from the lower bound work for either signedness.
        self.f.z = v == lo || v == hi;
        let m = if w & 0x8000 != 0 { u32::MAX } else { mask(sz) };
        self.f.c = v.wrapping_sub(lo) & m > hi.wrapping_sub(lo) & m;
        if w & 0x800 != 0 && self.f.c {
            return self.trap(Why::After(6));
        }
        Ok(())
    }
    fn cas<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let sz = 1 << ((op >> 9 & 3) - 1);
        if op & 0x3f == 0x3c && sz > 1 {
            return self.cas2(bus, sz);
        }
        self.need(op, MEM_ALT)?;
        let w = self.fetch(bus)?;
        let Ea::M(a, f) = self.ea(bus, op, sz)? else { unreachable!() };
        self.clk(bus, 10);
        let (dc, du) = (w as usize & 7, w as usize >> 6 & 7);
        let v = self.rd_l(bus, a, f, sz, true)?;
        self.cmp(sz, v, self.d[dc] & mask(sz));
        if self.f.z {
            self.wr_l(bus, a, f, sz, self.d[du], true)
        } else {
            self.wr_l(bus, a, f, sz, v, true)?;
            self.set_d(dc, sz, v);
            Ok(())
        }
    }
    fn cas2<B: Bus32>(&mut self, bus: &mut B, sz: u32) -> R<()> {
        let w = [self.fetch(bus)?, self.fetch(bus)?];
        let f = self.fcd();
        let reg =
            |s: &Self, w: u32| if w & 0x8000 != 0 { s.a[w as usize >> 12 & 7] } else { s.d[w as usize >> 12 & 7] };
        let a = [reg(self, w[0]), reg(self, w[1])];
        self.clk(bus, 14);
        let v = [self.rd_l(bus, a[0], f, sz, true)?, self.rd_l(bus, a[1], f, sz, true)?];
        let dc = |i: usize| w[i] as usize & 7;
        self.cmp(sz, v[0], self.d[dc(0)] & mask(sz));
        if self.f.z {
            self.cmp(sz, v[1], self.d[dc(1)] & mask(sz));
        }
        if self.f.z {
            self.wr_l(bus, a[0], f, sz, self.d[w[0] as usize >> 6 & 7], true)?;
            self.wr_l(bus, a[1], f, sz, self.d[w[1] as usize >> 6 & 7], true)
        } else {
            self.set_d(dc(1), sz, v[1]);
            self.set_d(dc(0), sz, v[0]);
            Ok(())
        }
    }
    fn moves<B: Bus32>(&mut self, bus: &mut B, op: u32, sz: u32) -> R<()> {
        self.need(op, MEM_ALT)?;
        self.privileged()?;
        let w = self.fetch(bus)?;
        let Ea::M(a, _) = self.ea(bus, op, sz)? else { unreachable!() };
        self.clk(bus, 5);
        let r = (w >> 12) as usize & 7;
        if w & 0x800 != 0 {
            let v = if w & 0x8000 != 0 { self.a[r] } else { self.d[r] };
            return self.wr(bus, a, self.dfc, sz, v);
        }
        let v = self.rd(bus, a, self.sfc, sz)?;
        if w & 0x8000 != 0 {
            self.a[r] = sext(v, sz);
        } else {
            self.set_d(r, sz, v);
        }
        Ok(())
    }

    fn line4<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        if op & 0x100 != 0 {
            let r = (op >> 9 & 7) as usize;
            return match op >> 6 & 7 {
                7 if op & 0xff8 == 0x9c0 => {
                    // EXTB.L
                    self.clk(bus, 4);
                    let r = op as usize & 7;
                    self.d[r] = self.d[r] as i8 as u32;
                    self.logic(4, self.d[r]);
                    Ok(())
                }
                7 => {
                    let a = self.address(bus, op, CONTROL)?;
                    self.clk(bus, 2);
                    self.a[r] = a;
                    Ok(())
                }
                k @ (4 | 6) => {
                    let sz = if k == 6 { 2 } else { 4 };
                    let bound = self.source(bus, op, sz, DATA)?;
                    self.clk(bus, 8);
                    let (v, bound) = (sext(self.d[r], sz) as i32, sext(bound, sz) as i32);
                    self.f.c = false;
                    self.f.v = false;
                    self.f.z = v == 0;
                    if v < 0 || v > bound {
                        self.f.n = v < 0;
                        return self.trap(Why::After(6));
                    }
                    Ok(())
                }
                _ => self.trap(Why::Before(4)),
            };
        }
        match op >> 6 & 0x3f {
            k @ (0..=2 | 8..=10 | 0x10..=0x12 | 0x18..=0x1a) => {
                self.need(op, DATA_ALT)?;
                let sz = size(op);
                self.clk(bus, 2);
                let ea = self.ea(bus, op, sz)?;
                if k >> 3 == 1 {
                    // CLR does not read first, unlike on the 68000.
                    self.logic(sz, 0);
                    return self.store(bus, ea, sz, 0);
                }
                let v = self.load(bus, ea, sz)?;
                let r = match k >> 3 {
                    0 => self.subx(sz, 0, v),
                    2 => self.sub(sz, 0, v),
                    _ => {
                        self.logic(sz, !v);
                        !v
                    }
                };
                self.store(bus, ea, sz, r)
            }
            3 => {
                self.privileged()?;
                self.need(op, DATA_ALT)?;
                self.clk(bus, 4);
                let ea = self.ea(bus, op, 2)?;
                self.store(bus, ea, 2, self.sr() as u32)
            }
            0xb => {
                self.need(op, DATA_ALT)?;
                self.clk(bus, 4);
                let ea = self.ea(bus, op, 2)?;
                self.store(bus, ea, 2, self.ccr() as u32)
            }
            0x13 => {
                let v = self.source(bus, op, 2, DATA)?;
                self.clk(bus, 4);
                self.set_ccr(v as u8);
                Ok(())
            }
            0x1b => {
                self.privileged()?;
                let v = self.source(bus, op, 2, DATA)?;
                self.clk(bus, 8);
                self.set_sr(v as u16);
                self.changed_flow = true;
                Ok(())
            }
            0x20 if op & 0x38 == 8 => {
                // LINK.L
                let d = self.fetch32(bus)?;
                self.link(bus, op as usize & 7, d)
            }
            0x20 => {
                self.need(op, DATA_ALT)?;
                self.clk(bus, 6);
                let ea = self.ea(bus, op, 1)?;
                let v = self.load(bus, ea, 1)?;
                let r = self.sbcd(0, v);
                self.store(bus, ea, 1, r)
            }
            0x21 if op & 0x38 == 0 => {
                self.clk(bus, 4);
                self.clk4(bus, 1);
                let r = op as usize & 7;
                self.d[r] = self.d[r].rotate_left(16);
                self.logic(4, self.d[r]);
                Ok(())
            }
            // BKPT: nothing answers the breakpoint cycle.
            0x21 if op & 0x38 == 8 => self.trap(Why::Before(4)),
            0x21 => {
                let a = self.address(bus, op, CONTROL)?;
                self.clk(bus, 2);
                self.push(bus, 4, a)
            }
            k @ (0x22 | 0x23) if op & 0x38 == 0 => {
                self.clk(bus, 4);
                let r = op as usize & 7;
                if k == 0x22 {
                    self.clk4(bus, 1);
                    self.set_d(r, 2, self.d[r] as i8 as u32);
                    self.logic(2, self.d[r]);
                } else {
                    self.d[r] = self.d[r] as i16 as u32;
                    self.logic(4, self.d[r]);
                }
                Ok(())
            }
            0x22 | 0x23 | 0x32 | 0x33 => self.movem(bus, op),
            0x28..=0x2a => {
                let sz = size(op);
                self.clk(bus, 2);
                let v = self.source(bus, op, sz, ALL)?;
                self.logic(sz, v);
                Ok(())
            }
            0x2b => {
                self.need(op, DATA_ALT)?; // also excludes ILLEGAL, $4AFC
                self.clk(bus, 4);
                let ea = self.ea(bus, op, 1)?;
                if let Ea::M(a, f) = ea {
                    let v = self.rd_l(bus, a, f, 1, true)?;
                    self.logic(1, v);
                    return self.wr_l(bus, a, f, 1, v | 0x80, true);
                }
                let v = self.load(bus, ea, 1)?;
                self.logic(1, v);
                self.store(bus, ea, 1, v | 0x80)
            }
            0x30 => self.mul_long(bus, op),
            0x31 => self.div_long(bus, op),
            0x39 => self.line4e(bus, op),
            0x3a => {
                let to = self.address(bus, op, CONTROL)?;
                self.clk(bus, 2);
                self.clk4(bus, 2);
                self.push(bus, 4, self.pc)?;
                self.jump(to);
                Ok(())
            }
            0x3b => {
                let to = self.address(bus, op, CONTROL)?;
                self.clk(bus, 2);
                self.clk4(bus, 2);
                self.jump(to);
                Ok(())
            }
            _ => self.trap(Why::Before(4)),
        }
    }
    fn link<B: Bus32>(&mut self, bus: &mut B, r: usize, d: u32) -> R<()> {
        self.clk(bus, 4);
        self.clk4(bus, 2);
        self.push(bus, 4, self.a[r])?;
        self.a[r] = self.a[7];
        self.a[7] = self.a[7].wrapping_add(d);
        Ok(())
    }
    fn movem<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let sz = if op & 0x40 != 0 { 4 } else { 2 };
        let to_regs = op & 0x400 != 0;
        self.need(op, if to_regs { CONTROL | 8 } else { CONTROL_ALT | 0x10 })?;
        let list = self.fetch(bus)?;
        self.clk4(bus, 1 + list.count_ones());
        let (mode, r) = (op >> 3 & 7, op as usize & 7);
        if matches!(mode, 3 | 4) {
            self.settle(bus, r);
        }
        if mode == 4 {
            self.clk(bus, 4);
            let f = self.fcd();
            let mut a = self.a[r];
            for i in (0..16).filter(|i| list >> i & 1 != 0) {
                let n = 15 - i;
                a = a.wrapping_sub(sz);
                let mut v = if n < 8 { self.d[n] } else { self.a[n - 8] };
                if n == r + 8 {
                    v = v.wrapping_sub(sz);
                }
                self.wr(bus, a, f, sz, v)?;
            }
            self.a[r] = a;
            return Ok(());
        }
        let ea = if mode == 3 { Ea::M(self.a[r], self.fcd()) } else { self.ea(bus, op, sz)? };
        let Ea::M(mut a, f) = ea else { unreachable!() };
        self.clk(bus, if to_regs { 8 } else { 4 });
        if !to_regs {
            for i in (0..16).filter(|i| list >> i & 1 != 0) {
                let v = if i < 8 { self.d[i] } else { self.a[i - 8] };
                self.wr(bus, a, f, sz, v)?;
                a = a.wrapping_add(sz);
            }
            return Ok(());
        }
        let mut v = [0; 16];
        for i in (0..16).filter(|i| list >> i & 1 != 0) {
            v[i] = sext(self.rd(bus, a, f, sz)?, sz);
            a = a.wrapping_add(sz);
        }
        for i in (0..16).filter(|i| list >> i & 1 != 0) {
            if i < 8 {
                self.d[i] = v[i]
            } else {
                self.set_a(bus, i - 8, v[i])
            }
        }
        if mode == 3 {
            self.a[r] = a;
        }
        Ok(())
    }
    fn mul_long<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        self.need(op, DATA)?;
        let w = self.fetch(bus)?;
        let ea = self.ea(bus, op, 4)?;
        let s = self.load(bus, ea, 4)?;
        self.clk(bus, 44);
        self.clk4(bus, 19);
        let (l, h) = ((w >> 12) as usize & 7, w as usize & 7);
        let signed = w & 0x800 != 0;
        let r = if signed {
            (s as i32 as i64).wrapping_mul(self.d[l] as i32 as i64) as u64
        } else {
            s as u64 * self.d[l] as u64
        };
        let wide = w & 0x400 != 0;
        self.f.c = false;
        if wide {
            self.f.n = r >> 63 != 0;
            self.f.z = r == 0;
            self.f.v = false;
            self.d[h] = (r >> 32) as u32;
        } else {
            self.f.n = r as u32 >> 31 != 0;
            self.f.z = r as u32 == 0;
            self.f.v = if signed { r as i64 != r as i32 as i64 } else { r >> 32 != 0 };
        }
        self.d[l] = r as u32;
        Ok(())
    }
    fn div_long<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        self.need(op, DATA)?;
        let w = self.fetch(bus)?;
        let ea = self.ea(bus, op, 4)?;
        let s = self.load(bus, ea, 4)?;
        let (q, r) = ((w >> 12) as usize & 7, w as usize & 7);
        let (signed, wide) = (w & 0x800 != 0, w & 0x400 != 0);
        self.f.c = false;
        if s == 0 {
            self.f.v = false;
            return self.trap(Why::After(5));
        }
        self.clk(bus, if signed { 90 } else { 78 });
        self.clk4(bus, 43);
        let (quo, rem) = if signed {
            let d = if wide { ((self.d[r] as u64) << 32 | self.d[q] as u64) as i64 } else { self.d[q] as i32 as i64 };
            let s = s as i32 as i64;
            let quo = d.wrapping_div(s);
            if quo != quo as i32 as i64 || d == i64::MIN && s == -1 {
                self.f.v = true;
                return Ok(());
            }
            (quo as u32, d.wrapping_rem(s) as u32)
        } else {
            let d = if wide { (self.d[r] as u64) << 32 | self.d[q] as u64 } else { self.d[q] as u64 };
            let quo = d / s as u64;
            if quo >> 32 != 0 {
                self.f.v = true;
                return Ok(());
            }
            (quo as u32, (d % s as u64) as u32)
        };
        self.d[r] = rem;
        self.d[q] = quo;
        self.logic(4, quo);
        Ok(())
    }
    fn line4e<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let r = op as usize & 7;
        match op & 0x3f {
            0..=0x0f => {
                self.clk(bus, 10);
                self.trap(Why::Trap(32 + (op & 15) as u8))
            }
            0x10..=0x17 => {
                let d = self.fetch(bus)? as i16 as u32;
                self.link(bus, r, d)
            }
            0x18..=0x1f => {
                self.clk(bus, 4);
                self.clk4(bus, 1);
                self.settle(bus, r);
                let v = self.rd(bus, self.a[r], self.fcd(), 4)?;
                self.a[7] = self.a[r].wrapping_add(4);
                self.set_a(bus, r, v);
                Ok(())
            }
            0x20..=0x27 => {
                self.privileged()?;
                self.clk(bus, 4);
                self.usp = self.a[r];
                Ok(())
            }
            0x28..=0x2f => {
                self.privileged()?;
                self.clk(bus, 4);
                self.a[r] = self.usp;
                Ok(())
            }
            0x30 => {
                self.privileged()?;
                bus.reset_devices();
                self.clk(bus, 518);
                Ok(())
            }
            0x31 => {
                self.clk(bus, 2);
                self.overlap = 0; // waits for the bus to be idle
                self.clk4(bus, 7);
                self.changed_flow = true;
                Ok(())
            }
            0x32 => {
                self.privileged()?;
                let v = self.fetch(bus)?;
                self.clk(bus, 8);
                self.set_sr(v as u16);
                self.stopped = true;
                Ok(())
            }
            0x33 => {
                self.privileged()?;
                self.clk(bus, 8);
                self.rte(bus)
            }
            0x34 => {
                let d = self.fetch(bus)? as i16 as u32;
                self.clk(bus, 7);
                self.clk4(bus, 4);
                let to = self.pop(bus, 4)?;
                self.a[7] = self.a[7].wrapping_add(d);
                self.jump(to);
                Ok(())
            }
            0x35 => {
                self.clk(bus, 7);
                self.clk4(bus, 4);
                let to = self.pop(bus, 4)?;
                self.jump(to);
                Ok(())
            }
            0x36 => {
                self.clk(bus, 2);
                if self.f.v {
                    self.trap(Why::After(7))
                } else {
                    Ok(())
                }
            }
            0x37 => {
                self.clk(bus, 9);
                let ccr = self.pop(bus, 2)?;
                let to = self.pop(bus, 4)?;
                self.set_ccr(ccr as u8);
                self.jump(to);
                Ok(())
            }
            0x3a | 0x3b => self.movec(bus, op & 1 != 0),
            _ => self.trap(Why::Before(4)),
        }
    }
    fn movec<B: Bus32>(&mut self, bus: &mut B, write: bool) -> R<()> {
        self.privileged()?;
        let w = self.fetch(bus)?;
        let r = (w >> 12) as usize & 7;
        let v = if w & 0x8000 != 0 { self.a[r] } else { self.d[r] };
        let sp = self.stack_pointers();
        self.clk(bus, 6);
        let old = match w & 0xfff {
            0 => self.sfc as u32,
            1 => self.dfc as u32,
            2 => self.cacr,
            3..=7 | 0x805..=0x807 if Self::M040 => *self.m040.register(w & 0xfff),
            0x802 if Self::M040 => return self.trap(Why::Before(4)),
            0x800 => sp[0],
            0x801 => self.vbr,
            0x802 => self.caar,
            0x803 => sp[2],
            0x804 => sp[1],
            _ => return self.trap(Why::Before(4)),
        };
        if !write {
            if w & 0x8000 != 0 {
                self.a[r] = old
            } else {
                self.d[r] = old
            }
            return Ok(());
        }
        match w & 0xfff {
            0 => self.sfc = v as u8 & 7,
            1 => self.dfc = v as u8 & 7,
            2 => self.set_cacr(v),
            n @ (3..=7 | 0x805..=0x807) if Self::M040 => self.set_mmu4(n, v),
            0x800 => self.usp = v,
            0x801 => self.vbr = v,
            0x802 => self.caar = v,
            n => {
                if (n == 0x803) == self.m {
                    self.a[7] = v
                }
                if n == 0x803 {
                    self.msp = v
                } else {
                    self.isp = v
                }
            }
        }
        Ok(())
    }

    fn line5<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let sz = size(op);
        let mode = op >> 3 & 7;
        if sz == 8 {
            let yes = self.cond(op >> 8);
            if mode == 1 {
                let at = self.pc;
                let d = self.fetch(bus)? as i16 as u32;
                return self.dbcc(bus, op as usize & 7, yes, at.wrapping_add(d));
            }
            if mode == 7 && matches!(op & 7, 2..=4) {
                // TRAPcc with no, a word or a long operand.
                match op & 7 {
                    2 => _ = self.fetch(bus)?,
                    3 => _ = self.fetch32(bus)?,
                    _ => {}
                }
                self.clk(bus, 4);
                return if yes { self.trap(Why::After(7)) } else { Ok(()) };
            }
            self.need(op, DATA_ALT)?;
            self.clk(bus, 4);
            let ea = self.ea(bus, op, 1)?;
            return self.store(bus, ea, 1, if yes { 0xff } else { 0 });
        }
        self.need(op, ALTERABLE)?;
        let q = match op >> 9 & 7 {
            0 => 8,
            n => n,
        };
        self.clk(bus, 2);
        if mode == 1 {
            if sz == 1 {
                return self.trap(Why::Before(4));
            }
            let r = op as usize & 7;
            self.set_a(bus, r, if op & 0x100 != 0 { self.a[r].wrapping_sub(q) } else { self.a[r].wrapping_add(q) });
            return Ok(());
        }
        if matches!(mode, 3 | 4) {
            self.clk4(bus, 1);
        }
        let ea = self.ea(bus, op, sz)?;
        let v = self.load(bus, ea, sz)?;
        let r = if op & 0x100 != 0 { self.sub(sz, v, q) } else { self.add(sz, v, q) };
        self.store(bus, ea, sz, r)
    }
    #[inline(always)]
    pub(super) fn dbcc<B: Bus32>(&mut self, bus: &mut B, r: usize, done: bool, to: u32) -> R<()> {
        self.clk(bus, 6);
        self.clk4(bus, 2);
        if done {
            return Ok(());
        }
        let n = (self.d[r] as u16).wrapping_sub(1);
        self.set_d(r, 2, n as u32);
        if n != 0xffff {
            self.jump(to);
        } else {
            self.clk(bus, 4);
        }
        Ok(())
    }
    #[inline(always)]
    fn line6<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let at = self.pc;
        let d = match op & 0xff {
            0 => self.fetch(bus)? as i16 as u32,
            0xff => self.fetch32(bus)?,
            d => d as i8 as u32,
        };
        let to = at.wrapping_add(d);
        match op >> 8 & 15 {
            1 => {
                self.clk(bus, 6);
                self.clk4(bus, 1);
                self.push(bus, 4, self.pc)?;
                self.jump(to);
            }
            cc if self.cond(cc) => {
                self.clk(bus, 6);
                self.clk4(bus, 1);
                self.jump(to);
            }
            _ => {
                self.clk(bus, 4);
                self.clk4(bus, 2);
            }
        }
        Ok(())
    }

    /// OR and AND, with the multiplications, divisions and decimals.
    fn line8c<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let and = op & 0x4000 != 0;
        let dn = (op >> 9 & 7) as usize;
        let r = op as usize & 7;
        if op >> 6 & 3 == 3 {
            let s = self.source(bus, op, 2, DATA)?;
            let signed = op & 0x100 != 0;
            if and {
                self.clk(bus, 28);
                self.clk4(bus, if signed { 15 } else { 13 });
                let v = if signed {
                    (s as i16 as i32).wrapping_mul(self.d[dn] as i16 as i32) as u32
                } else {
                    s * (self.d[dn] & 0xffff)
                };
                self.d[dn] = v;
                self.logic(4, v);
                return Ok(());
            }
            return self.div_word(bus, dn, s, signed);
        }
        let sz = size(op);
        if op & 0x100 != 0 && op & 0x30 == 0 {
            let mem = op & 8 != 0;
            return match (and, sz) {
                (_, 1) => {
                    self.clk(bus, 4);
                    if !mem {
                        let (d, s) = (self.d[dn] & 0xff, self.d[r] & 0xff);
                        let v = if and { self.abcd(d, s) } else { self.sbcd(d, s) };
                        self.set_d(dn, 1, v);
                        return Ok(());
                    }
                    self.clk(bus, 9);
                    let s = self.ea_mr(bus, 4, r, 1)?;
                    let s = self.load(bus, s, 1)?;
                    let ea = self.ea_mr(bus, 4, dn, 1)?;
                    let d = self.load(bus, ea, 1)?;
                    let v = if and { self.abcd(d, s) } else { self.sbcd(d, s) };
                    self.store(bus, ea, 1, v)
                }
                (false, _) => {
                    // PACK and UNPK
                    let add = self.fetch(bus)?;
                    let pack = sz == 2;
                    let (from, to) = if pack { (2, 1) } else { (1, 2) };
                    self.clk(bus, if mem { 13 } else { 6 });
                    let s = if mem {
                        let ea = self.ea_mr(bus, 4, r, from)?;
                        self.load(bus, ea, from)?
                    } else {
                        self.d[r] & mask(from)
                    };
                    let v = if pack {
                        let t = s.wrapping_add(add);
                        t >> 4 & 0xf0 | t & 0xf
                    } else {
                        (s << 4 & 0xf00 | s & 0xf).wrapping_add(add) & 0xffff
                    };
                    let ea = if mem { self.ea_mr(bus, 4, dn, to)? } else { Ea::D(dn) };
                    self.store(bus, ea, to, v)
                }
                (true, 2) => {
                    self.clk(bus, 4);
                    if mem {
                        self.a.swap(dn, r)
                    } else {
                        self.d.swap(dn, r)
                    }
                    Ok(())
                }
                (true, _) if mem => {
                    self.clk(bus, 4);
                    std::mem::swap(&mut self.d[dn], &mut self.a[r]);
                    Ok(())
                }
                _ => self.trap(Why::Before(4)),
            };
        }
        self.clk(bus, 2);
        if op & 0x100 == 0 {
            let s = self.source(bus, op, sz, DATA)?;
            let v = if and { self.d[dn] & s } else { self.d[dn] | s };
            self.set_d(dn, sz, v);
            self.logic(sz, v);
            return Ok(());
        }
        self.need(op, MEM_ALT)?;
        let ea = self.ea(bus, op, sz)?;
        let d = self.load(bus, ea, sz)?;
        let v = if and { self.d[dn] & d } else { self.d[dn] | d };
        self.logic(sz, v);
        self.store(bus, ea, sz, v)
    }
    fn div_word<B: Bus32>(&mut self, bus: &mut B, dn: usize, s: u32, signed: bool) -> R<()> {
        self.f.c = false;
        if s == 0 {
            self.f.v = false;
            return self.trap(Why::After(5));
        }
        self.clk(bus, if signed { 56 } else { 44 });
        self.clk4(bus, 26);
        let d = self.d[dn];
        let (q, r, over) = if signed {
            let (d, s) = (d as i32 as i64, s as i16 as i64);
            let q = d / s;
            (q as u32, (d % s) as u32, q != q as i16 as i64)
        } else {
            (d / s, d % s, d / s > 0xffff)
        };
        if over {
            self.f.v = true;
            return Ok(());
        }
        self.d[dn] = r << 16 | q & 0xffff;
        self.logic(2, q);
        Ok(())
    }

    /// ADD and SUB.
    #[inline(always)]
    fn line9d<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let add = op & 0x4000 != 0;
        let dn = (op >> 9 & 7) as usize;
        if op >> 6 & 3 == 3 {
            let sz = if op & 0x100 != 0 { 4 } else { 2 };
            self.clk(bus, if sz == 4 { 2 } else { 4 });
            let s = sext(self.source(bus, op, sz, ALL)?, sz);
            self.set_a(bus, dn, if add { self.a[dn].wrapping_add(s) } else { self.a[dn].wrapping_sub(s) });
            return Ok(());
        }
        let sz = size(op);
        self.clk(bus, 2);
        if op & 0x100 == 0 {
            let s = self.source(bus, op, sz, ALL)?;
            let d = self.d[dn] & mask(sz);
            let v = if add { self.add(sz, d, s) } else { self.sub(sz, d, s) };
            self.set_d(dn, sz, v);
            return Ok(());
        }
        if op & 0x30 == 0 {
            let r = op as usize & 7;
            if op & 8 == 0 {
                let (d, s) = (self.d[dn] & mask(sz), self.d[r] & mask(sz));
                let v = if add { self.addx(sz, d, s) } else { self.subx(sz, d, s) };
                self.set_d(dn, sz, v);
                return Ok(());
            }
            self.clk(bus, 4);
            let s = self.ea_mr(bus, 4, r, sz)?;
            let s = self.load(bus, s, sz)?;
            let ea = self.ea_mr(bus, 4, dn, sz)?;
            let d = self.load(bus, ea, sz)?;
            let v = if add { self.addx(sz, d, s) } else { self.subx(sz, d, s) };
            return self.store(bus, ea, sz, v);
        }
        self.need(op, MEM_ALT)?;
        let ea = self.ea(bus, op, sz)?;
        let d = self.load(bus, ea, sz)?;
        let s = self.d[dn] & mask(sz);
        let v = if add { self.add(sz, d, s) } else { self.sub(sz, d, s) };
        self.store(bus, ea, sz, v)
    }
    #[inline(always)]
    fn lineb<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let dn = (op >> 9 & 7) as usize;
        if op >> 6 & 3 == 3 {
            let sz = if op & 0x100 != 0 { 4 } else { 2 };
            self.clk(bus, 4);
            let s = sext(self.source(bus, op, sz, ALL)?, sz);
            self.cmp(4, self.a[dn], s);
            return Ok(());
        }
        let sz = size(op);
        self.clk(bus, 2);
        if op & 0x100 == 0 {
            let s = self.source(bus, op, sz, ALL)?;
            self.cmp(sz, self.d[dn] & mask(sz), s);
            return Ok(());
        }
        if op & 0x38 == 8 {
            self.clk(bus, 2);
            let s = self.ea_mr(bus, 3, op as usize & 7, sz)?;
            let s = self.load(bus, s, sz)?;
            let d = self.ea_mr(bus, 3, dn, sz)?;
            let d = self.load(bus, d, sz)?;
            self.cmp(sz, d, s);
            return Ok(());
        }
        self.need(op, DATA_ALT)?;
        let ea = self.ea(bus, op, sz)?;
        let v = self.load(bus, ea, sz)? ^ self.d[dn] & mask(sz);
        self.logic(sz, v);
        self.store(bus, ea, sz, v)
    }

    fn linee<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let left = op & 0x100 != 0;
        if op >> 6 & 3 == 3 {
            if op & 0x800 != 0 {
                return self.bit_field(bus, op);
            }
            self.need(op, MEM_ALT)?;
            self.clk(bus, 6);
            let ea = self.ea(bus, op, 2)?;
            let v = self.load(bus, ea, 2)?;
            let v = self.shift(op >> 9 & 3, left, 2, v, 1);
            return self.store(bus, ea, 2, v);
        }
        let (kind, sz, r) = (op >> 3 & 3, size(op), op as usize & 7);
        let n = op >> 9 & 7;
        let count = if op & 0x20 != 0 {
            self.clk(bus, 2);
            self.clk4(bus, 1);
            self.d[n as usize] & 63
        } else if n == 0 {
            8
        } else {
            n
        };
        self.clk(
            bus,
            match (kind, left) {
                (0, true) | (3, _) => 6,
                (2, _) => 10,
                _ => 4,
            },
        );
        self.clk4(bus, 1);
        let v = self.shift(kind, left, sz, self.d[r], count);
        self.set_d(r, sz, v);
        Ok(())
    }
    fn bit_field<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        // 0 TST, 1 EXTU, 2 CHG, 3 EXTS, 4 CLR, 5 FFO, 6 SET, 7 INS
        let kind = op >> 8 & 7;
        let set = if matches!(kind, 0 | 1 | 3 | 5) { CONTROL } else { CONTROL_ALT };
        self.need(op, set | 1)?;
        let w = self.fetch(bus)?;
        self.clk4(bus, 6);
        let dn = (w >> 12) as usize & 7;
        let mut offset = if w & 0x800 != 0 { self.d[w as usize >> 6 & 7] as i32 } else { (w >> 6 & 31) as i32 };
        let width = (if w & 0x20 != 0 { self.d[w as usize & 7] } else { w }).wrapping_sub(1) & 31;
        let width = width + 1;
        let ones = u32::MAX >> (32 - width);
        let r = op as usize & 7;
        // The field, right-aligned, wherever it is.
        let (field, place) = if op & 0x38 == 0 {
            self.clk(bus, 8);
            if Self::M040 {
                offset &= 31;
            }
            let up = self.d[r].rotate_left(offset as u32 & 31);
            (up >> (32 - width), None)
        } else {
            let Ea::M(a, f) = self.ea(bus, op, 1)? else { unreachable!() };
            self.clk(bus, 8);
            let a = a.wrapping_add((offset >> 3) as u32);
            let skip = offset as u32 & 7;
            let n = (skip + width).div_ceil(8);
            let mut v = self.rd(bus, a, f, n.min(4))? as u64;
            if n > 4 {
                v = v << 8 | self.rd(bus, a.wrapping_add(4), f, 1)? as u64;
            }
            let low = n * 8 - skip - width;
            ((v >> low) as u32 & ones, Some((a, f, n, v, low)))
        };
        let new = match kind {
            2 => !field & ones,
            4 => 0,
            6 => ones,
            7 => self.d[dn] & ones,
            _ => field,
        };
        let seen = if kind == 7 { new } else { field };
        self.logic(4, seen << (32 - width));
        self.f.z = seen == 0;
        match kind {
            0 => {}
            1 => self.d[dn] = field,
            3 => self.d[dn] = ((field << (32 - width)) as i32 >> (32 - width)) as u32,
            5 => self.d[dn] = (offset as u32).wrapping_add((field << (32 - width)).leading_zeros().min(width)),
            _ => match place {
                None => {
                    let up = self.d[r].rotate_left(offset as u32 & 31);
                    let k = 32 - width;
                    let up = up & !(ones << k) | new << k;
                    self.d[r] = up.rotate_right(offset as u32 & 31);
                }
                Some((a, f, n, v, low)) => {
                    let v = v & !((ones as u64) << low) | (new as u64) << low;
                    if n > 4 {
                        self.wr(bus, a, f, 4, (v >> 8) as u32)?;
                        self.wr(bus, a.wrapping_add(4), f, 1, v as u32 & 0xff)?;
                    } else {
                        self.wr(bus, a, f, n, v as u32)?;
                    }
                }
            },
        }
        Ok(())
    }
}
