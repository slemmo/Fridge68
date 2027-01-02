//! The instructions.

use super::float::{self, exact, quick, Op};
use super::*;

pub(super) const OPS: [Op; 9] =
    [Op::Add, Op::Sub, Op::Mul, Op::Div, Op::Madd, Op::Msub, Op::Nmadd, Op::Nmsub, Op::Round];

#[inline(always)]
fn field(op: u32, shift: u32) -> usize {
    (op >> shift & 31) as usize
}
/// rD or rS, rA and rB.
#[inline(always)]
fn rd(op: u32) -> usize {
    field(op, 21)
}
#[inline(always)]
fn ra(op: u32) -> usize {
    field(op, 16)
}
#[inline(always)]
fn rb(op: u32) -> usize {
    field(op, 11)
}
#[inline(always)]
fn imm(op: u32) -> u32 {
    op as i16 as u32
}
/// Ones from bit `from` to bit `to`, counted from the top, around the end if
/// needed.
#[inline(always)]
fn mask(from: u32, to: u32) -> u32 {
    let (a, b) = (u32::MAX >> from, u32::MAX << (31 - to));
    if from <= to {
        a & b
    } else {
        a | b
    }
}
/// Four bits for each of 8.
#[inline(always)]
fn spread(v: u32) -> u32 {
    let v = (v | v << 12) & 0x000f_000f;
    let v = (v | v << 6) & 0x0303_0303;
    ((v | v << 3) & 0x1111_1111) * 15
}
/// How long a multiplication takes on the 601, by the size of a factor.
#[inline(always)]
fn multiply_time(v: u32) -> u64 {
    if (v as i32) >> 15 == (v as i32) >> 31 {
        5
    } else {
        9
    }
}

impl Ppc {
    // ---- small parts ------------------------------------------------------------------

    /// A base register: the number 0 stands for 0.
    #[inline(always)]
    fn base(&self, op: u32) -> u32 {
        let r = ra(op);
        if r == 0 {
            0
        } else {
            self.gpr[r]
        }
    }
    #[inline(always)]
    fn set_cr0(&mut self, v: u32) {
        let c = if (v as i32) < 0 {
            8
        } else if v != 0 {
            4
        } else {
            2
        };
        self.cr = self.cr & 0x0fff_ffff | (c | self.xer >> 31) << 28;
        self.cr_ready = self.clock + 1;
    }
    #[inline(always)]
    fn set_cr(&mut self, op: u32, c: u32) {
        let shift = 28 - (op >> 23 & 7) * 4;
        self.cr = self.cr & !(15 << shift) | c << shift;
        self.cr_ready = self.clock + 1;
    }
    /// With the Rc bit, the sign goes to CR0.
    #[inline(always)]
    fn finish(&mut self, op: u32, r: usize, v: u32) {
        self.gpr[r] = v;
        if op & 1 != 0 {
            self.set_cr0(v);
        }
    }
    #[inline(always)]
    fn overflow(&mut self, op: u32, over: bool) {
        if op & 0x400 != 0 {
            self.xer = if over { self.xer | xer::OV | xer::SO } else { self.xer & !xer::OV };
        }
    }
    #[inline(always)]
    fn carry(&mut self, on: bool) {
        self.xer = self.xer & !xer::CA | (on as u32) << 29;
    }
    /// a + b + carry for all the additions and subtractions.
    #[inline(always)]
    fn add(&mut self, op: u32, a: u32, b: u32, c: u32, carries: bool) {
        let wide = a as u64 + b as u64 + c as u64;
        let v = wide as u32;
        if carries {
            self.carry(wide >> 32 != 0);
        }
        self.overflow(op, (a ^ v) & (b ^ v) & 1 << 31 != 0);
        self.finish(op, rd(op), v);
    }
    #[inline(always)]
    fn compare(&mut self, op: u32, less: bool, greater: bool) {
        let c = if less {
            8
        } else if greater {
            4
        } else {
            2
        };
        self.set_cr(op, c | self.xer >> 31);
    }
    #[inline(always)]
    fn has_loaded(&mut self, r: usize) {
        self.loaded = (r as u32, self.clock + 1);
    }

    // ---- branches ---------------------------------------------------------------------

    fn condition(&mut self, op: u32, count: bool) -> bool {
        let bo = op >> 21;
        if bo & 4 == 0 && count {
            self.ctr = self.ctr.wrapping_sub(1);
        }
        let counted = bo & 4 != 0 || (self.ctr != 0) != (bo & 2 != 0);
        let holds = bo & 16 != 0 || (self.cr << (op >> 16 & 31) >> 31 != 0) == (bo & 8 != 0);
        let go = counted && holds;
        if bo & 16 == 0 && self.cr_ready > self.clock {
            // Guessed: back is taken and forth is not, unless the y bit says
            // otherwise.
            let back = op >> 26 == 16 && op & 0x8000 != 0;
            if go != (back != (bo & 1 != 0)) {
                self.clock = self.cr_ready + 1;
            }
        }
        go
    }
    #[inline(always)]
    fn jump(&mut self, to: u32) {
        self.next = to & !3;
        self.clock += 1;
    }

    // ---- loads and stores ---------------------------------------------------------------

