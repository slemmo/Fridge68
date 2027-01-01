//! Motorola 68030 with its memory management unit, caches and a 68882, the 68040,
//! which has all of that on the chip, and the 68020 with a 68881.
//!
//! One `Cpu` serves them all, chosen at compile time by its number. What only the
//! 68040 has is in `m040.rs`, and the 68020 in `m020.rs`. What follows is about
//! the 68030.
//!
//! Results are exact. Timing is a model: bus cycles take the time the machine
//! gives them, caches hit and miss as on the chip, and internal work uses the
//! clocks of the MC68030 user's manual, overlapped with the bus the way the
//! chip's write buffer and instruction prefetch do on average.
//!
//! A bus fault restarts the faulted instruction. Its completed accesses are
//! remembered and not repeated, so handlers see the same bus as on the chip.

/// Tails of accesses that the address step does not make: waits don't hide. With
/// `FREE` the data cache answers at once.
const NEVER: i8 = -1;
const FREE: i8 = -2;

mod exec;
mod fpu;
mod m020;
mod m040;
mod mmu;
mod pipeline;

pub use fpu::Fpu;
pub use m040::{Mmu040, Mode};
pub use mmu::Mmu;

use crate::fc;
use crate::state;
use crate::BusError;

/// Everything outside the CPU chip, for the processors with a 32-bit bus.
pub trait Bus32 {
    /// Read `size` (1 to 4) bytes that do not cross a long word boundary. The
    /// value is right-aligned. The bus advances its own clock.
    fn read(&mut self, addr: u32, size: u32, fc: u8) -> Result<u32, BusError>;
    fn write(&mut self, addr: u32, size: u32, fc: u8, data: u32) -> Result<(), BusError>;
    /// The address answers as a 32-bit port and may be kept in a cache.
    fn cacheable(&self, addr: u32) -> bool;
    /// Fill a cache line in one burst, if the memory there supports it.
    fn read_burst(&mut self, _addr: u32, _fc: u8) -> Option<[u32; 4]> {
        None
    }
    fn idle(&mut self, clocks: u32);
    /// The 68040's caches hold no data of their own: a hit reads and writes
    /// memory with these two, which take no time.
    fn cached_read(&mut self, addr: u32, size: u32) -> u32 {
        self.read(addr, size, 5).unwrap_or(0)
    }
    fn cached_write(&mut self, addr: u32, size: u32, data: u32) {
        let _ = self.write(addr, size, 5, data);
    }
    /// The time to fill or write back a line of 16 bytes.
    fn line_burst(&mut self, _addr: u32, _write: bool) {
        self.idle(5);
    }
    /// Clocks since power-on.
    fn now(&self) -> u64;
    /// The same, but at the processor's own speed if that is accelerated.
    fn processor_clocks(&self) -> u64 {
        self.now()
    }
    /// Interrupt level on the IPL lines, 0 to 7.
    fn ipl(&mut self) -> u8;
    /// Vector number for an interrupt. The default is an autovector.
    fn interrupt_ack(&mut self, level: u8) -> u8 {
        self.idle(4);
        24 + level
    }
    fn reset_devices(&mut self) {}
}

/// The instruction was abandoned; `M68030::why` says why.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Abort;
pub(crate) type R<T> = Result<T, Abort>;

