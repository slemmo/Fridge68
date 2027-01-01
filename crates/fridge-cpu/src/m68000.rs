//! Motorola 68000, exact to the bus cycle.
//!
//! Each instruction performs its bus accesses and internal delays in the order
//! the real microcode does, including the two-word prefetch queue. Timing
//! notation in comments: `np` = prefetch, `nr`/`nw` = read/write, `n` = 2 idle
//! clocks.

use crate::state;
use crate::{fc, Bus, BusError};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sz {
    B,
    W,
    L,
}
use Sz::*;

impl Sz {
    #[inline(always)]
    fn mask(self) -> u32 {
        match self {
            B => 0xff,
            W => 0xffff,
            L => 0xffff_ffff,
        }
    }
    #[inline(always)]
    fn msb(self) -> u32 {
        match self {
            B => 0x80,
            W => 0x8000,
            L => 0x8000_0000,
        }
    }
    #[inline(always)]
    fn bytes(self) -> u32 {
        match self {
            B => 1,
            W => 2,
            L => 4,
        }
    }
    /// The usual size field in bits 7..6. The caller excludes 3.
    #[inline(always)]
    fn from_bits(op: u16) -> Sz {
        match (op >> 6) & 3 {
            0 => B,
            1 => W,
            _ => L,
        }
    }
}

/// Why an instruction was abandoned part-way.
#[derive(Clone, Copy, Debug)]
enum Stop {
    /// Address or bus error: group 0, long stack frame.
    Fault { addr: u32, fc: u8, write: bool, vector: u8, ret: u32 },
}
impl Stop {
    /// The stacked PC depends on where in the microcode the fault hit.
    #[cold]
    fn at(self, pc: u32) -> Stop {
        let Stop::Fault { addr, fc, write, vector, .. } = self;
        Stop::Fault { addr, fc, write, vector, ret: pc }
    }
}
type R<T> = Result<T, Stop>;

/// An operand location after its address has been worked out.
#[derive(Clone, Copy, Debug)]
enum Ea {
    D(usize),
    A(usize),
    Mem(u32, u8),
    Imm(u32),
}
impl Ea {
    fn is_mem(self) -> bool {
        matches!(self, Ea::Mem(..))
    }
}

#[derive(Clone, Debug, Default)]
pub struct M68000 {
    pub d: [u32; 8],
    /// A7 is the active stack pointer.
    pub a: [u32; 8],
    /// The stack pointer of the mode that is not active.
    other_sp: u32,
    /// Address of the next word to prefetch: instruction address + 4 at an
    /// instruction boundary.
    pub pc: u32,
    /// The PC to stack if reading the current operand faults.
    ea_pc: u32,
    /// Opcode being executed.
    pub ir: u16,
    /// The word after it.
    pub irc: u16,

    c: bool,
    v: bool,
    z: bool,
    n: bool,
    x: bool,
    imask: u8,
    s: bool,
    t: bool,

    stopped: bool,
    halted: bool,
    /// The last instruction ran with T set; trace before the next one.
    trace_pending: bool,
    /// Set while level 7 has been taken and the lines have not dropped.
    nmi_seen: bool,
    /// Instruction count, for diagnostics.
    pub instructions: u64,
}

impl M68000 {
    pub fn new() -> Self {
        Self { s: true, imask: 7, ..Default::default() }
    }

    // ---- state access -------------------------------------------------------