    #[inline(always)]
    fn load<B: PpcBus>(&mut self, b: &mut B, op: u32, a: u32, kind: u32) -> Run<()> {
        self.clock += 1;
        let v = match kind {
            0 => u32::from_be_bytes(self.read(b, a)?),
            1 => self.read::<1, B>(b, a)?[0] as u32,
            2 => u16::from_be_bytes(self.read(b, a)?) as u32,
            _ => i16::from_be_bytes(self.read(b, a)?) as u32,
        };
        self.gpr[rd(op)] = v;
        self.has_loaded(rd(op));
        Ok(())
    }
    #[inline(always)]
    fn store<B: PpcBus>(&mut self, b: &mut B, op: u32, a: u32, kind: u32) -> Run<()> {
        self.need(rd(op) as u32);
        self.clock += 1;
        let v = self.gpr[rd(op)];
        match kind {
            0 => self.write(b, a, v.to_be_bytes()),
            1 => self.write(b, a, [v as u8]),
            _ => self.write(b, a, (v as u16).to_be_bytes()),
        }
    }
    #[inline(always)]
    fn load_float<B: PpcBus>(&mut self, b: &mut B, op: u32, a: u32, double: bool) -> Run<()> {
        self.floats()?;
        self.clock += 1;
        let v = if double {
            u64::from_be_bytes(self.read(b, a)?)
        } else {
            float::widen(u32::from_be_bytes(self.read(b, a)?))
        };
        self.fpr[rd(op)] = v;
        self.float_ready[rd(op)] = self.clock + 2;
        Ok(())
    }
    #[inline(always)]
    fn store_float<B: PpcBus>(&mut self, b: &mut B, op: u32, a: u32, double: bool) -> Run<()> {
        self.floats()?;
        self.clock = (self.clock + 1).max(self.float_ready[rd(op)].saturating_sub(1));
        let v = self.fpr[rd(op)];
        if double {
            self.write(b, a, v.to_be_bytes())
        } else {
            self.write(b, a, float::narrow(v).to_be_bytes())
        }
    }
    /// The forms that leave the address in rA.
    #[inline(always)]
    fn update(&mut self, op: u32, a: u32) {
        if ra(op) != 0 {
            self.gpr[ra(op)] = a;
        }
    }
    fn load_bytes<B: PpcBus>(&mut self, b: &mut B, op: u32, a: u32, n: u32) -> Run<()> {
        let mut words = [0u32; 32];
        for i in 0..n {
            let v = self.read::<1, B>(b, a.wrapping_add(i))?[0];
            words[i as usize / 4] |= (v as u32) << (24 - i % 4 * 8);
        }
        self.clock += n.div_ceil(4) as u64 + 1;
        let skips = self.is_601() && op >> 1 & 0x3ff == 533;
        for (i, &w) in words.iter().take(n.div_ceil(4) as usize).enumerate() {
            let r = (rd(op) + i) % 32;
            // The 601 leaves the registers of the address alone.
            if !(skips && (r == rb(op) || r == ra(op) && r != 0)) {
                self.gpr[r] = w;
            }
        }
        Ok(())
    }
    fn store_bytes<B: PpcBus>(&mut self, b: &mut B, op: u32, a: u32, n: u32) -> Run<()> {
        for i in 0..n {
            let w = self.gpr[(rd(op) + i as usize / 4) % 32];
            self.write(b, a.wrapping_add(i), [(w >> (24 - i % 4 * 8)) as u8])?;
        }
        self.clock += n.div_ceil(4) as u64 + 1;
        Ok(())
    }
    /// Load String and Compare Byte, which stops after the byte in the XER.
    fn load_until<B: PpcBus>(&mut self, b: &mut B, op: u32, a: u32) -> Run<()> {
        let (n, wanted) = (self.xer & 127, (self.xer >> 8) as u8);
        let mut words = [0u32; 32];
        let (mut i, mut found) = (0, false);
        while i < n && !found {
            let v = self.read::<1, B>(b, a.wrapping_add(i))?[0];
            words[i as usize / 4] |= (v as u32) << (24 - i % 4 * 8);
            found = v == wanted;
            i += 1;
        }
        self.clock += i.div_ceil(4) as u64 + 3;
        for (k, &w) in words.iter().take(i.div_ceil(4) as usize).enumerate() {
            let r = (rd(op) + k) % 32;
            if r != ra(op) && r != rb(op) {
                self.gpr[r] = w;
            }
        }
        self.xer = self.xer & !127 | i;
        if op & 1 != 0 {
            self.cr = self.cr & 0x0fff_ffff | ((found as u32) << 1 | self.xer >> 31) << 28;
        }
        Ok(())
    }

    // ---- special registers --------------------------------------------------------------

    fn get_spr(&mut self, op: u32, b: &mut impl PpcBus) -> Run<u32> {
        let n = ra(op) | rb(op) << 5;
        let p601 = self.is_601();
        if matches!(n, 4..=6 | 20..=22 | 268 | 269) {
            self.tell_time(b);
        }
        Ok(match n {
            1 => self.xer,
            8 => self.lr,
            9 => self.ctr,
            spr::MQ if p601 => self.sprs[spr::MQ],
            4 if p601 => (self.time_value(b) / 1_000_000_000) as u32,
            5 if p601 => (self.time_value(b) % 1_000_000_000) as u32 & !127,
            6 if p601 => self.dec_value(b) & !127,
            268 if !p601 => self.time_value(b) as u32,
            269 if !p601 => (self.time_value(b) >> 32) as u32,
            _ if n & 16 == 0 => return Err(self.illegal()),
            _ => {
                self.supervisor()?;
                match n {
                    22 if p601 => self.dec_value(b) & !127,
                    22 => self.dec_value(b),
                    20 if p601 => (self.time_value(b) / 1_000_000_000) as u32,
                    21 if p601 => (self.time_value(b) % 1_000_000_000) as u32 & !127,
                    _ => self.sprs[n],
                }
            }
        })
    }
    fn put_spr(&mut self, op: u32, b: &mut impl PpcBus) -> Run<()> {
        let (n, v) = (ra(op) | rb(op) << 5, self.gpr[rd(op)]);
        let p601 = self.is_601();
        if matches!(n, 20..=22 | 284 | 285) {
            self.tell_time(b);
        }
        match n {
            1 => self.xer = v & if p601 { 0xe000_ff7f } else { 0xe000_007f },
            8 | 9 => {
                *(if n == 8 { &mut self.lr } else { &mut self.ctr }) = v;
                self.link_ready = self.clock + 2;
            }
            spr::MQ if p601 => self.sprs[spr::MQ] = v,
            _ if n & 16 == 0 => return Err(self.illegal()),
            _ => {
                self.supervisor()?;
                const BILLION: u64 = 1_000_000_000;
                match n {
                    22 => self.set_dec(v, b),
                    20 if p601 => self.set_time(self.time_value(b) % BILLION + v as u64 * BILLION, b),
                    21 if p601 => {
                        let t = self.time_value(b) / BILLION * BILLION + (v & 0x3fff_ff80) as u64;
                        self.set_time(t, b);
                    }
                    284 => self.set_time(self.time_value(b) & !0xffff_ffff | v as u64, b),
                    285 => self.set_time(self.time_value(b) & 0xffff_ffff | (v as u64) << 32, b),
                    spr::PVR => {}
                    spr::SDR1 | 528..=543 => {
                        if self.sprs[n] != v {
                            self.sprs[n] = v;
                            self.forget_pages();
                        }
                    }
                    _ => self.sprs[n] = v,
                }
            }
        }
        Ok(())
    }
    /// An interrupt that waited can come now; `step` looks.
    fn move_to_msr(&mut self, v: u32) {
        self.set_msr(v);
        self.clock += 10;
    }