#[derive(Clone, Copy, Debug, Default)]
enum Why {
    #[default]
    None,
    /// Exception with the short frame, returning to the instruction itself.
    Before(u8),
    /// Exception with the six-word frame, returning to the next instruction.
    After(u8),
    /// Exception with the short frame, returning to the next instruction.
    Trap(u8),
    /// Odd program counter.
    Address(u32),
    /// For the 68040's floating-point software: vector, operand address.
    Software(u8, Option<u32>),
    /// A 68LC040 meets a floating-point instruction: operand address.
    NoFpu(u32),
    Fault(Fault),
}
#[derive(Clone, Copy, Debug, Default)]
struct Fault {
    addr: u32,
    fc: u8,
    size: u8,
    write: bool,
    locked: bool,
    fetch: bool,
    /// The memory management unit refused, not the bus.
    atc: bool,
    data: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Flags {
    c: bool,
    v: bool,
    z: bool,
    n: bool,
    x: bool,
}

#[derive(Clone, Copy, Debug)]
enum Ea {
    D(usize),
    A(usize),
    M(u32, u8),
    I(u32),
}

#[inline(always)]
fn mask(sz: u32) -> u32 {
    u32::MAX >> (32 - 8 * sz)
}
#[inline(always)]
fn msb(sz: u32) -> u32 {
    1 << (8 * sz - 1)
}

const LOG: usize = 64;

/// What a faulted instruction had already done on the bus.
#[derive(Clone, Copy, Debug)]
struct Replay {
    token: u32,
    /// A data access failed, not an instruction fetch.
    data: bool,
    n: usize,
    log: [u32; LOG],
}
impl Default for Replay {
    fn default() -> Self {
        Self { token: 0, data: false, n: 0, log: [0; LOG] }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Line {
    tag: u32,
    valid: u8,
    data: [u32; 4],
}

/// No long word starts here, so this never matches a fetch address.
const NOWHERE: u32 = 1;

/// `G` is 20 for the 68020, 30 for the 68030 and 40 for the 68040.
pub type M68020 = Cpu<20>;
pub type M68030 = Cpu<30>;
pub type M68040 = Cpu<40>;

#[derive(Clone, Debug)]
pub struct Cpu<const G: u32> {
    pub d: [u32; 8],
    /// A7 is the active stack pointer.
    pub a: [u32; 8],
    /// Address of the next instruction word to take.
    pub pc: u32,
    /// Address of the instruction being executed.
    start: u32,
    usp: u32,
    isp: u32,
    msp: u32,
    f: Flags,
    imask: u8,
    s: bool,
    m: bool,
    t1: bool,
    t0: bool,

    pub vbr: u32,
    pub sfc: u8,
    pub dfc: u8,
    pub cacr: u32,
    pub caar: u32,
    pub mmu: Mmu,
    /// Everything only the 68040 has.
    pub m040: Mmu040,
    pub fpu: Fpu,

    icache: [Line; 16],
    dcache: [Line; 16],
    /// The long word instruction words are being taken from.
    hold_addr: u32,
    hold: u32,
    /// 68040: the line in the instruction cache used last, and where it is.
    code_line: u32,
    code_at: u32,
    /// Address of the last floating-point operand in memory.
    operand: u32,
    /// Internal clocks that run beside the last bus cycle.
    overlap: u32,
    /// The same for the end of the last address step or write, which only the head
    /// of what follows can use. `ends`: the tail that the manual gives for the
    /// access to come, or `NEVER` or `FREE`.
    tail: u32,
    ends: i8,
    /// Only one long word has been fetched since a jump.
    cold: bool,
    pipe: pipeline::Pipeline,

    why: Why,
    /// Address registers to put back if the instruction is restarted.
    undo: [(u8, u32); 4],
    undo_n: usize,
    f_start: Flags,
    log: [u32; LOG],
    log_n: usize,
    replay_n: usize,
    /// For the instruction after an RTE.
    next_replay: usize,
    saved: Vec<Replay>,
    next_token: u32,

    /// Something other than the next instruction may need attention.
    changed_flow: bool,
    stopped: bool,
    halted: bool,
    nmi_seen: bool,
    pub instructions: u64,
}

impl<const G: u32> Default for Cpu<G> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const G: u32> Cpu<G> {
    pub(crate) const M020: bool = G == 20;
    pub(crate) const M040: bool = G == 40;

    pub fn new() -> Self {
        Self {
            d: [0; 8],
            a: [0; 8],
            pc: 0,
            start: 0,
            usp: 0,
            isp: 0,
            msp: 0,
            f: Flags::default(),
            imask: 7,
            s: true,
            m: false,
            t1: false,
            t0: false,
            vbr: 0,
            sfc: 0,
            dfc: 0,
            cacr: 0,
            caar: 0,
            mmu: Mmu::default(),
            m040: Mmu040::default(),
            fpu: Fpu::default(),
            icache: Default::default(),
            dcache: Default::default(),
            hold_addr: NOWHERE,
            code_line: NOWHERE,
            code_at: 0,
            hold: 0,
            operand: 0,
            overlap: 0,
            tail: 0,
            ends: 0,
            cold: false,
            pipe: Default::default(),
            why: Why::None,
            undo: Default::default(),
            undo_n: 0,
            f_start: Flags::default(),
            log: [0; LOG],
            log_n: 0,
            replay_n: 0,
            next_replay: 0,
            saved: Vec::new(),
            next_token: 1,
            changed_flow: false,
            stopped: false,
            halted: false,
            nmi_seen: false,
            instructions: 0,
        }
    }

    // ---- registers --------------------------------------------------------------

    pub fn ccr(&self) -> u8 {
        let f = self.f;
        f.c as u8 | (f.v as u8) << 1 | (f.z as u8) << 2 | (f.n as u8) << 3 | (f.x as u8) << 4
    }
    pub fn set_ccr(&mut self, v: u8) {
        self.f = Flags { c: v & 1 != 0, v: v & 2 != 0, z: v & 4 != 0, n: v & 8 != 0, x: v & 16 != 0 };
    }
    pub fn sr(&self) -> u16 {
        self.ccr() as u16
            | (self.imask as u16) << 8
            | (self.m as u16) << 12
            | (self.s as u16) << 13
            | (self.t0 as u16) << 14
            | (self.t1 as u16) << 15
    }
    pub fn set_sr(&mut self, v: u16) {
        self.set_ccr(v as u8);
        self.imask = (v >> 8) as u8 & 7;
        self.t1 = v & 0x8000 != 0;
        self.t0 = v & 0x4000 != 0;
        self.set_mode(v & 0x2000 != 0, v & 0x1000 != 0);
        self.forget_code();
    }
    fn set_mode(&mut self, s: bool, m: bool) {
        *self.bank() = self.a[7];
        (self.s, self.m) = (s, m);
        self.a[7] = *self.bank();
    }
    /// Where the active stack pointer is kept while it is not active.
    fn bank(&mut self) -> &mut u32 {
        match (self.s, self.m) {
            (false, _) => &mut self.usp,
            (true, false) => &mut self.isp,
            (true, true) => &mut self.msp,
        }
    }
    /// USP, ISP, MSP.
    pub fn stack_pointers(&self) -> [u32; 3] {
        let mut c = [self.usp, self.isp, self.msp];
        c[if !self.s { 0 } else { 1 + self.m as usize }] = self.a[7];
        c
    }
    pub fn set_stack_pointers(&mut self, v: [u32; 3]) {
        [self.usp, self.isp, self.msp] = v;
        self.a[7] = *self.bank();
    }
    pub fn supervisor(&self) -> bool {
        self.s
    }
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }
    pub fn is_halted(&self) -> bool {
        self.halted
    }
    /// Start executing at `pc`, for tests.
    pub fn set_pc(&mut self, pc: u32) {
        self.pc = pc;
        self.forget_code();
    }

    #[inline(always)]
    fn fcd(&self) -> u8 {
        if self.s {
            fc::SUPER_DATA
        } else {
            fc::USER_DATA
        }
    }
    #[inline(always)]
    fn fcp(&self) -> u8 {
        if self.s {
            fc::SUPER_PROGRAM
        } else {
            fc::USER_PROGRAM
        }
    }
    /// Change an address register before the instruction is sure to finish.
    #[inline(always)]
    fn step_a(&mut self, r: usize, v: u32) {
        self.undo[self.undo_n & 3] = (r as u8, self.a[r]);
        self.undo_n += 1;
        self.a[r] = v;
    }

    // ---- time -------------------------------------------------------------------

    /// `n` clocks of internal work on the 68030.
    #[inline(always)]
    fn clk<B: Bus32>(&mut self, bus: &mut B, n: u32) {
        if G == 30 {
            self.work(bus, n);
        }
    }
    /// The same on the 68020 and the 68030.
    #[inline(always)]
    fn clk23<B: Bus32>(&mut self, bus: &mut B, n: u32) {
        if !Self::M040 {
            self.work(bus, n);
        }
    }
    /// `n` clocks on the 68040 that do not belong to an instruction.
    #[inline(always)]
    fn clk4<B: Bus32>(&mut self, bus: &mut B, n: u32) {
        if Self::M040 {
            self.work(bus, n);
        }
    }
    #[inline(always)]
    fn work<B: Bus32>(&mut self, bus: &mut B, n: u32) {
        let hidden = n.min(self.overlap);
        self.overlap -= hidden;
        if n != hidden {
            bus.idle(n - hidden);
        }
    }

    /// A step of an instruction on the 68030, as in section 11 of the user's manual:
    /// `n` clocks besides its bus cycles. The first ones, its `head`, can pass
    /// beside the end of the step before. `ends` is the tail of an access that
    /// follows.
    #[inline(always)]
    fn link<B: Bus32>(&mut self, bus: &mut B, head: u32, n: u32, ends: i8) {
        if G != 30 {
            return;
        }
        let hidden = self.tail.min(head).min(n);
        self.tail = if n <= head { self.tail - hidden } else { 0 };
        self.ends = ends;
        self.work(bus, n - hidden);
    }
    /// The data cache had it. With a tail that saves a clock, and is shorter.
    #[inline(always)]
    fn hit<B: Bus32>(&mut self, bus: &mut B) {
        if self.ends == FREE {
            return;
        }
        self.work(bus, if self.ends > 0 { 1 } else { 2 });
        self.tail = (self.ends - 1).max(0) as u32;
    }
    /// A read from memory is over, which took this long.
    #[inline(always)]
    fn has_read(&mut self, clocks: u64) {
        self.overlap = 0;
        self.tail = if self.ends < 0 || Self::M020 { 0 } else { self.ends as u32 + (clocks as u32).saturating_sub(2) };
    }

    // ---- data accesses ------------------------------------------------------------

    #[cold]
    fn fault<T>(&mut self, f: Fault) -> R<T> {
        self.why = Why::Fault(f);
        Err(Abort)
    }

    /// Part of an access, inside one long word.
    #[inline(always)]
    fn read_part<B: Bus32>(&mut self, bus: &mut B, a: u32, f: u8, sz: u32, locked: bool) -> R<u32> {
        if Self::M040 {
            return self.read4(bus, a, f, sz, locked);
        }
        let cached = self.cacr & 0x100 != 0 && !locked;
        let (i, w) = ((a >> 4 & 15) as usize, a >> 2 & 3);
        let tag = a & !0xff | f as u32;
        if cached {
            let l = &self.dcache[i];
            if l.tag == tag && l.valid >> w & 1 != 0 {
                let v = l.data[w as usize] >> (8 * (4 - sz - (a & 3))) & mask(sz);
                self.hit(bus);
                return Ok(v);
            }
        }
        let bad = Fault { addr: a, fc: f, size: sz as u8, write: false, locked, fetch: false, atc: false, data: 0 };
        // A read that locks the bus must be allowed to write as well.
        let Ok((p, ci)) = self.translate(bus, a, f, locked) else { return self.fault(bad) };
        let before = bus.now();
        if cached && !ci && self.cacr & 0x200 == 0 && bus.cacheable(p) {
            if self.cacr & 0x1000 != 0 {
                if let Some(data) = bus.read_burst(p & !15, f) {
                    self.dcache[i] = Line { tag, valid: 15, data };
                    self.has_read(bus.now() - before);
                    return Ok(data[w as usize] >> (8 * (4 - sz - (a & 3))) & mask(sz));
                }
            }
            let Ok(v) = bus.read(p & !3, 4, f) else { return self.fault(bad) };
            self.has_read(bus.now() - before);
            let l = &mut self.dcache[i];
            if l.tag != tag {
                l.tag = tag;
                l.valid = 0;
            }
            l.valid |= 1 << w;
            l.data[w as usize] = v;
            return Ok(v >> (8 * (4 - sz - (a & 3))) & mask(sz));
        }
        match bus.read(p, sz, f) {
            Ok(v) => {
                self.has_read(bus.now() - before);
                Ok(v)
            }
            Err(_) => self.fault(bad),
        }
    }
    #[inline(always)]
    fn write_part<B: Bus32>(&mut self, bus: &mut B, a: u32, f: u8, sz: u32, v: u32, locked: bool) -> R<()> {
        if Self::M040 {
            return self.write4(bus, a, f, sz, v, locked);
        }
        let bad = Fault { addr: a, fc: f, size: sz as u8, write: true, locked, fetch: false, atc: false, data: v };
        let Ok((p, ci)) = self.translate(bus, a, f, true) else { return self.fault(bad) };
        let before = bus.now();
        let done = bus.write(p, sz, f, v);
        self.overlap = 0;
        self.tail = self.ends.max(0) as u32 + ((bus.now() - before) as u32).saturating_sub(2);
        if done.is_err() {
            return self.fault(bad);
        }
        if self.cacr & 0x100 != 0 {
            let (i, w) = ((a >> 4 & 15) as usize, a >> 2 & 3);
            let tag = a & !0xff | f as u32;
            let l = &mut self.dcache[i];
            let sh = 8 * (4 - sz - (a & 3));
            if l.tag == tag && l.valid >> w & 1 != 0 {
                let m = mask(sz) << sh;
                l.data[w as usize] = l.data[w as usize] & !m | v << sh & m;
            } else if self.cacr & 0x2200 == 0x2000 {
                // Write allocation: a whole long word claims the entry.
                if l.tag != tag {
                    l.tag = tag;
                    l.valid = 0;
                }
                if sz == 4 && !ci && bus.cacheable(p) {
                    l.valid |= 1 << w;
                    l.data[w as usize] = v;
                }
            }
        }
        Ok(())
    }
    #[inline(always)]
    fn read_raw<B: Bus32>(&mut self, bus: &mut B, a: u32, f: u8, sz: u32, locked: bool) -> R<u32> {
        let first = 4 - (a & 3);
        if sz <= first {
            return self.read_part(bus, a, f, sz, locked);
        }
        let rest = sz - first;
        let h = self.read_part(bus, a, f, first, locked)?;
        Ok(h << (8 * rest) | self.read_part(bus, a.wrapping_add(first), f, rest, locked)?)
    }
    #[inline(always)]
    fn write_raw<B: Bus32>(&mut self, bus: &mut B, a: u32, f: u8, sz: u32, v: u32, locked: bool) -> R<()> {
        let first = 4 - (a & 3);
        if sz <= first {
            return self.write_part(bus, a, f, sz, v & mask(sz), locked);
        }
        let rest = sz - first;
        self.write_part(bus, a, f, first, v >> (8 * rest) & mask(first), locked)?;
        self.write_part(bus, a.wrapping_add(first), f, rest, v & mask(rest), locked)
    }

    /// Accesses an instruction makes: skipped if they were done before a fault.
    #[inline(always)]
    fn rd_l<B: Bus32>(&mut self, bus: &mut B, a: u32, f: u8, sz: u32, locked: bool) -> R<u32> {
        let i = self.log_n & (LOG - 1);
        if self.log_n >= self.replay_n {
            self.log[i] = self.read_raw(bus, a, f, sz, locked)?;
        }
        self.log_n += 1;
        Ok(self.log[i])
    }
    #[inline(always)]
    fn wr_l<B: Bus32>(&mut self, bus: &mut B, a: u32, f: u8, sz: u32, v: u32, locked: bool) -> R<()> {
        if self.log_n >= self.replay_n {
            self.write_raw(bus, a, f, sz, v, locked)?;
        }
        self.log_n += 1;
        Ok(())
    }
    #[inline(always)]
    fn rd<B: Bus32>(&mut self, bus: &mut B, a: u32, f: u8, sz: u32) -> R<u32> {
        self.rd_l(bus, a, f, sz, false)
    }
    #[inline(always)]
    fn wr<B: Bus32>(&mut self, bus: &mut B, a: u32, f: u8, sz: u32, v: u32) -> R<()> {
        self.wr_l(bus, a, f, sz, v, false)
    }
    fn push<B: Bus32>(&mut self, bus: &mut B, sz: u32, v: u32) -> R<()> {
        let sp = self.a[7].wrapping_sub(sz);
        self.wr(bus, sp, self.fcd(), sz, v)?;
        self.step_a(7, sp);
        Ok(())
    }
    fn pop<B: Bus32>(&mut self, bus: &mut B, sz: u32) -> R<u32> {
        let v = self.rd(bus, self.a[7], self.fcd(), sz)?;
        self.step_a(7, self.a[7].wrapping_add(sz));
        Ok(v)
    }

    // ---- instruction stream ---------------------------------------------------------

    #[inline(always)]
    fn fetch<B: Bus32>(&mut self, bus: &mut B) -> R<u32> {
        let a = self.pc;
        if a & !3 != self.hold_addr {
            self.refill(bus, a)?;
        }
        self.pc = a.wrapping_add(2);
        Ok(if a & 2 == 0 { self.hold >> 16 } else { self.hold & 0xffff })
    }
    fn fetch32<B: Bus32>(&mut self, bus: &mut B) -> R<u32> {
        Ok(self.fetch(bus)? << 16 | self.fetch(bus)?)
    }
    #[inline(always)]
    fn refill<B: Bus32>(&mut self, bus: &mut B, a: u32) -> R<()> {
        if Self::M040 {
            return self.refill4(bus, a);
        }
        if Self::M020 {
            return self.refill2(bus, a);
        }
        let (i, w) = ((a >> 4 & 15) as usize, a >> 2 & 3);
        let tag = a & !0xff | self.s as u32;
        let on = self.cacr & 1 != 0;
        if on {
            let l = &self.icache[i];
            if l.tag == tag && l.valid >> w & 1 != 0 {
                self.cold = false;
                self.hold = l.data[w as usize];
                self.hold_addr = a & !3;
                return Ok(());
            }
        }
        self.fetch_miss(bus, a, on && self.cacr & 2 == 0)
    }
    fn fetch_miss<B: Bus32>(&mut self, bus: &mut B, a: u32, fill: bool) -> R<()> {
        if a & 1 != 0 {
            self.why = Why::Address(a);
            return Err(Abort);
        }
        let f = self.fcp();
        let bad = Fault { addr: a, fc: f, size: 2, write: false, locked: false, fetch: true, atc: false, data: 0 };
        let Ok((p, ci)) = self.translate(bus, a, f, false) else { return self.fault(bad) };
        let before = bus.now();
        // Words that follow are fetched beside earlier work. After a jump there is
        // nothing to do until the first one has come.
        let jumped = self.hold_addr == NOWHERE;
        if jumped {
            self.tail = 0;
        }
        // The rest of the first instruction there has to be waited for as well.
        let waits = jumped || self.cold && a != self.start;
        self.cold = jumped;
        let (i, w) = ((a >> 4 & 15) as usize, a >> 2 & 3);
        let tag = a & !0xff | self.s as u32;
        let fill = fill && !ci && bus.cacheable(p);
        if fill && self.cacr & 0x10 != 0 {
            if let Some(data) = bus.read_burst(p & !15, f) {
                self.icache[i] = Line { tag, valid: 15, data };
                self.hold = data[w as usize];
                self.hold_addr = a & !3;
                self.overlap = (bus.now() - before) as u32 / (1 + jumped as u32);
                return Ok(());
            }
        }
        let Ok(v) = bus.read(p & !3, 4, f) else { return self.fault(bad) };
        self.overlap = if waits { 0 } else { (bus.now() - before) as u32 };
        if fill {
            let l = &mut self.icache[i];
            if l.tag != tag {
                l.tag = tag;
                l.valid = 0;
            }
            l.valid |= 1 << w;
            l.data[w as usize] = v;
        }
        self.hold = v;
        self.hold_addr = a & !3;
        Ok(())
    }
    /// Look for the next instruction word again: memory may look different.
    fn forget_code(&mut self) {
        (self.hold_addr, self.code_line) = (NOWHERE, NOWHERE);
    }
    #[inline(always)]
    fn jump(&mut self, to: u32) {
        self.pc = to;
        self.hold_addr = NOWHERE;
        self.changed_flow = true;
    }
    fn set_cacr(&mut self, v: u32) {
        if Self::M040 {
            self.cacr = v & 0x8000_8000;
            self.forget_code();
            return;
        }
        if Self::M020 {
            return self.set_cacr2(v);
        }
        for (cache, v) in [(&mut self.icache, v), (&mut self.dcache, v >> 8)] {
            if v & 8 != 0 {
                cache.iter_mut().for_each(|l| l.valid = 0);
            }
            if v & 4 != 0 {
                cache[(self.caar >> 4 & 15) as usize].valid &= !(1 << (self.caar >> 2 & 3));
            }
        }
        self.cacr = v & 0x3313;
        self.forget_code();
    }

    // ---- exceptions ---------------------------------------------------------------------

    pub fn reset<B: Bus32>(&mut self, bus: &mut B) {
        let (d, a, fp) = (self.d, self.a, std::mem::take(&mut self.fpu));
        *self = Self { d, a, instructions: self.instructions, ..Self::new() };
        self.fpu.fp = fp.fp;
        self.fpu.present = fp.present;
        let sp = self.read_raw(bus, 0, fc::SUPER_PROGRAM, 4, false);
        let pc = self.read_raw(bus, 4, fc::SUPER_PROGRAM, 4, false);
        match (sp, pc) {
            (Ok(sp), Ok(pc)) => {
                self.a[7] = sp;
                self.jump(pc);
            }
            _ => self.halted = true,
        }
    }

    fn push_raw<B: Bus32>(&mut self, bus: &mut B, sz: u32, v: u32) -> R<()> {
        self.a[7] = self.a[7].wrapping_sub(sz);
        self.write_raw(bus, self.a[7], fc::SUPER_DATA, sz, v, false)
    }
    /// Push a frame and go to the handler. `extra` is pushed above the frame.
    fn exception<B: Bus32>(&mut self, bus: &mut B, vector: u8, format: u32, pc: u32, extra: &[(u32, u32)]) -> R<()> {
        let sr = self.sr();
        self.undo_n = 0;
        self.f_start = self.f;
        self.set_mode(true, self.m);
        (self.t0, self.t1) = (false, false);
        // 18 clocks with 5 bus cycles, or 22 for the longer frame.
        self.link(
            bus,
            0,
            match format {
                2 => 10,
                0xb => 12,
                _ => 8,
            },
            0,
        );
        self.step2(
            bus,
            match format {
                2 => 7,
                0xb => 4,
                _ => 5,
            },
            0,
        );
        self.clk4(bus, 16);
        for &(sz, v) in extra {
            self.push_raw(bus, sz, v)?;
        }
        self.push_raw(bus, 2, format << 12 | (vector as u32) << 2)?;
        self.push_raw(bus, 4, pc)?;
        self.push_raw(bus, 2, sr as u32)?;
        self.go(bus, vector)
    }
    fn go<B: Bus32>(&mut self, bus: &mut B, vector: u8) -> R<()> {
        self.ends = NEVER;
        let to = self.read_raw(bus, self.vbr.wrapping_add((vector as u32) << 2), fc::SUPER_DATA, 4, false)?;
        self.jump(to);
        Ok(())
    }

    fn restart_state(&mut self) {
        while self.undo_n > 0 {
            self.undo_n -= 1;
            let (r, v) = self.undo[self.undo_n & 3];
            self.a[r as usize] = v;
        }
        self.f = self.f_start;
    }

    /// Deliver whatever stopped the instruction.
    #[cold]
    fn deliver<B: Bus32>(&mut self, bus: &mut B) {
        loop {
            let why = std::mem::take(&mut self.why);
            let done = match why {
                Why::None => Ok(()),
                Why::Before(v) => self.exception(bus, v, 0, self.start, &[]),
                Why::Trap(v) => self.exception(bus, v, 0, self.pc, &[]),
                Why::After(v) => self.exception(bus, v, 2, self.pc, &[(4, self.start)]),
                Why::Software(11, a) => self.exception(bus, 11, 2, self.pc, &[(4, a.unwrap_or(0))]),
                Why::Software(v, None) => self.exception(bus, v, 0, self.start, &[]),
                Why::Software(v, Some(a)) => self.exception(bus, v, 3, self.pc, &[(4, a)]),
                Why::NoFpu(a) => {
                    let next = self.pc;
                    self.restart_state();
                    self.exception(bus, 11, 4, next, &[(4, self.start), (4, a)])
                }
                Why::Address(a) if Self::M040 => self.exception(bus, 3, 2, self.start, &[(4, a & !1)]),
                Why::Address(a) => {
                    let ssw = 0x5000 | self.fcp() as u32; // stage B faulted
                    self.exception(bus, 3, 0xb, a, &Self::long_frame(ssw, a, 0, a, 0))
                }
                Why::Fault(f) => self.bus_fault(bus, f),
            };
            if done.is_ok() {
                return;
            }
            // Stacking failed. That is final if it was for a bus error.
            if matches!(why, Why::Fault(_) | Why::Address(_)) {
                self.halted = true;
                return;
            }
        }
    }
    fn long_frame(ssw: u32, addr: u32, out: u32, stage_b: u32, token: u32) -> [(u32, u32); 23] {
        let mut x = [(4, 0); 23];
        // From the highest address down; see the layout in the user's manual.
        x[7] = (4, token); // +$3C
        x[8] = (4, 0); // +$38
        x[9] = (2, 0); // +$36: version and flags
        x[10] = (2, 0);
        x[11] = (4, 0); // +$30
        x[12] = (4, 0); // +$2C: data input buffer
        x[13] = (4, 0);
        x[14] = (4, stage_b); // +$24
        x[15] = (4, 0);
        x[16] = (4, 0);
        x[17] = (4, out); // +$18
        x[18] = (4, 0);
        x[19] = (4, addr); // +$10
        x[20] = (4, 0); // +$C: pipe stages
        x[21] = (2, ssw); // +$A
        x[22] = (2, 0); // +$8
        x
    }
    fn bus_fault<B: Bus32>(&mut self, bus: &mut B, f: Fault) -> R<()> {
        if Self::M040 {
            return self.access_error(bus, f);
        }
        let mut ssw = f.fc as u32;
        if f.fetch {
            ssw |= 0x5000;
        } else {
            ssw |=
                0x100 | (f.locked as u32) << 7 | (!f.write as u32) << 6 | [0u32, 0x10, 0x20, 0x30, 0][f.size as usize];
        }
        self.restart_state();
        let token = self.next_token;
        self.next_token = self.next_token.wrapping_add(1).max(1);
        if self.saved.len() >= 16 {
            self.saved.remove(0);
        }
        self.saved.push(Replay { token, data: !f.fetch, n: if f.fetch { 0 } else { self.log_n }, log: self.log });
        let frame = Self::long_frame(ssw, f.addr, f.data, if f.fetch { f.addr } else { self.pc }, token);
        self.exception(bus, 2, 0xb, self.start, &frame)
    }

    fn interrupt<B: Bus32>(&mut self, bus: &mut B, level: u8) -> R<()> {
        self.stopped = false;
        let vector = bus.interrupt_ack(level);
        let (sr, master) = (self.sr(), self.m);
        self.set_mode(true, master);
        (self.t0, self.t1) = (false, false);
        self.link(bus, 0, 11, 0);
        self.step2(bus, 8, 0);
        self.clk4(bus, 10);
        let pc = self.pc;
        let mut frame = |s: &mut Self, sr: u16, format: u32| -> R<()> {
            s.push_raw(bus, 2, format << 12 | (vector as u32) << 2)?;
            s.push_raw(bus, 4, pc)?;
            s.push_raw(bus, 2, sr as u32)
        };
        frame(self, sr, 0)?;
        if master {
            // A second frame on the interrupt stack points back to the first.
            let sr = sr | 0x2000;
            self.set_mode(true, false);
            frame(self, sr, 1)?;
        }
        self.imask = level;
        self.go(bus, vector)
    }

    /// Run one instruction, or take one interrupt.
    #[inline]
    pub fn step<B: Bus32>(&mut self, bus: &mut B) {
        let level = bus.ipl();
        if level != 7 {
            self.nmi_seen = false;
        }
        if (level > self.imask || level == 7 && !self.nmi_seen) && self.replay_n == 0 && !self.halted {
            self.nmi_seen = level == 7;
            self.start = self.pc;
            if self.interrupt(bus, level).is_err() {
                self.deliver(bus);
            }
            return;
        }
        if self.stopped || self.halted {
            bus.idle(4);
            return;
        }
        self.instructions += 1;
        self.start = self.pc;
        self.f_start = self.f;
        self.undo_n = 0;
        self.log_n = 0;
        let trace = self.t0 || self.t1;
        if trace {
            return self.step_traced(bus);
        }
        let ok = match self.fetch(bus) {
            Ok(op) => {
                self.enter(bus, op);
                let done = self.exec(bus, op);
                self.leave(bus);
                done
            }
            Err(e) => Err(e),
        };
        self.replay_n = std::mem::take(&mut self.next_replay);
        if ok.is_err() {
            self.deliver(bus);
        }
    }
    #[cold]
    fn step_traced<B: Bus32>(&mut self, bus: &mut B) {
        let every = self.t1;
        self.changed_flow = false;
        let ok = match self.fetch(bus) {
            Ok(op) => {
                self.enter(bus, op);
                let done = self.exec(bus, op);
                self.leave(bus);
                done
            }
            Err(e) => Err(e),
        };
        self.replay_n = std::mem::take(&mut self.next_replay);
        let start = self.start;
        if ok.is_err() {
            let executed = matches!(self.why, Why::After(_) | Why::Trap(_));
            self.deliver(bus);
            if !executed {
                return;
            }
        }
        if (every || self.changed_flow) && !self.halted {
            self.stopped = false;
            if self.exception(bus, 9, 2, self.pc, &[(4, start)]).is_err() {
                self.deliver(bus);
            }
        }
    }

    fn rte<B: Bus32>(&mut self, bus: &mut B) -> R<()> {
        loop {
            self.link(bus, 1, 4, NEVER);
            let sp = self.a[7];
            let f = fc::SUPER_DATA;
            let sr = self.rd(bus, sp, f, 2)?;
            let pc = self.rd(bus, sp.wrapping_add(2), f, 4)?;
            let word = self.rd(bus, sp.wrapping_add(6), f, 2)?;
            let size = match word >> 12 {
                0 | 1 => 8,
                2 => 12,
                3 if Self::M040 => 12,
                7 if Self::M040 => 60,
                9 if !Self::M040 => 20,
                0xa if !Self::M040 => 32,
                0xb if !Self::M040 => 92,
                _ => {
                    self.why = Why::Before(14);
                    return Err(Abort);
                }
            };
            let mut replay = None;
            if size == 60 {
                replay = self.resume4(bus, sp)?;
            }
            if size == 92 {
                let ssw = self.rd(bus, sp.wrapping_add(0xa), f, 2)?;
                let token = self.rd(bus, sp.wrapping_add(0x3c), f, 4)?;
                let input = self.rd(bus, sp.wrapping_add(0x2c), f, 4)?;
                if let Some(i) = self.saved.iter().position(|r| r.token == token) {
                    let mut r = self.saved.remove(i);
                    if r.data && r.n < LOG && ssw & 0x100 == 0 {
                        // The handler finished the faulted access itself.
                        r.log[r.n] = input;
                        r.n += 1;
                    }
                    replay = Some(r);
                }
            }
            self.a[7] = sp.wrapping_add(size);
            self.set_sr(sr as u16);
            // The rest of 18 clocks with 4 reads, 26 with 7 or 76 with 25, of which
            // we leave some out.
            self.clk(
                bus,
                match word >> 12 {
                    1 => 0,
                    9 => 14,
                    0xa | 0xb => 58,
                    _ => 6,
                },
            );
            self.step2(
                bus,
                match word >> 12 {
                    1 => 4,
                    9 => 11,
                    0xa => 13,
                    0xb => 20,
                    _ => 9,
                },
                1,
            );
            match word >> 12 {
                1 | 7 => self.longer(2, 10),
                3 => self.longer(1, 7),
                n => self.longer(0, (n / 2) as u8),
            }
            if word >> 12 == 1 {
                // The throwaway frame: the real one is on the other stack.
                continue;
            }
            self.jump(pc);
            if let Some(r) = replay {
                self.log = r.log;
                self.next_replay = r.n;
            }
            return Ok(());
        }
    }
}

state!(Flags { c, v, z, n, x });
state!(Replay { token, data, n, log });
state!(Line { tag, valid, data });
state!(generic G Cpu<G> { d, a, pc, start, usp, isp, msp, f, imask, s, m, t1, t0, vbr, sfc, dfc, cacr, caar, mmu, m040, fpu, icache, dcache, hold_addr, hold, code_line, code_at, operand, overlap, tail, ends, cold, pipe, undo, undo_n, f_start, log, log_n, replay_n, next_replay, saved, next_token, changed_flow, stopped, halted, nmi_seen, instructions; skip why });