    pub fn sr(&self) -> u16 {
        self.ccr() as u16 | (self.imask as u16) << 8 | (self.s as u16) << 13 | (self.t as u16) << 15
    }
    pub fn ccr(&self) -> u8 {
        self.c as u8 | (self.v as u8) << 1 | (self.z as u8) << 2 | (self.n as u8) << 3 | (self.x as u8) << 4
    }
    pub fn set_ccr(&mut self, v: u8) {
        self.c = v & 1 != 0;
        self.v = v & 2 != 0;
        self.z = v & 4 != 0;
        self.n = v & 8 != 0;
        self.x = v & 16 != 0;
    }
    pub fn set_sr(&mut self, v: u16) {
        self.set_ccr(v as u8);
        self.imask = (v >> 8) as u8 & 7;
        self.t = v & 0x8000 != 0;
        self.set_supervisor(v & 0x2000 != 0);
    }
    fn set_supervisor(&mut self, s: bool) {
        if s != self.s {
            std::mem::swap(&mut self.a[7], &mut self.other_sp);
            self.s = s;
        }
    }
    pub fn usp(&self) -> u32 {
        if self.s {
            self.other_sp
        } else {
            self.a[7]
        }
    }
    pub fn ssp(&self) -> u32 {
        if self.s {
            self.a[7]
        } else {
            self.other_sp
        }
    }
    pub fn set_usp(&mut self, v: u32) {
        if self.s {
            self.other_sp = v
        } else {
            self.a[7] = v
        }
    }
    pub fn set_ssp(&mut self, v: u32) {
        if self.s {
            self.a[7] = v
        } else {
            self.other_sp = v
        }
    }
    /// Address of the instruction about to execute.
    pub fn instruction_address(&self) -> u32 {
        self.pc.wrapping_sub(4)
    }
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }
    pub fn is_halted(&self) -> bool {
        self.halted
    }

    // ---- bus ----------------------------------------------------------------

    #[inline(always)]
    fn fc_data(&self) -> u8 {
        if self.s {
            fc::SUPER_DATA
        } else {
            fc::USER_DATA
        }
    }
    #[inline(always)]
    fn fc_prog(&self) -> u8 {
        if self.s {
            fc::SUPER_PROGRAM
        } else {
            fc::USER_PROGRAM
        }
    }
    #[inline(always)]
    fn rd16<T: Bus>(&mut self, bus: &mut T, addr: u32, f: u8) -> R<u32> {
        if addr & 1 != 0 {
            bus.misaligned(addr & 0xff_ffff, f, false, 0);
            return Err(Stop::Fault { addr, fc: f, write: false, vector: 3, ret: self.pc });
        }
        match bus.read16(addr & 0xff_ffff, f) {
            Ok(v) => Ok(v as u32),
            Err(BusError) => Err(Stop::Fault { addr, fc: f, write: false, vector: 2, ret: self.pc }),
        }
    }
    #[inline(always)]
    fn wr16<T: Bus>(&mut self, bus: &mut T, addr: u32, f: u8, v: u32) -> R<()> {
        if addr & 1 != 0 {
            bus.misaligned(addr & 0xff_ffff, f, true, v as u16);
            return Err(Stop::Fault { addr, fc: f, write: true, vector: 3, ret: self.pc });
        }
        bus.write16(addr & 0xff_ffff, f, v as u16).map_err(|_| Stop::Fault {
            addr,
            fc: f,
            write: true,
            vector: 2,
            ret: self.pc,
        })
    }
    #[inline(always)]
    fn rd8<T: Bus>(&mut self, bus: &mut T, addr: u32, f: u8) -> R<u32> {
        match bus.read8(addr & 0xff_ffff, f) {
            Ok(v) => Ok(v as u32),
            Err(BusError) => Err(Stop::Fault { addr, fc: f, write: false, vector: 2, ret: self.pc }),
        }
    }
    #[inline(always)]
    fn wr8<T: Bus>(&mut self, bus: &mut T, addr: u32, f: u8, v: u32) -> R<()> {
        bus.write8(addr & 0xff_ffff, f, v as u8).map_err(|_| Stop::Fault {
            addr,
            fc: f,
            write: true,
            vector: 2,
            ret: self.pc,
        })
    }
    #[inline(always)]
    fn rd<T: Bus>(&mut self, bus: &mut T, addr: u32, f: u8, sz: Sz) -> R<u32> {
        match sz {
            B => self.rd8(bus, addr, f),
            W => self.rd16(bus, addr, f),
            L => {
                let h = self.rd16(bus, addr, f)?;
                Ok(h << 16 | self.rd16(bus, addr.wrapping_add(2), f)?)
            }
        }
    }
    /// Longs are written high word first.
    #[inline(always)]
    fn wr_up<T: Bus>(&mut self, bus: &mut T, addr: u32, f: u8, sz: Sz, v: u32) -> R<()> {
        match sz {
            B => self.wr8(bus, addr, f, v),
            W => self.wr16(bus, addr, f, v),
            L => {
                self.wr16(bus, addr, f, v >> 16)?;
                self.wr16(bus, addr.wrapping_add(2), f, v)
            }
        }
    }
    /// Longs are written low word first, as read-modify-write instructions do.
    #[inline(always)]
    fn wr_down<T: Bus>(&mut self, bus: &mut T, addr: u32, f: u8, sz: Sz, v: u32) -> R<()> {
        match sz {
            L => {
                self.wr16(bus, addr.wrapping_add(2), f, v)?;
                self.wr16(bus, addr, f, v >> 16)
            }
            _ => self.wr_up(bus, addr, f, sz, v),
        }
    }

    /// Take the next extension word and refill the queue (one `np`).
    #[inline(always)]
    fn ext<T: Bus>(&mut self, bus: &mut T) -> R<u32> {
        let w = self.irc as u32;
        self.irc = self.rd16(bus, self.pc, self.fc_prog())? as u16;
        self.pc = self.pc.wrapping_add(2);
        Ok(w)
    }
    /// The final `np` of an instruction: the queue moves up by one.
    #[inline(always)]
    fn np<T: Bus>(&mut self, bus: &mut T) -> R<()> {
        let next = self.irc;
        self.irc = self.rd16(bus, self.pc, self.fc_prog())? as u16;
        self.pc = self.pc.wrapping_add(2);
        self.ir = next;
        Ok(())
    }
    /// Refill both words from a new address (`np np`).
    #[inline(always)]
    fn jump<T: Bus>(&mut self, bus: &mut T, to: u32) -> R<()> {
        let from = self.pc.wrapping_sub(2);
        self.jump_from(bus, to, from)
    }
    /// `from` is the PC stacked if the target is odd.
    #[inline(always)]
    fn jump_from<T: Bus>(&mut self, bus: &mut T, to: u32, from: u32) -> R<()> {
        self.jump_first(bus, to, from)?;
        self.np(bus)
    }
    #[inline(always)]
    fn jump_first<T: Bus>(&mut self, bus: &mut T, to: u32, from: u32) -> R<()> {
        self.pc = to;
        self.irc = self.rd16(bus, to, self.fc_prog()).map_err(|e| e.at(from))? as u16;
        self.pc = to.wrapping_add(2);
        Ok(())
    }

    /// High word first, as JSR, BSR, PEA and LINK do.
    fn push32<T: Bus>(&mut self, bus: &mut T, v: u32) -> R<()> {
        self.a[7] = self.a[7].wrapping_sub(4);
        self.wr_up(bus, self.a[7], self.fc_data(), L, v)
    }

    // ---- effective addresses --------------------------------------------------

    #[inline(always)]
    fn step_of(reg: usize, sz: Sz) -> u32 {
        if reg == 7 && sz == B {
            2
        } else {
            sz.bytes()
        }
    }
    fn index<T: Bus>(&mut self, bus: &mut T, base: u32) -> R<u32> {
        bus.idle(2);
        let w = self.ext(bus)?;
        Ok(self.index_of(base, w))
    }
    fn index_of(&self, base: u32, w: u32) -> u32 {
        let r = (w >> 12) as usize & 7;
        let v = if w & 0x8000 != 0 { self.a[r] } else { self.d[r] };
        let v = if w & 0x800 != 0 { v } else { v as i16 as u32 };
        base.wrapping_add(v).wrapping_add(w as i8 as u32)
    }

    /// Work out an operand location, doing the address part of the timing.
    #[inline(always)]
    fn ea<T: Bus>(&mut self, bus: &mut T, op: u16, sz: Sz) -> R<Ea> {
        self.ea_mr(bus, (op >> 3) & 7, (op & 7) as usize, sz, true)
    }
    /// `pre_idle`: -(An) costs 2 clocks, except as a MOVE destination.
    #[inline(always)]
    fn ea_mr<T: Bus>(&mut self, bus: &mut T, mode: u16, r: usize, sz: Sz, pre_idle: bool) -> R<Ea> {
        let fd = self.fc_data();
        self.ea_pc = match (mode, r) {
            (4, _) if sz != L => self.pc,
            (7, 0) => self.pc,
            (7, 1) => self.pc.wrapping_add(2),
            _ => self.pc.wrapping_sub(2),
        };
        Ok(match mode {
            0 => Ea::D(r),
            1 => Ea::A(r),
            2 => Ea::Mem(self.a[r], fd),
            3 => {
                let a = self.a[r];
                // A long at an odd address faults before the increment.
                if a & 1 == 0 || sz != L {
                    self.a[r] = a.wrapping_add(Self::step_of(r, sz));
                }
                Ea::Mem(a, fd)
            }
            4 => {
                if pre_idle {
                    bus.idle(2);
                }
                self.a[r] = self.a[r].wrapping_sub(Self::step_of(r, sz));
                Ea::Mem(self.a[r], fd)
            }
            5 => {
                let w = self.ext(bus)?;
                Ea::Mem(self.a[r].wrapping_add(w as i16 as u32), fd)
            }
            6 => Ea::Mem(self.index(bus, self.a[r])?, fd),
            _ => match r {
                0 => Ea::Mem(self.ext(bus)? as i16 as u32, fd),
                1 => {
                    let h = self.ext(bus)?;
                    Ea::Mem(h << 16 | self.ext(bus)?, fd)
                }
                2 => {
                    let base = self.pc.wrapping_sub(2);
                    let w = self.ext(bus)?;
                    Ea::Mem(base.wrapping_add(w as i16 as u32), self.fc_prog())
                }
                3 => {
                    let base = self.pc.wrapping_sub(2);
                    Ea::Mem(self.index(bus, base)?, self.fc_prog())
                }
                _ => {
                    let w = self.ext(bus)?;
                    Ea::Imm(match sz {
                        B => w & 0xff,
                        W => w,
                        L => w << 16 | self.ext(bus)?,
                    })
                }
            },
        })
    }
    #[inline(always)]
    fn load<T: Bus>(&mut self, bus: &mut T, ea: Ea, sz: Sz) -> R<u32> {
        match ea {
            Ea::D(r) => Ok(self.d[r] & sz.mask()),
            Ea::A(r) => Ok(self.a[r] & sz.mask()),
            Ea::Imm(v) => Ok(v),
            Ea::Mem(a, f) => match self.rd(bus, a, f, sz) {
                Err(e) => Err(e.at(self.ea_pc)),
                ok => ok,
            },
        }
    }
    #[inline(always)]
    fn set_d(&mut self, r: usize, sz: Sz, v: u32) {
        let m = sz.mask();
        self.d[r] = self.d[r] & !m | v & m;
    }
    /// Finish a read-modify-write: `np`, then the write.
    #[inline(always)]
    fn finish<T: Bus>(&mut self, bus: &mut T, ea: Ea, sz: Sz, v: u32) -> R<()> {
        self.np(bus)?;
        match ea {
            Ea::D(r) => {
                self.set_d(r, sz, v);
                Ok(())
            }
            Ea::Mem(a, f) => self.wr_down(bus, a, f, sz, v),
            _ => unreachable!(),
        }
    }

    // ---- arithmetic -------------------------------------------------------------

    #[inline(always)]
    fn nz(&mut self, sz: Sz, v: u32) {
        self.n = v & sz.msb() != 0;
        self.z = v & sz.mask() == 0;
    }
    #[inline(always)]
    fn logic(&mut self, sz: Sz, v: u32) -> u32 {
        self.nz(sz, v);
        self.v = false;
        self.c = false;
        v
    }
    #[inline(always)]
    fn add(&mut self, sz: Sz, d: u32, s: u32) -> u32 {
        let r = d.wrapping_add(s) & sz.mask();
        let m = sz.msb();
        self.c = ((s & d) | (!r & (s | d))) & m != 0;
        self.x = self.c;
        self.v = (s ^ r) & (d ^ r) & m != 0;
        self.nz(sz, r);
        r
    }
    #[inline(always)]
    fn cmp(&mut self, sz: Sz, d: u32, s: u32) -> u32 {
        let r = d.wrapping_sub(s) & sz.mask();
        let m = sz.msb();
        self.c = ((s & !d) | (r & (s | !d))) & m != 0;
        self.v = (s ^ d) & (r ^ d) & m != 0;
        self.nz(sz, r);
        r
    }
    #[inline(always)]
    fn sub(&mut self, sz: Sz, d: u32, s: u32) -> u32 {
        let r = self.cmp(sz, d, s);
        self.x = self.c;
        r
    }
    fn addx(&mut self, sz: Sz, d: u32, s: u32) -> u32 {
        let z = self.z;
        let r = d.wrapping_add(s).wrapping_add(self.x as u32) & sz.mask();
        let m = sz.msb();
        self.c = ((s & d) | (!r & (s | d))) & m != 0;
        self.x = self.c;
        self.v = (s ^ r) & (d ^ r) & m != 0;
        self.nz(sz, r);
        self.z &= z;
        r
    }
    fn subx(&mut self, sz: Sz, d: u32, s: u32) -> u32 {
        let z = self.z;
        let r = d.wrapping_sub(s).wrapping_sub(self.x as u32) & sz.mask();
        let m = sz.msb();
        self.c = ((s & !d) | (r & (s | !d))) & m != 0;
        self.x = self.c;
        self.v = (s ^ d) & (r ^ d) & m != 0;
        self.nz(sz, r);
        self.z &= z;
        r
    }
    /// Including the undocumented N and V results of the real chip.
    fn abcd(&mut self, d: u32, s: u32) -> u32 {
        let ss = d + s + self.x as u32;
        let bc = ((d & s) | (!ss & d) | (!ss & s)) & 0x88;
        let dc = ((ss.wrapping_add(0x66) ^ ss) & 0x110) >> 1;
        let corf = (bc | dc) - ((bc | dc) >> 2);
        let r = ss + corf;
        self.c = (bc | (ss & !r)) & 0x80 != 0;
        self.x = self.c;
        self.v = !ss & r & 0x80 != 0;
        self.n = r & 0x80 != 0;
        self.z &= r & 0xff == 0;
        r & 0xff
    }
    fn sbcd(&mut self, d: u32, s: u32) -> u32 {
        let dd = d.wrapping_sub(s).wrapping_sub(self.x as u32);
        let bc = ((!d & s) | (dd & !d) | (dd & s)) & 0x88;
        let r = dd.wrapping_sub(bc - (bc >> 2));
        self.c = (bc | (!dd & r)) & 0x80 != 0;
        self.x = self.c;
        self.v = dd & !r & 0x80 != 0;
        self.n = r & 0x80 != 0;
        self.z &= r & 0xff == 0;
        r & 0xff
    }
    #[inline(always)]
    fn cond(&self, cc: u16) -> bool {
        match cc & 15 {
            0 => true,
            1 => false,
            2 => !self.c && !self.z,
            3 => self.c || self.z,
            4 => !self.c,
            5 => self.c,
            6 => !self.z,
            7 => self.z,
            8 => !self.v,
            9 => self.v,
            10 => !self.n,
            11 => self.n,
            12 => self.n == self.v,
            13 => self.n != self.v,
            14 => !self.z && self.n == self.v,
            _ => self.z || self.n != self.v,
        }
    }
    /// `kind`: 0 = arithmetic, 1 = logical, 2 = rotate through X, 3 = rotate.
    fn shift(&mut self, kind: u16, left: bool, sz: Sz, v: u32, count: u32) -> u32 {
        let (m, msb) = (sz.mask(), sz.msb());
        let mut v = v & m;
        self.v = false;
        self.c = if kind == 2 { self.x } else { false };
        if count == 0 {
            self.nz(sz, v);
            return v;
        }
        let bits = sz.bytes() * 8;
        match (kind, left) {
            (0, true) => {
                let w = (v as u64) << count.min(63);
                self.c = count <= bits && (w >> bits) & 1 != 0;
                self.x = self.c;
                // V: the sign bit changed at any point.
                self.v = if count >= bits {
                    v != 0
                } else {
                    let top = if count + 1 >= 32 { m } else { !(m >> (count + 1)) & m };
                    let t = v & top;
                    t != 0 && t != top
                };
                v = if count >= bits { 0 } else { w as u32 & m };
            }
            (0, false) => {
                let sv = ((v << (32 - bits)) as i32) >> (32 - bits);
                self.c = (sv >> (count - 1).min(31)) & 1 != 0;
                self.x = self.c;
                v = (sv >> count.min(31)) as u32 & m;
            }
            (1, true) => {
                let w = (v as u64) << count.min(63);
                self.c = count <= bits && (w >> bits) & 1 != 0;
                self.x = self.c;
                v = if count >= bits { 0 } else { w as u32 & m };
            }
            (1, false) => {
                self.c = count <= bits && ((v as u64) >> (count - 1)) & 1 != 0;
                self.x = self.c;
                v = if count >= bits { 0 } else { v >> count };
            }
            (2, _) => {
                for _ in 0..count % (bits + 1) {
                    if left {
                        let o = v & msb != 0;
                        v = (v << 1 | self.x as u32) & m;
                        self.x = o;
                    } else {
                        let o = v & 1 != 0;
                        v = v >> 1 | if self.x { msb } else { 0 };
                        self.x = o;
                    }
                }
                self.c = self.x;
            }
            _ => {
                let k = count % bits;
                if left {
                    if k != 0 {
                        v = (v << k | v >> (bits - k)) & m;
                    }
                    self.c = v & 1 != 0;
                } else {
                    if k != 0 {
                        v = (v >> k | v << (bits - k)) & m;
                    }
                    self.c = v & msb != 0;
                }
            }
        }
        self.nz(sz, v);
        v
    }

    // ---- exceptions ---------------------------------------------------------------

    /// Power-on or RESET line: load SSP and PC from the first two vectors.
    pub fn reset<T: Bus>(&mut self, bus: &mut T) {
        self.halted = false;
        self.stopped = false;
        self.t = false;
        self.set_supervisor(true);
        self.imask = 7;
        bus.idle(16);
        let r = (|| -> R<()> {
            let f = fc::SUPER_PROGRAM;
            self.a[7] = self.rd(bus, 0, f, L)?;
            let pc = self.rd(bus, 4, f, L)?;
            self.jump(bus, pc)
        })();
        if r.is_err() {
            self.halted = true;
        }
    }

    /// Group 1 and 2 exceptions: short frame, then the handler (34 clocks with
    /// `idle` = 4). `ret` is the stacked PC.
    fn exception<T: Bus>(&mut self, bus: &mut T, vector: u8, ret: u32, idle: u32) -> R<()> {
        let sr = self.sr();
        self.t = false;
        self.set_supervisor(true);
        bus.idle(idle);
        self.stack_frame(bus, ret, sr)?;
        self.vector(bus, vector)
    }
    /// The chip writes PC low, then SR, then PC high.
    fn stack_frame<T: Bus>(&mut self, bus: &mut T, ret: u32, sr: u16) -> R<()> {
        let f = self.fc_data();
        self.a[7] = self.a[7].wrapping_sub(6);
        let sp = self.a[7];
        self.wr16(bus, sp.wrapping_add(4), f, ret)?;
        self.wr16(bus, sp, f, sr as u32)?;
        self.wr16(bus, sp.wrapping_add(2), f, ret >> 16)
    }
    fn vector<T: Bus>(&mut self, bus: &mut T, vector: u8) -> R<()> {
        let to = self.rd(bus, vector as u32 * 4, self.fc_data(), L)?;
        self.jump_first(bus, to, to)?;
        bus.idle(2);
        self.np(bus)
    }
    /// Address of the opcode being executed, before any extension was taken.
    #[inline(always)]
    fn here(&self) -> u32 {
        if self.stopped {
            self.pc
        } else {
            self.pc.wrapping_sub(4)
        }
    }
    fn illegal<T: Bus>(&mut self, bus: &mut T, vector: u8) -> R<()> {
        // Instructions that never ran are not traced.
        self.trace_pending = false;
        self.exception(bus, vector, self.here(), 4)
    }

    fn fault<T: Bus>(&mut self, bus: &mut T, op: u16, st: Stop) -> R<()> {
        let Stop::Fault { addr, fc: f, write, vector, ret } = st;
        let sr = self.sr();
        self.t = false;
        self.set_supervisor(true);
        bus.idle(8);
        let sp = self.a[7].wrapping_sub(14);
        self.a[7] = sp;
        let d = self.fc_data();
        let status = op as u32 & 0xffe0 | (!write as u32) << 4 | (f as u32);
        self.wr16(bus, sp.wrapping_add(12), d, ret)?;
        self.wr16(bus, sp.wrapping_add(8), d, sr as u32)?;
        self.wr16(bus, sp.wrapping_add(10), d, ret >> 16)?;
        self.wr16(bus, sp.wrapping_add(6), d, op as u32)?;
        self.wr16(bus, sp.wrapping_add(4), d, addr)?;
        self.wr16(bus, sp, d, status)?;
        self.wr16(bus, sp.wrapping_add(2), d, addr >> 16)?;
        self.vector(bus, vector)
    }

    fn interrupt<T: Bus>(&mut self, bus: &mut T, level: u8) -> R<()> {
        // 44 clocks: n nn ns ni n n nS ns nV nv np n np
        let sr = self.sr();
        let ret = self.here();
        self.stopped = false;
        self.t = false;
        self.set_supervisor(true);
        self.imask = level;
        bus.idle(6);
        let f = self.fc_data();
        self.a[7] = self.a[7].wrapping_sub(6);
        let sp = self.a[7];
        self.wr16(bus, sp.wrapping_add(4), f, ret)?;
        let v = bus.interrupt_ack(level);
        bus.idle(4);
        self.wr16(bus, sp, f, sr as u32)?;
        self.wr16(bus, sp.wrapping_add(2), f, ret >> 16)?;
        self.vector(bus, v)
    }

    // ---- main loop ------------------------------------------------------------------

    /// Execute one instruction, or take one pending interrupt.
    pub fn step<T: Bus>(&mut self, bus: &mut T) {
        if self.halted {
            bus.idle(4);
            return;
        }
        if std::mem::take(&mut self.trace_pending) {
            let ret = self.here();
            self.stopped = false;
            if let Err(e) = self.exception(bus, 9, ret, 4) {
                self.double_fault_check(bus, e);
            }
            return;
        }
        let ipl = bus.ipl();
        if ipl != 7 {
            self.nmi_seen = false;
        }
        if ipl > self.imask || (ipl == 7 && !self.nmi_seen) {
            self.nmi_seen = ipl == 7;
            if let Err(e) = self.interrupt(bus, ipl) {
                self.double_fault_check(bus, e);
            }
            return;
        }
        if self.stopped {
            bus.idle(4);
            return;
        }
        self.trace_pending = self.t;
        self.instructions += 1;
        let op = self.ir;
        if let Err(e) = self.exec(bus, op) {
            self.trace_pending = false;
            self.double_fault_check(bus, e);
        }
    }
    fn double_fault_check<T: Bus>(&mut self, bus: &mut T, e: Stop) {
        if self.fault(bus, self.ir, e).is_err() {
            self.halted = true;
        }
    }

    fn exec<T: Bus>(&mut self, bus: &mut T, op: u16) -> R<()> {
        match op >> 12 {
            0x0 => self.line0(bus, op),
            0x1 => self.op_move(bus, op, B),
            0x2 => self.op_move(bus, op, L),
            0x3 => self.op_move(bus, op, W),
            0x4 => self.line4(bus, op),
            0x5 => self.line5(bus, op),
            0x6 => self.line6(bus, op),
            0x7 => {
                if op & 0x100 != 0 {
                    return self.illegal(bus, 4);
                }
                let v = op as i8 as u32;
                self.logic(L, v);
                self.d[(op >> 9) as usize & 7] = v;
                self.np(bus)
            }
            0x8 => self.line8c(bus, op, false),
            0x9 => self.line9d(bus, op, false),
            0xa => self.illegal(bus, 10),
            0xb => self.lineb(bus, op),
            0xc => self.line8c(bus, op, true),
            0xd => self.line9d(bus, op, true),
            0xe => self.linee(bus, op),
            _ => self.illegal(bus, 11),
        }
    }

    /// Checks an EA field against a set of allowed modes. Bit n of `set` is
    /// mode n for modes 0-6, bits 7-11 are abs.w, abs.l, d16(PC), d8(PC,Xn), #.
    #[inline(always)]
    fn allowed(op: u16, set: u16) -> bool {
        let (m, r) = ((op >> 3) & 7, op & 7);
        let i = if m == 7 { 7 + r } else { m };
        set >> i & 1 != 0
    }

    fn op_move<T: Bus>(&mut self, bus: &mut T, op: u16, sz: Sz) -> R<()> {
        let (dm, dr) = ((op >> 6) & 7, (op >> 9) as usize & 7);
        if !Self::allowed(op, if sz == B { ALL & !AN } else { ALL }) || (dm == 7 && dr > 1) || (dm == 1 && sz == B) {
            return self.illegal(bus, 4);
        }
        let src = self.ea(bus, op, sz)?;
        let v = self.load(bus, src, sz)?;
        if dm == 1 {
            self.a[dr] = if sz == W { v as i16 as u32 } else { v };
            return self.np(bus);
        }
        if dm == 0 {
            self.logic(sz, v);
            self.set_d(dr, sz, v);
            return self.np(bus);
        }
        let f = self.fc_data();
        match dm {
            4 => {
                // np nw, long low word first
                self.logic(sz, v);
                self.np(bus)?;
                let old = self.a[dr];
                self.a[dr] = self.a[dr].wrapping_sub(Self::step_of(dr, sz));
                let a = self.a[dr];
                let from = self.pc.wrapping_sub(2);
                self.wr_down(bus, a, f, sz, v).map_err(|e| {
                    if sz == L {
                        // The first of two writes: nothing is committed yet.
                        self.a[dr] = old;
                        self.ir = op;
                    }
                    e.at(from)
                })
            }
            7 if dr == 1 && src.is_mem() => {
                // np nw np np: the low address word comes straight from the queue
                let h = self.ext(bus)?;
                let a = h << 16 | self.irc as u32;
                self.logic(if a & 1 != 0 && sz == L { W } else { sz }, v);
                let from = self.pc.wrapping_sub(2);
                self.wr_up(bus, a, f, sz, v).map_err(|e| e.at(from))?;
                self.ext(bus)?;
                self.np(bus)
            }
            _ => {
                let old = self.a[dr];
                let Ea::Mem(a, f) = self.ea_mr(bus, dm, dr, sz, true)? else { unreachable!() };
                let from = if dm > 3 { self.pc.wrapping_sub(2) } else { self.pc };
                if dm == 3 {
                    self.a[dr] = old;
                }
                if a & 1 != 0 && sz == L && dm <= 3 {
                    // The fault comes before the high word reaches the flags,
                    // or from a register, before anything does.
                    if src.is_mem() {
                        self.logic(W, v);
                    }
                } else if a & 1 != 0 && sz == L && dm < 7 && !src.is_mem() {
                    self.nz(L, v); // V and C would be cleared a step later
                } else {
                    self.logic(sz, v);
                }
                self.wr_up(bus, a, f, sz, v).map_err(|e| e.at(from))?;
                if dm == 3 {
                    self.a[dr] = old.wrapping_add(Self::step_of(dr, sz));
                }
                self.np(bus)
            }
        }
    }

    fn line0<T: Bus>(&mut self, bus: &mut T, op: u16) -> R<()> {
        if op & 0x100 != 0 {
            if op & 0x38 == 0x08 {
                return self.movep(bus, op);
            }
            return self.bit(bus, op, None);
        }
        let kind = (op >> 9) & 7;
        if kind == 4 {
            return self.bit(bus, op, Some(()));
        }
        if kind == 7 || op & 0xc0 == 0xc0 {
            return self.illegal(bus, 4);
        }
        let sz = Sz::from_bits(op);
        if op & 0x3f == 0x3c && matches!(kind, 0 | 1 | 5) && sz != L {
            if sz == W && !self.s {
                return self.illegal(bus, 8);
            }
            // np nn nn np np
            let to = self.pc;
            let v = self.ext(bus)? as u16;
            bus.idle(8);
            let sr = self.sr();
            let r = match kind {
                0 => sr | v & if sz == B { 0xff } else { 0xffff },
                1 => sr & (v | if sz == B { 0xff00 } else { 0 }),
                _ => sr ^ v & if sz == B { 0xff } else { 0xffff },
            };
            if sz == B {
                self.set_ccr(r as u8)
            } else {
                self.set_sr(r)
            }
            return self.jump(bus, to);
        }
        if !Self::allowed(op, DATA_ALT) {
            return self.illegal(bus, 4);
        }
        let mut s = self.ext(bus)?;
        match sz {
            B => s &= 0xff,
            W => {}
            L => s = s << 16 | self.ext(bus)?,
        }
        let ea = self.ea(bus, op, sz)?;
        let d = self.load(bus, ea, sz)?;
        let r = match kind {
            0 => self.logic(sz, d | s),
            1 => self.logic(sz, d & s),
            2 => self.sub(sz, d, s),
            3 => self.add(sz, d, s),
            5 => self.logic(sz, d ^ s),
            _ => {
                self.cmp(sz, d, s);
                self.np(bus)?;
                if sz == L && !ea.is_mem() {
                    bus.idle(2);
                }
                return Ok(());
            }
        };
        self.finish(bus, ea, sz, r)?;
        if sz == L && !ea.is_mem() {
            bus.idle(4);
        }
        Ok(())
    }

    fn movep<T: Bus>(&mut self, bus: &mut T, op: u16) -> R<()> {
        let (dn, an) = ((op >> 9) as usize & 7, (op & 7) as usize);
        let long = op & 0x40 != 0;
        let w = self.ext(bus)?;
        let mut a = self.a[an].wrapping_add(w as i16 as u32);
        let f = self.fc_data();
        let n = if long { 4 } else { 2 };
        if op & 0x80 != 0 {
            for i in (0..n).rev() {
                self.wr8(bus, a, f, self.d[dn] >> (i * 8))?;
                a = a.wrapping_add(2);
            }
        } else {
            let mut v = 0;
            for _ in 0..n {
                v = v << 8 | self.rd8(bus, a, f)?;
                a = a.wrapping_add(2);
            }
            self.set_d(dn, if long { L } else { W }, v);
        }
        self.np(bus)
    }

    fn bit<T: Bus>(&mut self, bus: &mut T, op: u16, imm: Option<()>) -> R<()> {
        let kind = (op >> 6) & 3;
        let set = match (kind, imm.is_some()) {
            (0, false) => ALL & !AN,
            (0, true) => ALL & !AN & !IMM,
            _ => DATA_ALT,
        };
        if !Self::allowed(op, set) {
            return self.illegal(bus, 4);
        }
        let n = if imm.is_some() { self.ext(bus)? } else { self.d[(op >> 9) as usize & 7] };
        let change = |v: u32, m: u32| match kind {
            1 => v ^ m,
            2 => v & !m,
            _ => v | m,
        };
        if op & 0x38 == 0 {
            let r = (op & 7) as usize;
            let n = n & 31;
            let m = 1u32 << n;
            self.z = self.d[r] & m == 0;
            self.np(bus)?;
            bus.idle(match kind {
                0 => 2,
                2 => {
                    if n < 16 {
                        4
                    } else {
                        6
                    }
                }
                _ => {
                    if n < 16 {
                        2
                    } else {
                        4
                    }
                }
            });
            if kind != 0 {
                self.d[r] = change(self.d[r], m);
            }
            return Ok(());
        }
        let ea = self.ea(bus, op, B)?;
        let v = self.load(bus, ea, B)?;
        let m = 1 << (n & 7);
        self.z = v & m == 0;
        if kind == 0 {
            self.np(bus)?;
            if matches!(ea, Ea::Imm(_)) {
                bus.idle(2);
            }
            return Ok(());
        }
        self.finish(bus, ea, B, change(v, m))
    }

    fn line4<T: Bus>(&mut self, bus: &mut T, op: u16) -> R<()> {
        let r = (op & 7) as usize;
        if op & 0x1c0 == 0x1c0 {
            return self.lea(bus, op);
        }
        if op & 0x1c0 == 0x180 {
            return self.chk(bus, op);
        }
        if op & 0x100 != 0 {
            return self.illegal(bus, 4);
        }
        let size3 = op & 0xc0 == 0xc0;
        match (op >> 9) & 7 {
            k @ 0..=3 if !size3 => {
                if !Self::allowed(op, DATA_ALT) {
                    return self.illegal(bus, 4);
                }
                let sz = Sz::from_bits(op);
                let ea = self.ea(bus, op, sz)?;
                let v = self.load(bus, ea, sz)?;
                let r = match k {
                    0 => self.subx(sz, 0, v),
                    1 => self.logic(sz, 0),
                    2 => self.sub(sz, 0, v),
                    _ => self.logic(sz, !v),
                };
                self.finish(bus, ea, sz, r)?;
                if sz == L && !ea.is_mem() {
                    bus.idle(2);
                }
                Ok(())
            }
            0 => {
                // MOVE from SR (not privileged on the 68000)
                if !Self::allowed(op, DATA_ALT) {
                    return self.illegal(bus, 4);
                }
                let ea = self.ea(bus, op, W)?;
                self.load(bus, ea, W)?;
                let sr = self.sr() as u32;
                self.finish(bus, ea, W, sr)?;
                if !ea.is_mem() {
                    bus.idle(2);
                }
                Ok(())
            }
            k @ (2 | 3) => {
                // MOVE to CCR / SR: ea nn np np
                if !Self::allowed(op, ALL & !AN) {
                    return self.illegal(bus, 4);
                }
                if k == 3 && !self.s {
                    return self.illegal(bus, 8);
                }
                let ea = self.ea(bus, op, W)?;
                let v = self.load(bus, ea, W)? as u16;
                bus.idle(4);
                if k == 2 {
                    self.set_ccr(v as u8)
                } else {
                    self.set_sr(v)
                }
                self.jump(bus, self.pc.wrapping_sub(2))
            }
            4 => match (op >> 6) & 3 {
                0 => {
                    // NBCD
                    if !Self::allowed(op, DATA_ALT) {
                        return self.illegal(bus, 4);
                    }
                    let ea = self.ea(bus, op, B)?;
                    let v = self.load(bus, ea, B)?;
                    let r = self.sbcd(0, v);
                    self.finish(bus, ea, B, r)?;
                    if !ea.is_mem() {
                        bus.idle(2);
                    }
                    Ok(())
                }
                1 if op & 0x38 == 0 => {
                    let v = self.d[r].rotate_left(16);
                    self.d[r] = self.logic(L, v);
                    self.np(bus)
                }
                1 => self.pea(bus, op),
                k => {
                    if op & 0x38 == 0 {
                        let sz = if k == 2 { W } else { L };
                        let v = if k == 2 { self.d[r] as i8 as u32 } else { self.d[r] as i16 as u32 };
                        self.logic(sz, v);
                        self.set_d(r, sz, v);
                        return self.np(bus);
                    }
                    self.movem(bus, op)
                }
            },
            5 if !size3 => {
                if !Self::allowed(op, DATA_ALT) {
                    return self.illegal(bus, 4);
                }
                let sz = Sz::from_bits(op);
                let ea = self.ea(bus, op, sz)?;
                let v = self.load(bus, ea, sz)?;
                self.logic(sz, v);
                self.np(bus)
            }
            5 => {
                // TAS
                if op == 0x4afc || !Self::allowed(op, DATA_ALT) {
                    return self.illegal(bus, 4);
                }
                match self.ea(bus, op, B)? {
                    Ea::Mem(addr, f) => {
                        let v = bus.tas(addr & 0xff_ffff, f).map_err(|_| Stop::Fault {
                            addr,
                            fc: f,
                            write: false,
                            vector: 2,
                            ret: self.pc,
                        })?;
                        self.logic(B, v as u32);
                    }
                    _ => {
                        let v = self.d[r];
                        self.logic(B, v);
                        self.d[r] |= 0x80;
                    }
                }
                self.np(bus)
            }
            6 if op & 0x80 != 0 => self.movem(bus, op),
            7 => self.line4e(bus, op),
            _ => self.illegal(bus, 4),
        }
    }

    fn lea<T: Bus>(&mut self, bus: &mut T, op: u16) -> R<()> {
        if !Self::allowed(op, CONTROL) {
            return self.illegal(bus, 4);
        }
        let a = self.control_addr(bus, op)?;
        self.a[(op >> 9) as usize & 7] = a;
        self.np(bus)
    }
    /// Address for LEA and PEA; indexing costs 2 clocks more than usual.
    fn control_addr<T: Bus>(&mut self, bus: &mut T, op: u16) -> R<u32> {
        let Ea::Mem(a, _) = self.ea(bus, op, L)? else { unreachable!() };
        if matches!(op & 0x3f, 0x30..=0x37 | 0x3b) {
            bus.idle(2);
        }
        Ok(a)
    }
    fn pea<T: Bus>(&mut self, bus: &mut T, op: u16) -> R<()> {
        if !Self::allowed(op, CONTROL) {
            return self.illegal(bus, 4);
        }
        let a = self.control_addr(bus, op)?;
        if matches!(op & 0x3f, 0x38 | 0x39) {
            self.push32(bus, a)?;
            return self.np(bus);
        }
        self.np(bus)?;
        self.push32(bus, a)
    }
    fn chk<T: Bus>(&mut self, bus: &mut T, op: u16) -> R<()> {
        if !Self::allowed(op, ALL & !AN) {
            return self.illegal(bus, 4);
        }
        let ea = self.ea(bus, op, W)?;
        let bound = self.load(bus, ea, W)? as i16;
        let v = self.d[(op >> 9) as usize & 7] as i16;
        self.z = v == 0;
        self.v = false;
        self.c = false;
        self.n = v < 0;
        bus.idle(4);
        if v > bound || bound.wrapping_sub(v) < 0 {
            return self.exception(bus, 6, self.pc.wrapping_sub(2), 4);
        }
        bus.idle(2);
        if v < 0 {
            return self.exception(bus, 6, self.pc.wrapping_sub(2), 4);
        }
        self.np(bus)
    }

    fn movem<T: Bus>(&mut self, bus: &mut T, op: u16) -> R<()> {
        let to_regs = op & 0x400 != 0;
        let mode = (op >> 3) & 7;
        let set = if to_regs { CONTROL | 1 << 3 } else { CONTROL & !PCREL | 1 << 4 };
        if !Self::allowed(op, set) {
            return self.illegal(bus, 4);
        }
        let sz = if op & 0x40 != 0 { L } else { W };
        let list = self.ext(bus)?;
        let r = (op & 7) as usize;
        let f = self.fc_data();
        if mode == 4 {
            let mut a = self.a[r];
            for i in 0..16 {
                if list >> i & 1 != 0 {
                    let i = 15 - i;
                    let v = if i < 8 { self.d[i] } else { self.a[i - 8] };
                    a = a.wrapping_sub(2);
                    self.wr16(bus, a, f, v)?;
                    if sz == L {
                        a = a.wrapping_sub(2);
                        self.wr16(bus, a, f, v >> 16)?;
                    }
                }
            }
            self.a[r] = a;
            return self.np(bus);
        }
        let (mut a, f) = if mode == 3 {
            (self.a[r], f)
        } else {
            let Ea::Mem(a, f) = self.ea(bus, op, sz)? else { unreachable!() };
            (a, f)
        };
        for i in 0..16 {
            if list >> i & 1 == 0 {
                continue;
            }
            if to_regs {
                let v = self.rd(bus, a, f, sz)?;
                let v = if sz == W { v as i16 as u32 } else { v };
                if i < 8 {
                    self.d[i] = v
                } else {
                    self.a[i - 8] = v
                }
            } else {
                let v = if i < 8 { self.d[i] } else { self.a[i - 8] };
                self.wr_up(bus, a, f, sz, v)?;
            }
            a = a.wrapping_add(sz.bytes());
        }
        if to_regs {
            // The chip always reads one word too many.
            self.rd16(bus, a, f)?;
            if mode == 3 {
                self.a[r] = a;
            }
        }
        self.np(bus)
    }

    fn line4e<T: Bus>(&mut self, bus: &mut T, op: u16) -> R<()> {
        let r = (op & 7) as usize;
        if op & 0x80 != 0 {
            return self.jmp_jsr(bus, op);
        }
        if op & 0xc0 == 0 {
            return self.illegal(bus, 4);
        }
        match (op >> 3) & 7 {
            0 | 1 => self.exception(bus, 32 + (op & 15) as u8, self.pc.wrapping_sub(2), 4),
            2 => {
                // LINK: np nS ns np
                let disp = self.ext(bus)?;
                let v = self.a[r];
                self.push32(bus, v)?;
                self.a[r] = self.a[7];
                self.a[7] = self.a[7].wrapping_add(disp as i16 as u32);
                self.np(bus)
            }
            3 => {
                // UNLK
                let sp = self.a[r];
                let v = self.rd(bus, sp, self.fc_data(), L)?;
                self.a[7] = sp.wrapping_add(4);
                self.a[r] = v;
                self.np(bus)
            }
            k @ (4 | 5) => {
                if !self.s {
                    return self.illegal(bus, 8);
                }
                if k == 4 {
                    self.other_sp = self.a[r]
                } else {
                    self.a[r] = self.other_sp
                }
                self.np(bus)
            }
            6 => self.line4e7(bus, op),
            _ => self.illegal(bus, 4),
        }
    }

    fn line4e7<T: Bus>(&mut self, bus: &mut T, op: u16) -> R<()> {
        let f = self.fc_data();
        match op & 7 {
            0 | 2 | 3 if !self.s => self.illegal(bus, 8),
            0 => {
                bus.idle(4);
                bus.reset_devices();
                bus.idle(124);
                self.np(bus)
            }
            1 => self.np(bus),
            2 => {
                let v = self.irc;
                self.set_sr(v);
                self.stopped = true;
                bus.idle(4);
                Ok(())
            }
            3 => {
                let sp = self.a[7];
                let sr = self.rd16(bus, sp, f)?;
                let pc = self.rd(bus, sp.wrapping_add(2), f, L)?;
                self.a[7] = sp.wrapping_add(6);
                self.set_sr(sr as u16);
                self.jump(bus, pc)
            }
            5 => {
                let sp = self.a[7];
                let pc = self.rd(bus, sp, f, L)?;
                self.a[7] = sp.wrapping_add(4);
                self.jump(bus, pc)
            }
            6 => {
                self.np(bus)?;
                if self.v {
                    return self.exception(bus, 7, self.here(), 0);
                }
                Ok(())
            }
            7 => {
                let sp = self.a[7];
                let ccr = self.rd16(bus, sp, f)?;
                let pc = self.rd(bus, sp.wrapping_add(2), f, L)?;
                self.a[7] = sp.wrapping_add(6);
                self.set_ccr(ccr as u8);
                self.jump(bus, pc)
            }
            _ => self.illegal(bus, 4),
        }
    }

    fn jmp_jsr<T: Bus>(&mut self, bus: &mut T, op: u16) -> R<()> {
        if !Self::allowed(op, CONTROL) {
            return self.illegal(bus, 4);
        }
        let r = (op & 7) as usize;
        let w = self.irc as u32;
        let base = self.pc.wrapping_sub(2);
        // The word after the queue is not fetched for one-extension modes.
        let (to, ret) = match (op >> 3) & 7 {
            2 => (self.a[r], base),
            5 => {
                bus.idle(2);
                (self.a[r].wrapping_add(w as i16 as u32), self.pc)
            }
            6 => {
                bus.idle(6);
                (self.index_of(self.a[r], w), self.pc)
            }
            _ => match r {
                0 => {
                    bus.idle(2);
                    (w as i16 as u32, self.pc)
                }
                1 => {
                    self.ext(bus)?;
                    (w << 16 | self.irc as u32, self.pc)
                }
                2 => {
                    bus.idle(2);
                    (base.wrapping_add(w as i16 as u32), self.pc)
                }
                _ => {
                    bus.idle(6);
                    (self.index_of(base, w), self.pc)
                }
            },
        };
        if op & 0x40 != 0 {
            return self.jump_from(bus, to, base);
        }
        self.jump_first(bus, to, ret)?;
        self.push32(bus, ret)?;
        self.np(bus)
    }

    fn line5<T: Bus>(&mut self, bus: &mut T, op: u16) -> R<()> {
        let r = (op & 7) as usize;
        if op & 0xc0 == 0xc0 {
            let cc = self.cond(op >> 8);
            if op & 0x38 == 8 {
                return self.dbcc(bus, r, cc);
            }
            if !Self::allowed(op, DATA_ALT) {
                return self.illegal(bus, 4);
            }
            let ea = self.ea(bus, op, B)?;
            self.load(bus, ea, B)?;
            self.finish(bus, ea, B, if cc { 0xff } else { 0 })?;
            if cc && !ea.is_mem() {
                bus.idle(2);
            }
            return Ok(());
        }
        let sz = Sz::from_bits(op);
        if !Self::allowed(op, if sz == B { DATA_ALT } else { DATA_ALT | AN }) {
            return self.illegal(bus, 4);
        }
        let q = match (op >> 9) & 7 {
            0 => 8,
            n => n as u32,
        };
        let sub = op & 0x100 != 0;
        if op & 0x38 == 8 {
            self.a[r] = if sub { self.a[r].wrapping_sub(q) } else { self.a[r].wrapping_add(q) };
            self.np(bus)?;
            bus.idle(4);
            return Ok(());
        }
        let ea = self.ea(bus, op, sz)?;
        let v = self.load(bus, ea, sz)?;
        let v = if sub { self.sub(sz, v, q) } else { self.add(sz, v, q) };
        self.finish(bus, ea, sz, v)?;
        if sz == L && !ea.is_mem() {
            bus.idle(4);
        }
        Ok(())
    }

    fn dbcc<T: Bus>(&mut self, bus: &mut T, r: usize, cc: bool) -> R<()> {
        let base = self.pc.wrapping_sub(2);
        if cc {
            bus.idle(4);
            self.ext(bus)?;
            return self.np(bus);
        }
        bus.idle(2);
        let to = base.wrapping_add(self.irc as i16 as u32);
        let count = (self.d[r] as u16).wrapping_sub(1);
        let resume = self.pc;
        if count != 0xffff {
            self.pc = to;
            let w = self.rd16(bus, to, self.fc_prog()).map_err(|e| e.at(resume))?;
            self.set_d(r, W, count as u32);
            self.irc = w as u16;
            self.pc = to.wrapping_add(2);
            return self.np(bus);
        }
        // Expired: the branch target is still fetched, then discarded.
        self.pc = to;
        self.rd16(bus, to, self.fc_prog()).map_err(|e| e.at(resume))?;
        self.set_d(r, W, count as u32);
        self.jump(bus, resume)
    }

    fn line6<T: Bus>(&mut self, bus: &mut T, op: u16) -> R<()> {
        let base = self.pc.wrapping_sub(2);
        let short = op as u8 != 0;
        let disp = if short { op as i8 as u32 } else { self.irc as i16 as u32 };
        let to = base.wrapping_add(disp);
        let cc = (op >> 8) & 15;
        if cc == 1 {
            bus.idle(2);
            let ret = if short { base } else { self.pc };
            self.push32(bus, ret)?;
            return self.jump_from(bus, to, to);
        }
        if self.cond(cc) {
            bus.idle(2);
            return self.jump(bus, to);
        }
        bus.idle(4);
        if !short {
            self.ext(bus)?;
        }
        self.np(bus)
    }

    /// OR/DIV/SBCD (line 8) and AND/MUL/ABCD/EXG (line C).
    fn line8c<T: Bus>(&mut self, bus: &mut T, op: u16, and: bool) -> R<()> {
        let dn = (op >> 9) as usize & 7;
        let r = (op & 7) as usize;
        if op & 0xc0 == 0xc0 {
            if !Self::allowed(op, ALL & !AN) {
                return self.illegal(bus, 4);
            }
            let ea = self.ea(bus, op, W)?;
            let s = self.load(bus, ea, W)?;
            let signed = op & 0x100 != 0;
            return if and { self.mul(bus, dn, s, signed) } else { self.div(bus, dn, s, signed) };
        }
        let sz = Sz::from_bits(op);
        if op & 0x100 != 0 && op & 0x30 == 0 {
            match (op >> 6) & 3 {
                0 => {
                    if op & 8 == 0 {
                        let (d, s) = (self.d[dn] & 0xff, self.d[r] & 0xff);
                        let v = if and { self.abcd(d, s) } else { self.sbcd(d, s) };
                        self.set_d(dn, B, v);
                        self.np(bus)?;
                        bus.idle(2);
                        return Ok(());
                    }
                    let (a, d, s) = self.pre_pair(bus, r, dn, B)?;
                    let v = if and { self.abcd(d, s) } else { self.sbcd(d, s) };
                    self.np(bus)?;
                    return self.wr8(bus, a, self.fc_data(), v);
                }
                1 if and => {
                    if op & 8 == 0 {
                        self.d.swap(dn, r);
                    } else {
                        self.a.swap(dn, r);
                    }
                    self.np(bus)?;
                    bus.idle(2);
                    return Ok(());
                }
                2 if and && op & 8 != 0 => {
                    std::mem::swap(&mut self.d[dn], &mut self.a[r]);
                    self.np(bus)?;
                    bus.idle(2);
                    return Ok(());
                }
                _ => return self.illegal(bus, 4),
            }
        }
        if op & 0x100 != 0 {
            if !Self::allowed(op, MEM_ALT) {
                return self.illegal(bus, 4);
            }
            let ea = self.ea(bus, op, sz)?;
            let v = self.load(bus, ea, sz)?;
            let d = self.d[dn] & sz.mask();
            let v = self.logic(sz, if and { v & d } else { v | d });
            return self.finish(bus, ea, sz, v);
        }
        if !Self::allowed(op, ALL & !AN) {
            return self.illegal(bus, 4);
        }
        let ea = self.ea(bus, op, sz)?;
        let v = self.load(bus, ea, sz)?;
        let d = self.d[dn];
        let v = self.logic(sz, if and { v & d } else { v | d & sz.mask() });
        self.set_d(dn, sz, v);
        self.np(bus)?;
        self.alu_tail(bus, ea, sz);
        Ok(())
    }
    #[inline(always)]
    fn alu_tail<T: Bus>(&mut self, bus: &mut T, ea: Ea, sz: Sz) {
        if sz == L {
            bus.idle(if ea.is_mem() { 2 } else { 4 });
        }
    }
    /// -(As),-(Ad) operands for ABCD, SBCD, ADDX, SUBX (byte and word).
    fn pre_pair<T: Bus>(&mut self, bus: &mut T, rs: usize, rd: usize, sz: Sz) -> R<(u32, u32, u32)> {
        let f = self.fc_data();
        bus.idle(2);
        self.a[rs] = self.a[rs].wrapping_sub(Self::step_of(rs, sz));
        let s = self.rd(bus, self.a[rs], f, sz)?;
        self.a[rd] = self.a[rd].wrapping_sub(Self::step_of(rd, sz));
        let a = self.a[rd];
        let d = self.rd(bus, a, f, sz)?;
        Ok((a, d, s))
    }

    fn mul<T: Bus>(&mut self, bus: &mut T, dn: usize, s: u32, signed: bool) -> R<()> {
        let d = self.d[dn] & 0xffff;
        self.np(bus)?;
        let (r, ones) = if signed {
            ((s as i16 as i32).wrapping_mul(d as i16 as i32) as u32, ((s << 1) ^ s) & 0xffff)
        } else {
            (s * d, s)
        };
        self.logic(L, r);
        self.d[dn] = r;
        bus.idle(34 + 2 * ones.count_ones());
        Ok(())
    }

    fn div<T: Bus>(&mut self, bus: &mut T, dn: usize, s: u32, signed: bool) -> R<()> {
        let d = self.d[dn];
        self.c = false;
        if s == 0 {
            self.n = false;
            self.z = false;
            self.v = false;
            bus.idle(4);
            return self.exception(bus, 5, self.pc.wrapping_sub(2), 4);
        }
        if signed {
            let (sd, ss) = (d as i32, s as i16 as i32);
            let (ad, as_) = (sd.unsigned_abs(), ss.unsigned_abs());
            let mut clocks = if sd < 0 { 14 } else { 12 };
            if ad >> 16 >= as_ {
                bus.idle(clocks);
                self.v = true;
                self.n = true;
                self.z = false;
                return self.np(bus);
            }
            let aq = ad / as_;
            clocks += 106;
            if ss >= 0 {
                clocks = if sd >= 0 { clocks - 2 } else { clocks + 2 };
            }
            clocks += 2 * (!(aq as u16) >> 1).count_ones();
            bus.idle(clocks);
            let q = sd as i64 / ss as i64;
            if q > 32767 || q < -32768 {
                self.v = true;
                self.n = true;
                self.z = false;
            } else {
                let rem = (sd as i64 % ss as i64) as u32;
                self.d[dn] = rem << 16 | q as u32 & 0xffff;
                self.v = false;
                self.nz(W, q as u32);
            }
            return self.np(bus);
        }
        if d >> 16 >= s {
            bus.idle(6);
            self.v = true;
            self.n = true;
            self.z = false;
            return self.np(bus);
        }
        let mut half = 38;
        let (mut rem, hs) = (d, s << 16);
        for _ in 0..15 {
            let top = rem & 0x8000_0000 != 0;
            rem <<= 1;
            if top {
                rem = rem.wrapping_sub(hs);
            } else {
                half += 2;
                if rem >= hs {
                    rem -= hs;
                    half -= 1;
                }
            }
        }
        bus.idle(half * 2 - 4);
        let q = d / s;
        self.d[dn] = (d % s) << 16 | q;
        self.v = false;
        self.nz(W, q);
        self.np(bus)
    }

    /// SUB/SUBA/SUBX (line 9) and ADD/ADDA/ADDX (line D).
    fn line9d<T: Bus>(&mut self, bus: &mut T, op: u16, add: bool) -> R<()> {
        let dn = (op >> 9) as usize & 7;
        if op & 0xc0 == 0xc0 {
            let sz = if op & 0x100 != 0 { L } else { W };
            if !Self::allowed(op, ALL) {
                return self.illegal(bus, 4);
            }
            let ea = self.ea(bus, op, sz)?;
            let v = self.load(bus, ea, sz)?;
            let v = if sz == W { v as i16 as u32 } else { v };
            self.a[dn] = if add { self.a[dn].wrapping_add(v) } else { self.a[dn].wrapping_sub(v) };
            self.np(bus)?;
            bus.idle(if sz == L && ea.is_mem() { 2 } else { 4 });
            return Ok(());
        }
        let sz = Sz::from_bits(op);
        if op & 0x100 != 0 {
            if op & 0x30 == 0 {
                return self.addx_subx(bus, op, sz, add);
            }
            if !Self::allowed(op, MEM_ALT) {
                return self.illegal(bus, 4);
            }
            let ea = self.ea(bus, op, sz)?;
            let v = self.load(bus, ea, sz)?;
            let d = self.d[dn] & sz.mask();
            let v = if add { self.add(sz, v, d) } else { self.sub(sz, v, d) };
            return self.finish(bus, ea, sz, v);
        }
        if !Self::allowed(op, if sz == B { ALL & !AN } else { ALL }) {
            return self.illegal(bus, 4);
        }
        let ea = self.ea(bus, op, sz)?;
        let v = self.load(bus, ea, sz)?;
        let d = self.d[dn] & sz.mask();
        let v = if add { self.add(sz, d, v) } else { self.sub(sz, d, v) };
        self.set_d(dn, sz, v);
        self.np(bus)?;
        self.alu_tail(bus, ea, sz);
        Ok(())
    }
    fn addx_subx<T: Bus>(&mut self, bus: &mut T, op: u16, sz: Sz, add: bool) -> R<()> {
        let rd = (op >> 9) as usize & 7;
        let rs = (op & 7) as usize;
        if op & 8 == 0 {
            let (d, s) = (self.d[rd] & sz.mask(), self.d[rs] & sz.mask());
            let v = if add { self.addx(sz, d, s) } else { self.subx(sz, d, s) };
            self.set_d(rd, sz, v);
            self.np(bus)?;
            if sz == L {
                bus.idle(4);
            }
            return Ok(());
        }
        let f = self.fc_data();
        if sz != L {
            let (a, d, s) = self.pre_pair(bus, rs, rd, sz)?;
            let v = if add { self.addx(sz, d, s) } else { self.subx(sz, d, s) };
            self.np(bus)?;
            return self.wr_up(bus, a, f, sz, v);
        }
        // n nr nR nr nR nw np nW
        bus.idle(2);
        let s = self.pre_long(bus, rs, f)?;
        let d = self.pre_long(bus, rd, f)?;
        let a = self.a[rd];
        let v = if add { self.addx(L, d, s) } else { self.subx(L, d, s) };
        self.wr16(bus, a.wrapping_add(2), f, v)?;
        self.np(bus)?;
        self.wr16(bus, a, f, v >> 16)
    }
    /// Read a long through -(An), low word first.
    fn pre_long<T: Bus>(&mut self, bus: &mut T, r: usize, f: u8) -> R<u32> {
        let lo = self.rd16(bus, self.a[r].wrapping_sub(2), f)?;
        self.a[r] = self.a[r].wrapping_sub(4);
        Ok(self.rd16(bus, self.a[r], f)? << 16 | lo)
    }

    /// The increment goes along with each word, so it survives a fault.
    fn cmpm_operand<T: Bus>(&mut self, bus: &mut T, r: usize, f: u8, sz: Sz) -> R<u32> {
        let a = self.a[r];
        self.a[r] = a.wrapping_add(if sz == L { 2 } else { Self::step_of(r, sz) });
        let v = self.rd(bus, a, f, sz)?;
        self.a[r] = a.wrapping_add(Self::step_of(r, sz));
        Ok(v)
    }

    /// CMP, CMPA, CMPM, EOR.
    fn lineb<T: Bus>(&mut self, bus: &mut T, op: u16) -> R<()> {
        let dn = (op >> 9) as usize & 7;
        let r = (op & 7) as usize;
        if op & 0xc0 == 0xc0 {
            let sz = if op & 0x100 != 0 { L } else { W };
            if !Self::allowed(op, ALL) {
                return self.illegal(bus, 4);
            }
            let ea = self.ea(bus, op, sz)?;
            let v = self.load(bus, ea, sz)?;
            let v = if sz == W { v as i16 as u32 } else { v };
            self.cmp(L, self.a[dn], v);
            self.np(bus)?;
            bus.idle(2);
            return Ok(());
        }
        let sz = Sz::from_bits(op);
        if op & 0x100 != 0 {
            if op & 0x38 == 8 {
                let f = self.fc_data();
                let s = self.cmpm_operand(bus, r, f, sz)?;
                let d = self.rd(bus, self.a[dn], f, sz)?;
                self.a[dn] = self.a[dn].wrapping_add(Self::step_of(dn, sz));
                self.cmp(sz, d, s);
                return self.np(bus);
            }
            if !Self::allowed(op, DATA_ALT) {
                return self.illegal(bus, 4);
            }
            let ea = self.ea(bus, op, sz)?;
            let v = self.load(bus, ea, sz)?;
            let v = self.logic(sz, v ^ self.d[dn] & sz.mask());
            self.finish(bus, ea, sz, v)?;
            if sz == L && !ea.is_mem() {
                bus.idle(4);
            }
            return Ok(());
        }
        if !Self::allowed(op, if sz == B { ALL & !AN } else { ALL }) {
            return self.illegal(bus, 4);
        }
        let ea = self.ea(bus, op, sz)?;
        let v = self.load(bus, ea, sz)?;
        self.cmp(sz, self.d[dn] & sz.mask(), v);
        self.np(bus)?;
        if sz == L {
            bus.idle(2);
        }
        Ok(())
    }

    fn linee<T: Bus>(&mut self, bus: &mut T, op: u16) -> R<()> {
        let left = op & 0x100 != 0;
        let r = (op & 7) as usize;
        if op & 0xc0 == 0xc0 {
            if op & 0x800 != 0 || !Self::allowed(op, MEM_ALT) {
                return self.illegal(bus, 4);
            }
            let ea = self.ea(bus, op, W)?;
            let v = self.load(bus, ea, W)?;
            let v = self.shift((op >> 9) & 3, left, W, v, 1);
            return self.finish(bus, ea, W, v);
        }
        let sz = Sz::from_bits(op);
        let n = (op >> 9) & 7;
        let count = if op & 0x20 != 0 {
            self.d[n as usize] & 63
        } else if n == 0 {
            8
        } else {
            n as u32
        };
        let v = self.shift((op >> 3) & 3, left, sz, self.d[r], count);
        self.set_d(r, sz, v);
        self.np(bus)?;
        bus.idle(if sz == L { 4 } else { 2 } + 2 * count);
        Ok(())
    }
}

// EA sets for `allowed`.
const AN: u16 = 1 << 1;
const IMM: u16 = 1 << 11;
const PCREL: u16 = 3 << 9;
const ALL: u16 = 0xfff;
const DATA_ALT: u16 = ALL & !AN & !IMM & !PCREL;
const MEM_ALT: u16 = DATA_ALT & !1;
const CONTROL: u16 = 1 << 2 | 1 << 5 | 1 << 6 | 1 << 7 | 1 << 8 | PCREL;

state!(M68000 {
    d,
    a,
    other_sp,
    pc,
    ea_pc,
    ir,
    irc,
    c,
    v,
    z,
    n,
    x,
    imask,
    s,
    t,
    stopped,
    halted,
    trace_pending,
    nmi_seen,
    instructions
});