    // ---- floating point ------------------------------------------------------------------

    pub(super) fn status_changed(&mut self) {
        use float::*;
        let all = XX | RN | NI | XE | ZE | UE | OE | VE;
        self.plain_floats = self.fpscr & all == XX;
    }
    /// The FPSCR with everything in its place.
    pub(super) fn status(&mut self) -> u32 {
        if let Some((op, single, [a, b, c])) = self.last.take() {
            let (_, flags) = exact(op, single, a, b, c, self.fpscr);
            self.fpscr = self.fpscr & !(float::FI | float::FR) | flags & (float::FI | float::FR);
        }
        self.fpscr
    }
    /// Set sticky bits and what follows from them. True if the program wants to
    /// be stopped for it.
    fn raise(&mut self, flags: u32) -> bool {
        use float::*;
        let sticky = flags & STICKY;
        if sticky & !self.fpscr != 0 {
            self.fpscr |= FX;
        }
        self.fpscr |= sticky;
        self.sum_up();
        // Enable bits are 22 below their exceptions.
        let invalid = if sticky & ALL_VX != 0 { VE } else { 0 };
        let found = invalid | sticky >> 22 & (OE | UE | ZE | XE);
        found & self.fpscr & 0xf8 != 0
    }
    pub(super) fn sum_up(&mut self) {
        use float::*;
        let vx = if self.fpscr & ALL_VX != 0 { VX } else { 0 };
        let fex = (self.fpscr | vx) >> 22 & self.fpscr & 0xf8 != 0;
        self.fpscr = self.fpscr & !(VX | FEX) | vx | if fex { FEX } else { 0 };
        self.status_changed();
    }
    fn float_trap(&mut self, stop: bool) -> Run<()> {
        if stop && self.msr & (msr::FE0 | msr::FE1) != 0 {
            return Err(self.program(why::FLOAT));
        }
        Ok(())
    }
    #[inline(always)]
    fn set_cr1(&mut self, op: u32) {
        if op & 1 != 0 {
            self.cr = self.cr & 0xf0ff_ffff | self.fpscr >> 4 & 0x0f00_0000;
            self.cr_ready = self.clock + 3;
        }
    }
    /// When an operation can begin, and when others can use its result.
    #[inline(always)]
    fn float_time(&mut self, d: usize, uses: [usize; 3], each: u64, until: u64) {
        let r = &self.float_ready;
        let start = self.clock.max(self.float_free).max(r[uses[0]]).max(r[uses[1]]).max(r[uses[2]]);
        self.float_free = start + each;
        self.float_ready[d] = start + until;
        // One can wait in the unit while others go on.
        self.clock = self.clock.max(start.saturating_sub(1));
    }
    #[inline(always)]
    fn arithmetic(&mut self, op: u32, kind: Op, single: bool) -> Run<()> {
        let (d, a, b, c) = (rd(op), ra(op), rb(op), field(op, 6));
        let (each, until) = match kind {
            Op::Div if single => (17, 17),
            Op::Div => (31, 31),
            Op::Add | Op::Sub | Op::Round => (1, 4),
            _ if single => (1, 4),
            _ => (2, 5),
        };
        let used = match kind {
            Op::Mul => [a, c, c],
            Op::Add | Op::Sub | Op::Div => [a, b, b],
            Op::Round => [b, b, b],
            _ => [a, b, c],
        };
        self.float_time(d, used, each, until);
        let v = [self.fpr[a], self.fpr[b], self.fpr[c]];
        if self.plain_floats {
            if let Some(r) = quick(kind, single, v[0], v[1], v[2]) {
                self.fpr[d] = r;
                self.fpscr = self.fpscr & !float::FPRF | float::class(r, single);
                self.last = Some((kind, single, v));
                self.set_cr1(op);
                return Ok(());
            }
        }
        self.arithmetic_exactly(op, kind, single, v)
    }
    #[inline(never)]
    fn arithmetic_exactly(&mut self, op: u32, kind: Op, single: bool, [a, b, c]: [u64; 3]) -> Run<()> {
        let (r, flags) = exact(kind, single, a, b, c, self.fpscr);
        self.float_result(op, r, flags, single)
    }
    fn float_result(&mut self, op: u32, r: Option<u64>, flags: u32, single: bool) -> Run<()> {
        use float::*;
        self.last = None;
        let stop = self.raise(flags);
        self.fpscr = self.fpscr & !(FI | FR) | flags & (FI | FR);
        if let Some(r) = r {
            self.fpr[rd(op)] = r;
            self.fpscr = self.fpscr & !FPRF | class(r, single);
        }
        self.set_cr1(op);
        self.float_trap(stop)
    }
    fn compare_floats(&mut self, op: u32, ordered: bool) -> Run<()> {
        use float::*;
        self.status();
        let (a, b) = (self.fpr[ra(op)], self.fpr[rb(op)]);
        self.float_time(rd(op), [ra(op), rb(op), rb(op)], 1, 0);
        let (x, y) = (f64::from_bits(a), f64::from_bits(b));
        let c = match x.partial_cmp(&y) {
            None => 1,
            Some(o) if o.is_lt() => 8,
            Some(o) if o.is_gt() => 4,
            _ => 2,
        };
        self.fpscr = self.fpscr & !0xf000 | c << 12;
        let mut flags = 0;
        if c == 1 {
            if is_snan(a) || is_snan(b) {
                flags = VXSNAN | if ordered && self.fpscr & VE == 0 { VXVC } else { 0 };
            } else if ordered {
                flags = VXVC;
            }
        }
        let stop = self.raise(flags);
        self.set_cr(op, c);
        self.cr_ready = self.float_free + 3;
        self.float_trap(stop)
    }
    fn set_status(&mut self, v: u32, mask: u32) -> Run<()> {
        let mask = mask & !float::SUMMARY;
        self.status();
        self.fpscr = self.fpscr & !mask | v & mask;
        self.sum_up();
        self.float_trap(self.fpscr & float::FEX != 0)
    }

    // ---- everything ----------------------------------------------------------------------

    #[inline(always)]
    pub(super) fn run<B: PpcBus>(&mut self, b: &mut B, op: u32) -> Run<()> {
        if self.loaded.1 > self.clock {
            self.need(ra(op) as u32);
            if op >> 26 == 31 {
                self.need(rb(op) as u32);
            }
        }
        match op >> 26 {
            3 => {
                self.clock += 1;
                self.trap(op, self.gpr[ra(op)], imm(op))?;
            }
            7 => {
                self.clock += multiply_time(imm(op));
                self.gpr[rd(op)] = self.gpr[ra(op)].wrapping_mul(imm(op));
            }
            8 => {
                self.clock += 1;
                let (v, carry) = (!self.gpr[ra(op)] as u64 + imm(op) as u64 + 1, xer::CA);
                self.xer = self.xer & !carry | if v >> 32 != 0 { carry } else { 0 };
                self.gpr[rd(op)] = v as u32;
            }
            9 if self.is_601() => {
                self.clock += 1;
                let (a, v) = (self.gpr[ra(op)] as i32, imm(op) as i32);
                self.gpr[rd(op)] = if a > v { 0 } else { v.wrapping_sub(a) as u32 };
            }
            10 => {
                self.clock += 1;
                let (a, v) = (self.gpr[ra(op)], op & 0xffff);
                self.compare(op, a < v, a > v);
            }
            11 => {
                self.clock += 1;
                let (a, v) = (self.gpr[ra(op)] as i32, imm(op) as i32);
                self.compare(op, a < v, a > v);
            }
            12 | 13 => {
                self.clock += 1;
                let (v, carry) = self.gpr[ra(op)].overflowing_add(imm(op));
                self.carry(carry);
                self.gpr[rd(op)] = v;
                if op >> 26 == 13 {
                    self.set_cr0(v);
                }
            }
            14 => {
                self.clock += 1;
                self.gpr[rd(op)] = self.base(op).wrapping_add(imm(op));
            }
            15 => {
                self.clock += 1;
                self.gpr[rd(op)] = self.base(op).wrapping_add(op << 16);
            }
            16 => {
                let go = self.condition(op, true);
                if op & 1 != 0 {
                    self.lr = self.next;
                }
                if go {
                    let to = (op & 0xfffc) as i16 as u32;
                    self.jump(if op & 2 != 0 { to } else { self.pc.wrapping_add(to) });
                }
            }
            17 => {
                if op & 2 == 0 {
                    return Err(self.illegal());
                }
                return Err(self.exception(0xc00, self.next, 0));
            }
            18 => {
                if op & 1 != 0 {
                    self.lr = self.next;
                }
                let to = (op << 6) as i32 >> 6 & !3;
                self.jump(if op & 2 != 0 { to as u32 } else { self.pc.wrapping_add(to as u32) });
            }
            19 => return self.run_19(op),
            20 => {
                self.clock += 1;
                self.need(rd(op) as u32);
                let m = mask(op >> 6 & 31, op >> 1 & 31);
                let v = self.gpr[rd(op)].rotate_left(op >> 11 & 31) & m | self.gpr[ra(op)] & !m;
                self.finish(op, ra(op), v);
            }
            21 => {
                self.clock += 1;
                self.need(rd(op) as u32);
                let v = self.gpr[rd(op)].rotate_left(op >> 11 & 31) & mask(op >> 6 & 31, op >> 1 & 31);
                self.finish(op, ra(op), v);
            }
            22 if self.is_601() => {
                self.clock += 1;
                let m = mask(op >> 6 & 31, op >> 1 & 31);
                let v = self.gpr[rd(op)].rotate_left(self.gpr[rb(op)] & 31) & m | self.gpr[ra(op)] & !m;
                self.finish(op, ra(op), v);
            }
            23 => {
                self.clock += 1;
                self.need(rd(op) as u32);
                let n = self.gpr[rb(op)] & 31;
                let v = self.gpr[rd(op)].rotate_left(n) & mask(op >> 6 & 31, op >> 1 & 31);
                self.finish(op, ra(op), v);
            }
            24..=29 => {
                self.clock += 1;
                self.need(rd(op) as u32);
                let (s, v) = (self.gpr[rd(op)], op & 0xffff);
                let r = match op >> 26 {
                    24 => s | v,
                    25 => s | v << 16,
                    26 => s ^ v,
                    27 => s ^ v << 16,
                    28 => s & v,
                    _ => s & v << 16,
                };
                self.gpr[ra(op)] = r;
                if op >> 26 >= 28 {
                    self.set_cr0(r);
                }
            }
            31 => return self.run_31(b, op),
            32 => self.load(b, op, self.base(op).wrapping_add(imm(op)), 0)?,
            34 => self.load(b, op, self.base(op).wrapping_add(imm(op)), 1)?,
            40 => self.load(b, op, self.base(op).wrapping_add(imm(op)), 2)?,
            42 => self.load(b, op, self.base(op).wrapping_add(imm(op)), 3)?,
            36 => self.store(b, op, self.base(op).wrapping_add(imm(op)), 0)?,
            38 => self.store(b, op, self.base(op).wrapping_add(imm(op)), 1)?,
            44 => self.store(b, op, self.base(op).wrapping_add(imm(op)), 2)?,
            33 | 35 | 41 | 43 => {
                let a = self.base(op).wrapping_add(imm(op));
                self.load(b, op, a, [0, 1, 2, 3][(op >> 26 >> 1 & 1 | op >> 26 >> 2 & 2) as usize])?;
                if ra(op) != rd(op) {
                    self.update(op, a);
                }
            }
            37 | 39 | 45 => {
                let a = self.base(op).wrapping_add(imm(op));
                self.store(b, op, a, [0, 1, 2][(op >> 26 >> 1 & 1 | op >> 26 >> 2 & 2) as usize])?;
                self.update(op, a);
            }
            46 => {
                let a = self.base(op).wrapping_add(imm(op));
                let mut words = self.gpr;
                for (i, w) in words[rd(op)..].iter_mut().enumerate() {
                    *w = u32::from_be_bytes(self.read(b, a.wrapping_add(4 * i as u32))?);
                }
                self.clock += 32 - rd(op) as u64;
                if ra(op) != 0 {
                    words[ra(op)] = self.gpr[ra(op)];
                }
                self.gpr = words;
            }
            47 => {
                let a = self.base(op).wrapping_add(imm(op));
                for r in rd(op)..32 {
                    self.write(b, a.wrapping_add(4 * (r - rd(op)) as u32), self.gpr[r].to_be_bytes())?;
                }
                self.clock += 32 - rd(op) as u64;
            }
            48..=51 => {
                let a = self.base(op).wrapping_add(imm(op));
                self.load_float(b, op, a, op >> 26 & 2 != 0)?;
                if op >> 26 & 1 != 0 {
                    self.update(op, a);
                }
            }
            52..=55 => {
                let a = self.base(op).wrapping_add(imm(op));
                self.store_float(b, op, a, op >> 26 & 2 != 0)?;
                if op >> 26 & 1 != 0 {
                    self.update(op, a);
                }
            }
            59 => {
                self.floats()?;
                let kind = match op >> 1 & 31 {
                    18 => Op::Div,
                    20 => Op::Sub,
                    21 => Op::Add,
                    24 if !self.is_601() => {
                        self.float_time(rd(op), [rb(op); 3], 10, 10);
                        let (r, flags) = float::reciprocal(self.fpr[rb(op)], self.fpscr);
                        return self.float_result(op, r, flags, true);
                    }
                    25 => Op::Mul,
                    28 => Op::Msub,
                    29 => Op::Madd,
                    30 => Op::Nmsub,
                    31 => Op::Nmadd,
                    _ => return Err(self.illegal()),
                };
                return self.arithmetic(op, kind, true);
            }
            63 => return self.run_63(op),
            _ => return Err(self.illegal()),
        }
        Ok(())
    }

    fn trap(&mut self, op: u32, x: u32, y: u32) -> Run<()> {
        let (a, b) = (x as i32, y as i32);
        let to = op >> 21;
        let hit = to & 16 != 0 && a < b
            || to & 8 != 0 && a > b
            || to & 4 != 0 && a == b
            || to & 2 != 0 && x < y
            || to & 1 != 0 && x > y;
        if hit {
            return Err(self.program(why::TRAP));
        }
        Ok(())
    }

    #[inline(always)]
    fn run_19(&mut self, op: u32) -> Run<()> {
        if op == 0x4e80_0020 {
            // blr
            self.clock = self.clock.max(self.link_ready);
            self.jump(self.lr);
            return Ok(());
        }
        self.run_other_19(op)
    }
    #[inline(never)]
    fn run_other_19(&mut self, op: u32) -> Run<()> {
        let bit = |cr: u32, n: u32| cr << (n & 31) >> 31;
        let (x, y) = (bit(self.cr, op >> 16), bit(self.cr, op >> 11));
        let v = match op >> 1 & 0x3ff {
            0 => {
                self.clock += 1;
                let c = self.cr >> (28 - (op >> 18 & 7) * 4) & 15;
                self.set_cr(op, c);
                return Ok(());
            }
            16 | 528 => {
                self.clock = self.clock.max(self.link_ready);
                let count = op >> 1 & 0x3ff == 528;
                // The 601 counts even here.
                let to = if count { self.ctr } else { self.lr };
                let go = if count && !self.is_601() {
                    self.condition(op | 4 << 21, false)
                } else {
                    self.condition(op, true)
                };
                if op & 1 != 0 {
                    self.lr = self.next;
                }
                if go {
                    self.jump(to);
                }
                return Ok(());
            }
            50 => {
                self.supervisor()?;
                self.next = self.sprs[spr::SRR0] & !3;
                let v = self.sprs[spr::SRR1];
                self.set_msr(self.msr & !0xffff | v & 0xffff);
                self.clock += 12;
                return Ok(());
            }
            150 => {
                // What was fetched already is fetched again.
                self.line = u32::MAX;
                self.clock += 6;
                return Ok(());
            }
            33 => !(x | y),
            129 => x & !y,
            193 => x ^ y,
            225 => !(x & y),
            257 => x & y,
            289 => !(x ^ y),
            417 => x | !y,
            449 => x | y,
            _ => return Err(self.illegal()),
        };
        self.clock += 1;
        let at = 31 - (op >> 21 & 31);
        self.cr = self.cr & !(1 << at) | (v & 1) << at;
        self.cr_ready = self.clock + 1;
        Ok(())
    }

    #[inline(always)]
    fn run_31<B: PpcBus>(&mut self, b: &mut B, op: u32) -> Run<()> {
        let (x, y) = (self.gpr[ra(op)], self.gpr[rb(op)]);
        let s = self.gpr[rd(op)];
        let place = || if ra(op) == 0 { y } else { x.wrapping_add(y) };
        let code = op >> 1 & 0x3ff;
        match code {
            // Arithmetic, with the bit for overflow.
            266 | 778 => {
                self.clock += 1;
                self.add(op, x, y, 0, false);
            }
            10 | 522 => {
                self.clock += 1;
                self.add(op, x, y, 0, true);
            }
            138 | 650 => {
                self.clock += 1;
                self.add(op, x, y, self.xer >> 29 & 1, true);
            }
            234 | 746 => {
                self.clock += 1;
                self.add(op, x, u32::MAX, self.xer >> 29 & 1, true);
            }
            202 | 714 => {
                self.clock += 1;
                self.add(op, x, 0, self.xer >> 29 & 1, true);
            }
            40 | 552 => {
                self.clock += 1;
                self.add(op, !x, y, 1, false);
            }
            8 | 520 => {
                self.clock += 1;
                self.add(op, !x, y, 1, true);
            }
            136 | 648 => {
                self.clock += 1;
                self.add(op, !x, y, self.xer >> 29 & 1, true);
            }
            232 | 744 => {
                self.clock += 1;
                self.add(op, !x, u32::MAX, self.xer >> 29 & 1, true);
            }
            200 | 712 => {
                self.clock += 1;
                self.add(op, !x, 0, self.xer >> 29 & 1, true);
            }
            104 | 616 => {
                self.clock += 1;
                self.add(op, !x, 0, 1, false);
            }
            235 | 747 => {
                self.clock += multiply_time(y);
                let v = x as i32 as i64 * y as i32 as i64;
                self.overflow(op, v != v as i32 as i64);
                self.finish(op, rd(op), v as u32);
            }
            75 => {
                self.clock += multiply_time(y);
                self.finish(op, rd(op), (x as i32 as i64 * y as i32 as i64 >> 32) as u32);
            }
            11 => {
                self.clock += multiply_time(y) + (y >> 31) as u64;
                self.finish(op, rd(op), (x as u64 * y as u64 >> 32) as u32);
            }
            459 | 971 => {
                self.clock += 36;
                let none = if self.is_601() { u32::MAX } else { 0 };
                self.overflow(op, y == 0);
                self.finish(op, rd(op), x.checked_div(y).unwrap_or(none));
            }
            491 | 1003 => {
                self.clock += 36;
                let v = (x as i32).checked_div(y as i32);
                self.overflow(op, v.is_none());
                // What the chips leave after an impossible division.
                let none = match (self.is_601(), y) {
                    (false, _) => 0,
                    (_, 0) if (x as i32) < 0 => 1,
                    (_, 0) => u32::MAX,
                    _ => x,
                };
                self.finish(op, rd(op), v.map_or(none, |v| v as u32));
            }
            0 => {
                self.clock += 1;
                self.compare(op, (x as i32) < y as i32, x as i32 > y as i32);
            }
            32 => {
                self.clock += 1;
                self.compare(op, x < y, x > y);
            }
            4 => {
                self.clock += 1;
                self.trap(op, x, y)?;
            }
            // Logic.
            28 | 60 | 124 | 284 | 316 | 412 | 444 | 476 => {
                self.need(rd(op) as u32);
                self.clock += 1;
                let s = self.gpr[rd(op)];
                let v = match code {
                    28 => s & y,
                    60 => s & !y,
                    124 => !(s | y),
                    284 => !(s ^ y),
                    316 => s ^ y,
                    412 => s | !y,
                    444 => s | y,
                    _ => !(s & y),
                };
                self.finish(op, ra(op), v);
            }
            26 | 922 | 954 | 24 | 536 | 792 | 824 => {
                self.need(rd(op) as u32);
                self.clock += 1;
                let long = y & 32 != 0;
                let v = match code {
                    26 => s.leading_zeros(),
                    922 => s as i16 as u32,
                    954 => s as i8 as u32,
                    24 => {
                        if long {
                            0
                        } else {
                            s << (y & 31)
                        }
                    }
                    536 => {
                        if long {
                            0
                        } else {
                            s >> (y & 31)
                        }
                    }
                    _ => {
                        let n = if code == 824 {
                            rb(op) as u32
                        } else if long {
                            31
                        } else {
                            y & 31
                        };
                        let v = (s as i32 >> n) as u32;
                        let lost = if code == 792 && long { s } else { s & !(u32::MAX << n) };
                        self.carry((s as i32) < 0 && lost != 0);
                        v
                    }
                };
                self.finish(op, ra(op), v);
            }
            // Memory.
            23 => self.load(b, op, place(), 0)?,
            87 => self.load(b, op, place(), 1)?,
            279 => self.load(b, op, place(), 2)?,
            343 => self.load(b, op, place(), 3)?,
            55 | 119 | 311 | 375 => {
                let kind = [55, 119, 311, 375].iter().position(|&c| c == code).unwrap();
                self.load(b, op, place(), kind as u32)?;
                if ra(op) != rd(op) {
                    self.update(op, place());
                }
            }
            151 => self.store(b, op, place(), 0)?,
            215 => self.store(b, op, place(), 1)?,
            407 => self.store(b, op, place(), 2)?,
            183 | 247 | 439 => {
                let kind = [183, 247, 439].iter().position(|&c| c == code).unwrap();
                self.store(b, op, place(), kind as u32)?;
                self.update(op, place());
            }
            534 => {
                self.load(b, op, place(), 0)?;
                self.gpr[rd(op)] = self.gpr[rd(op)].swap_bytes();
            }
            790 => {
                self.load(b, op, place(), 2)?;
                self.gpr[rd(op)] = (self.gpr[rd(op)] as u16).swap_bytes() as u32;
            }
            662 => {
                self.clock += 1;
                self.write(b, place(), s.to_le_bytes())?;
            }
            918 => {
                self.clock += 1;
                self.write(b, place(), (s as u16).to_le_bytes())?;
            }
            535 | 567 | 599 | 631 => {
                self.load_float(b, op, place(), code >= 599)?;
                if code & 32 != 0 {
                    self.update(op, place());
                }
            }
            663 | 695 | 727 | 759 => {
                self.store_float(b, op, place(), code >= 727)?;
                if code & 32 != 0 {
                    self.update(op, place());
                }
            }
            983 if !self.is_601() => {
                self.floats()?;
                self.clock += 1;
                self.write(b, place(), (self.fpr[rd(op)] as u32).to_be_bytes())?;
            }
            // The link and count registers.
            467 if op & 0x1e_f800 == 8 << 16 => {
                self.need(rd(op) as u32);
                self.clock += 1;
                *(if op & 1 << 16 == 0 { &mut self.lr } else { &mut self.ctr }) = s;
                self.link_ready = self.clock + 2;
            }
            144 => {
                self.need(rd(op) as u32);
                self.clock += 1;
                let m = spread(op >> 12 & 0xff);
                self.cr = self.cr & !m | s & m;
                self.cr_ready = self.clock + 1;
            }
            _ => return self.run_rare_31(b, op, code, place()),
        }
        Ok(())
    }

    #[inline(never)]
    fn run_rare_31<B: PpcBus>(&mut self, b: &mut B, op: u32, code: u32, a: u32) -> Run<()> {
        let (x, y, s) = (self.gpr[ra(op)], self.gpr[rb(op)], self.gpr[rd(op)]);
        self.clock += 1;
        match code {
            20 => {
                if a & 3 != 0 {
                    return Err(self.misaligned(op, a));
                }
                self.load(b, op, a, 0)?;
                self.reserved = true;
            }
            150 if op & 1 != 0 => {
                if a & 3 != 0 {
                    return Err(self.misaligned(op, a));
                }
                let had = self.reserved;
                if had {
                    self.write(b, a, s.to_be_bytes())?;
                }
                self.reserved = false;
                self.cr = self.cr & 0x0fff_ffff | ((had as u32) << 1 | self.xer >> 31) << 28;
            }
            533 | 597 => {
                let n = if code == 533 { self.xer & 127 } else { (rb(op) as u32 + 31) % 32 + 1 };
                let a = if code == 533 { a } else { self.base(op) };
                self.load_bytes(b, op, a, n)?;
            }
            661 | 725 => {
                let n = if code == 661 { self.xer & 127 } else { (rb(op) as u32 + 31) % 32 + 1 };
                let a = if code == 661 { a } else { self.base(op) };
                self.store_bytes(b, op, a, n)?;
            }
            // The cache. What it holds is always in memory too.
            54 | 86 => {
                self.probe(b, a, false)?;
            }
            470 => {
                self.supervisor()?;
                self.probe(b, a, true)?;
            }
            246 | 278 | 598 | 854 => self.clock += 1,
            982 => {
                self.line = u32::MAX;
                self.clock += 1;
            }
            1014 => {
                let a = a & !31;
                match self.probe(b, a, true)? {
                    Some((_, false)) => self.write(b, a, [0u8; 32])?,
                    _ => return Err(self.misaligned(op, a)),
                }
            }
            // Special registers.
            19 => self.gpr[rd(op)] = self.cr,
            512 => {
                let c = self.xer >> 28;
                self.xer &= 0x0fff_ffff;
                self.set_cr(op, c);
            }
            339 => self.gpr[rd(op)] = self.get_spr(op, b)?,
            371 if !self.is_601() => {
                self.tell_time(b);
                let t = self.time_value(b);
                self.gpr[rd(op)] = if rb(op) << 5 | ra(op) == 269 { (t >> 32) as u32 } else { t as u32 };
            }
            467 => self.put_spr(op, b)?,
            83 => {
                self.supervisor()?;
                self.gpr[rd(op)] = self.msr;
            }
            146 => {
                self.supervisor()?;
                self.move_to_msr(s);
            }
            595 | 659 => {
                self.supervisor()?;
                self.gpr[rd(op)] = self.sr[if code == 595 { ra(op) & 15 } else { (y >> 28) as usize }];
            }
            210 | 242 => {
                self.supervisor()?;
                let n = if code == 210 { ra(op) & 15 } else { (y >> 28) as usize };
                if self.sr[n] != s {
                    self.sr[n] = s;
                    self.forget_pages();
                }
            }
            306 => {
                self.supervisor()?;
                self.forget_page(y);
            }
            370 if !self.is_601() => {
                self.supervisor()?;
                self.forget_pages();
            }
            566 if !self.is_601() => self.supervisor()?,
            _ if self.is_601() => return self.run_power(b, op, code, x, y, s, a),
            _ => return Err(self.illegal()),
        }
        Ok(())
    }

    /// Instructions of the older POWER processors, which only the 601 has.
    fn run_power<B: PpcBus>(&mut self, b: &mut B, op: u32, code: u32, x: u32, y: u32, s: u32, a: u32) -> Run<()> {
        let n = y & 31;
        let far = y & 32 != 0;
        let mq = self.sprs[spr::MQ];
        let fixed = rb(op) as u32;
        let low = |n: u32| u32::MAX >> n; // ones after a shift right
        let high = |n: u32| u32::MAX << n;
        let mut to_mq = None;
        let v = match code {
            360 | 872 => {
                self.overflow(op, x == 1 << 31);
                self.finish(op, rd(op), (x as i32).wrapping_abs() as u32);
                return Ok(());
            }
            488 | 1000 => {
                self.overflow(op, false);
                self.finish(op, rd(op), (x as i32).wrapping_abs().wrapping_neg() as u32);
                return Ok(());
            }
            264 | 776 => {
                let v = if x as i32 > y as i32 { 0 } else { y.wrapping_sub(x) };
                self.overflow(op, (v as i32) < 0);
                self.finish(op, rd(op), v);
                return Ok(());
            }
            531 => {
                self.gpr[rd(op)] = match ra(op) {
                    12..=15 => 64,
                    _ => 0,
                };
                return Ok(());
            }
            107 | 619 => {
                self.clock += multiply_time(y);
                let v = x as i32 as i64 * y as i32 as i64;
                self.sprs[spr::MQ] = v as u32;
                self.overflow(op, v != v as i32 as i64);
                self.gpr[rd(op)] = (v >> 32) as u32;
                if op & 1 != 0 {
                    self.set_cr0(v as u32);
                }
                return Ok(());
            }
            331 | 843 | 363 | 875 => {
                self.clock += 35;
                let long = matches!(code, 331 | 843);
                let over = if long { (x as i64) << 32 | mq as i64 } else { x as i32 as i64 };
                let by = y as i32 as i64;
                let (v, rest, bad) = match over.checked_div(by) {
                    Some(v) => (v as u32, (over % by) as u32, v != v as i32 as i64),
                    None if long => (1 << 31, 0, true),
                    None => (u32::MAX, x, true),
                };
                self.overflow(op, bad);
                self.sprs[spr::MQ] = rest;
                self.gpr[rd(op)] = v;
                if op & 1 != 0 {
                    self.set_cr0(rest);
                }
                return Ok(());
            }
            277 => return self.load_until(b, op, a),
            29 => match (s & 31, n) {
                (from, to) if from == to + 1 => u32::MAX,
                (from, to) => mask(from, to),
            },
            541 => x & !y | s & y,
            537 => x & !(1 << 31 >> n) | (s & 1 << 31) >> n,
            // Shifts left. MQ takes or gives what goes over the end.
            153 => {
                to_mq = Some(s.rotate_left(n));
                s << n
            }
            217 => {
                to_mq = Some(s.rotate_left(n));
                s << n | mq & !high(n)
            }
            184 => {
                to_mq = Some(s.rotate_left(fixed));
                s << fixed
            }
            248 => {
                to_mq = Some(s.rotate_left(fixed));
                s << fixed | mq & !high(fixed)
            }
            152 => {
                to_mq = Some(s.rotate_left(n));
                if far {
                    0
                } else {
                    s << n
                }
            }
            216 => {
                if far {
                    mq & high(n)
                } else {
                    s << n | mq & !high(n)
                }
            }
            // Shifts right.
            665 => {
                to_mq = Some(s.rotate_right(n));
                s >> n
            }
            729 => {
                to_mq = Some(s.rotate_right(n));
                s >> n | mq & !low(n)
            }
            696 => {
                to_mq = Some(s.rotate_right(fixed));
                s >> fixed
            }
            760 => {
                to_mq = Some(s.rotate_right(fixed));
                s >> fixed | mq & !low(fixed)
            }
            664 => {
                to_mq = Some(s.rotate_right(n));
                if far {
                    0
                } else {
                    s >> n
                }
            }
            728 => {
                if far {
                    mq & low(n)
                } else {
                    s >> n | mq & !low(n)
                }
            }
            921 | 920 | 952 => {
                let n = if code == 952 { fixed } else { n };
                to_mq = Some(s.rotate_right(n));
                let n = if code == 920 && far { 31 } else { n };
                let lost = if code == 920 && far { s } else { s & !high(n) };
                self.carry((s as i32) < 0 && lost != 0);
                (s as i32 >> n) as u32
            }
            _ => return Err(self.illegal()),
        };
        if let Some(q) = to_mq {
            self.sprs[spr::MQ] = q;
        }
        self.finish(op, ra(op), v);
        Ok(())
    }

    fn run_63(&mut self, op: u32) -> Run<()> {
        self.floats()?;
        let (d, v) = (rd(op), self.fpr[rb(op)]);
        let kind = match op >> 1 & 31 {
            18 => Op::Div,
            20 => Op::Sub,
            21 => Op::Add,
            25 => Op::Mul,
            28 => Op::Msub,
            29 => Op::Madd,
            30 => Op::Nmsub,
            31 => Op::Nmadd,
            23 if !self.is_601() => {
                let (a, c) = (self.fpr[ra(op)], self.fpr[field(op, 6)]);
                self.float_time(d, [ra(op), rb(op), field(op, 6)], 1, 4);
                self.fpr[d] = if f64::from_bits(a) >= 0.0 { c } else { v };
                self.set_cr1(op);
                return Ok(());
            }
            26 if !self.is_601() => {
                self.float_time(d, [rb(op); 3], 1, 4);
                let (r, flags) = float::reciprocal_root(v, self.fpscr);
                return self.float_result(op, r, flags, false);
            }
            _ => {
                let code = op >> 1 & 0x3ff;
                if !matches!(code, 0 | 32 | 12) {
                    self.float_time(d, [rb(op); 3], 1, 4);
                }
                match code {
                    0 | 32 => return self.compare_floats(op, code == 32),
                    12 => return self.arithmetic(op, Op::Round, true),
                    14 | 15 => {
                        let (r, flags) = float::to_integer(v, self.fpscr, code == 15);
                        let class = self.fpscr & float::FPRF;
                        let r = self.float_result(op, r, flags, false);
                        self.fpscr = self.fpscr & !float::FPRF | class;
                        return r;
                    }
                    40 => self.fpr[d] = v ^ 1 << 63,
                    72 => self.fpr[d] = v,
                    136 => self.fpr[d] = v | 1 << 63,
                    264 => self.fpr[d] = v & !(1 << 63),
                    583 => {
                        let high = if self.is_601() { 0xffff_ffff_0000_0000 } else { 0xfff8_0000_0000_0000 };
                        self.fpr[d] = high | self.status() as u64;
                    }
                    711 => {
                        let m = (0..8).filter(|i| op >> (17 + i) & 1 != 0).fold(0, |m, i| m | 15 << (4 * i));
                        let r = self.set_status(v as u32, m);
                        self.set_cr1(op);
                        return r;
                    }
                    134 => {
                        let shift = 28 - (op >> 23 & 7) * 4;
                        let r = self.set_status((op >> 12 & 15) << shift, 15 << shift);
                        self.set_cr1(op);
                        return r;
                    }
                    38 | 70 => {
                        let bit = 1u32 << (31 - d);
                        self.status();
                        let on = if code == 38 { bit } else { 0 };
                        let fx = if on & float::STICKY & !self.fpscr != 0 { float::FX } else { 0 };
                        let r = self.set_status(on | fx, bit | fx);
                        self.set_cr1(op);
                        return r;
                    }
                    64 => {
                        let shift = 28 - (op >> 18 & 7) * 4;
                        let c = self.status() >> shift & 15;
                        self.fpscr &= !(15 << shift & (float::STICKY | float::FX));
                        self.sum_up();
                        self.set_cr(op, c);
                        return Ok(());
                    }
                    _ => return Err(self.illegal()),
                }
                self.set_cr1(op);
                return Ok(());
            }
        };
        self.arithmetic(op, kind, false)
    }
}
