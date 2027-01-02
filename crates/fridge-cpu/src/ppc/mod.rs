//! PowerPC 601, with room for the 603 and 604.
//!
//! An interpreter. Memory goes straight to the host's through small tables of
//! translated pages; everything else goes over the [`PpcBus`]. Time follows a
//! simple model of the 601: one integer instruction in a clock, beside which
//! branches cost nothing and floating-point instructions run by themselves,
//! until somebody waits for a result. The cache is there only for its delays:
//! data is always in memory.

mod exec;
pub mod float;
mod mmu;

use crate::state;
use float::Op;

/// What is at a physical page of 4 KB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    /// A place in `memory`.
    Ram(u32),
    Rom(u32),
    Device,
}

pub trait PpcBus {
    /// RAM and ROM in one piece.
    fn memory(&mut self) -> &mut [u8];
    fn page(&self, addr: u32) -> Page;
    /// 1, 2 or 4 bytes of a device, which takes its time by itself.
    fn read(&mut self, addr: u32, size: u32) -> u32;
    fn write(&mut self, addr: u32, size: u32, v: u32);
    /// After an access to a device: memory is somewhere else now.
    fn take_moved(&mut self) -> bool;
    fn now(&self) -> u64;
    /// The processor was busy.
    fn pass(&mut self, clocks: u64);
    /// For how many clocks it can go on by itself, before `until` or something else
    /// happens. At least 1.
    fn free(&self, until: u64) -> u64;
    /// Clocks that the processor waits for a line of its cache, and for a single
    /// access to memory.
    fn line_time(&self, rom: bool, write_back: bool) -> u64;
    fn single_time(&self, rom: bool, write: bool) -> u64;
    fn interrupt(&self) -> bool;
    /// Ticks of the clock that drives the decrementer, and when one comes.
    fn ticks(&self) -> u64;
    fn tick_at(&self, tick: u64) -> u64;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    P601,
    P603,
    P604,
}

/// An exception was taken, so the instruction is over.
#[derive(Debug)]
pub struct Taken;
type Run<T> = Result<T, Taken>;

pub mod msr {
    pub const DR: u32 = 0x10;
    pub const IR: u32 = 0x20;
    pub const IP: u32 = 0x40;
    pub const FE1: u32 = 0x100;
    pub const SE: u32 = 0x400;
    pub const FE0: u32 = 0x800;
    pub const ME: u32 = 0x1000;
    pub const FP: u32 = 0x2000;
    pub const PR: u32 = 0x4000;
    pub const EE: u32 = 0x8000;
}
pub mod xer {
    pub const CA: u32 = 1 << 29;
    pub const OV: u32 = 1 << 30;
    pub const SO: u32 = 1 << 31;
}
pub mod spr {
    pub const MQ: usize = 0;
    pub const DSISR: usize = 18;
    pub const DAR: usize = 19;
    pub const SDR1: usize = 25;
    pub const SRR0: usize = 26;
    pub const SRR1: usize = 27;
    pub const SPRG0: usize = 272;
    pub const PVR: usize = 287;
    pub const BATS: usize = 528;
    pub const HID0: usize = 1008;
}
/// Reasons for a program exception.
mod why {
    pub const FLOAT: u32 = 0x10_0000;
    pub const ILLEGAL: u32 = 0x8_0000;
    pub const PRIVILEGED: u32 = 0x4_0000;
    pub const TRAP: u32 = 0x2_0000;
}

const FETCH: usize = 0;
const READ: usize = 1;
const WRITE: usize = 2;
const TLB: usize = 256;

/// Pages that were found already, for one kind of access.
#[derive(Clone, Copy)]
struct Entry {
    /// The page's address, and below it `context`. 0 is never in use.
    tag: u32,
    /// Its place in memory, and below it the flags.
    at: u32,
}
crate::state!(Entry { tag, at });
/// Not in the processor's cache.
const INHIBITED: u32 = 1;
const ROM: u32 = 2;

/// 32 KB, 8 ways of 64 lines. A line has two halves that come separately.
#[derive(Clone)]
struct Cache {
    /// Address / 64 and two bits each for what is there and what has changed.
    /// The last one used comes first.
    lines: [[u32; 8]; 64],
}
const HERE: u32 = 1;
const CHANGED: u32 = 4;

pub struct Ppc {
    pub kind: Kind,
    pub pc: u32,
    next: u32,
    pub gpr: [u32; 32],
    pub fpr: [u64; 32],
    pub cr: u32,
    pub lr: u32,
    pub ctr: u32,
    pub xer: u32,
    pub msr: u32,
    fpscr: u32,
    /// The last operation whose rounding flags are not in the FPSCR yet.
    last: Option<(Op, bool, [u64; 3])>,
    /// Nothing asks for more than the host's own floating point.
    plain_floats: bool,
    pub sr: [u32; 16],
    pub sprs: [u32; 1024],
    /// Time base, or nanoseconds on a 601, at a tick.
    time: (u64, u64),
    /// The decrementer at a tick.
    dec: (u32, u64),
    dec_pending: bool,
    /// The clock when the decrementer runs out.
    alarm: u64,
    reserved: bool,

    tlb: [[Entry; TLB]; 3],
    generation: u32,
    /// Below the tags of pages for instructions and data.
    context: [u32; 2],
    /// The 32 bytes that instructions come from: address / 32, and the instructions.
    line: u32,
    code: [u32; 8],

    cache: Cache,
    /// The processor's own clocks, which an accelerated Mac makes shorter.
    clock: u64,
    /// Up to where the bus knows about it, and where to look around again.
    passed: u64,
    limit: u64,
    /// A loaded register can't be used at once.
    loaded: (u32, u64),
    cr_ready: u64,
    link_ready: u64,
    float_free: u64,
    float_ready: [u64; 32],

    pub instructions: u64,
}

impl Ppc {
    pub fn new(kind: Kind) -> Self {
        let mut sprs = [0; 1024];
        sprs[spr::PVR] = match kind {
            Kind::P601 => 0x0001_0001,
            Kind::P603 => 0x0003_0001,
            Kind::P604 => 0x0004_0303,
        };
        let mut c = Self {
            kind,
            pc: 0,
            next: 0,
            gpr: [0; 32],
            fpr: [0; 32],
            cr: 0,
            lr: 0,
            ctr: 0,
            xer: 0,
            msr: 0,
            fpscr: 0,
            last: None,
            plain_floats: false,
            sr: [0; 16],
            sprs,
            time: (0, 0),
            dec: (u32::MAX, 0),
            dec_pending: false,
            alarm: 0,
            reserved: false,
            tlb: [[Entry { tag: 0, at: 0 }; TLB]; 3],
            generation: 1,
            context: [0; 2],
            line: u32::MAX,
            code: [0; 8],
            cache: Cache { lines: [[0; 8]; 64] },
            clock: 0,
            passed: 0,
            limit: 0,
            loaded: (0, 0),
            cr_ready: 0,
            link_ready: 0,
            float_free: 0,
            float_ready: [0; 32],
            instructions: 0,
        };
        c.reset();
        c
    }
    pub fn reset(&mut self) {
        self.set_msr(msr::IP | if self.kind == Kind::P601 { msr::ME } else { 0 });
        self.pc = 0xfff0_0100;
        self.sprs[spr::BATS..spr::BATS + 16].fill(0);
        self.sprs[spr::HID0] = if self.kind == Kind::P601 { 0x8001_0080 } else { 0 };
        self.reserved = false;
        self.dec_pending = false;
        self.alarm = 0;
        self.cache.lines = [[0; 8]; 64];
        self.forget_pages();
    }
    fn is_601(&self) -> bool {
        self.kind == Kind::P601
    }

    // ---- exceptions ---------------------------------------------------------------

    fn set_msr(&mut self, v: u32) {
        self.limit = 0;
        self.msr = v & if self.is_601() { 0xff70 } else { 0x5_ff73 };
        self.new_context();
    }
    #[cold]
    #[inline(never)]
    fn exception(&mut self, vector: u32, back: u32, reason: u32) -> Taken {
        self.sprs[spr::SRR0] = back;
        self.sprs[spr::SRR1] = self.msr & 0xffff | reason;
        let base = if self.msr & msr::IP != 0 { 0xfff0_0000 } else { 0 };
        self.set_msr(self.msr & if vector == 0x200 { msr::IP } else { msr::IP | msr::ME | 0x1_0000 });
        self.pc = base | vector;
        self.clock += 12;
        Taken
    }
    fn program(&mut self, reason: u32) -> Taken {
        self.exception(0x700, self.pc, reason)
    }
    fn illegal(&mut self) -> Taken {
        self.program(why::ILLEGAL)
    }
    fn supervisor(&mut self) -> Run<()> {
        if self.msr & msr::PR != 0 {
            return Err(self.program(why::PRIVILEGED));
        }
        Ok(())
    }
    fn floats(&mut self) -> Run<()> {
        if self.msr & msr::FP == 0 {
            return Err(self.exception(0x800, self.pc, 0));
        }
        Ok(())
    }
    /// The DSISR says which instruction it was.
    fn misaligned(&mut self, op: u32, addr: u32) -> Taken {
        let form = if op >> 26 == 31 {
            op << 14 & 0x1_8000 | op << 8 & 0x4000 | op << 3 & 0x3c00
        } else {
            op >> 12 & 0x4000 | op >> 17 & 0x3c00
        };
        self.sprs[spr::DSISR] = form | op >> 16 & 0x3ff;
        self.sprs[spr::DAR] = addr;
        self.exception(0x600, self.pc, 0)
    }

    // ---- decrementer and clock ------------------------------------------------------

    fn tick_size(&self) -> u32 {
        if self.is_601() {
            128
        } else {
            1
        }
    }
    fn dec_value(&self, b: &impl PpcBus) -> u32 {
        self.dec.0.wrapping_sub((b.ticks() - self.dec.1).wrapping_mul(self.tick_size() as u64) as u32)
    }
    fn set_dec(&mut self, v: u32, b: &impl PpcBus) {
        let v = if self.is_601() { v & !127 } else { v };
        let old = self.dec_value(b);
        if !old & v >> 31 != 0 {
            self.dec_pending = true;
        }
        self.dec = (v, b.ticks());
        self.set_alarm(b);
    }
    fn set_alarm(&mut self, b: &impl PpcBus) {
        let left = (self.dec_value(b) as u64 + 1).div_ceil(self.tick_size() as u64);
        self.alarm = b.tick_at(b.ticks() + left);
    }
    #[cold]
    #[inline(never)]
    fn alarm_rings(&mut self, b: &impl PpcBus) {
        if self.dec_value(b) >> 31 != 0 && self.alarm != 0 {
            self.dec_pending = true;
        }
        self.set_alarm(b);
    }
    fn time_value(&self, b: &impl PpcBus) -> u64 {
        self.time.0 + (b.ticks() - self.time.1) * self.tick_size() as u64
    }
    fn set_time(&mut self, v: u64, b: &impl PpcBus) {
        self.time = (v, b.ticks());
    }

    // ---- running ----------------------------------------------------------------------

    /// One instruction.
    pub fn step<B: PpcBus>(&mut self, b: &mut B) {
        self.look_around(b);
        let tracing = self.msr & msr::SE != 0;
        if self.one(b) && tracing && self.msr & msr::SE != 0 {
            self.traced();
        }
        self.tell_time(b);
    }
    /// Instructions until something happens outside of the processor.
    pub fn run_free<B: PpcBus>(&mut self, b: &mut B) {
        if self.msr & msr::SE != 0 {
            return self.step(b);
        }
        self.look_around(b);
        self.limit = self.clock + b.free(self.alarm);
        while self.clock < self.limit {
            self.one(b);
        }
        self.tell_time(b);
    }
    #[inline]
    fn look_around<B: PpcBus>(&mut self, b: &mut B) {
        if b.now() >= self.alarm {
            self.alarm_rings(b);
        }
        if self.msr & msr::EE != 0 && (b.interrupt() | self.dec_pending) {
            self.interrupted(b);
        }
    }
    /// False if it was not done, or is none to be traced.
    #[inline(always)]
    fn one<B: PpcBus>(&mut self, b: &mut B) -> bool {
        self.instructions += 1;
        let Ok(op) = self.fetch(b) else { return false };
        self.next = self.pc.wrapping_add(4);
        if self.run(b, op).is_err() {
            return false;
        }
        self.pc = self.next;
        op >> 26 != 19
    }
    /// Before the processor asks the bus for anything: it has to know the time.
    /// The answer can matter at once, so `run_free` ends.
    fn tell_time<B: PpcBus>(&mut self, b: &mut B) {
        b.pass(self.clock - self.passed);
        self.passed = self.clock;
        self.limit = 0;
    }
    #[cold]
    #[inline(never)]
    fn interrupted(&mut self, b: &impl PpcBus) {
        if b.interrupt() {
            self.exception(0x500, self.pc, 0);
        } else {
            self.dec_pending = false;
            self.exception(0x900, self.pc, 0);
        }
    }
    #[cold]
    #[inline(never)]
    fn traced(&mut self) {
        let vector = if self.is_601() { 0x2000 } else { 0xd00 };
        self.exception(vector, self.pc, 0);
    }

    // ---- delays -----------------------------------------------------------------------

    /// An access to cached memory.
    #[inline(always)]
    fn touch<B: PpcBus>(&mut self, b: &B, at: u32, flags: u32, write: bool) {
        let (tag, half) = (at >> 6 << 4, at >> 5 & 1);
        let first = &mut self.cache.lines[(at >> 6 & 63) as usize][0];
        let want = HERE << half;
        if *first & (!15 | want) == tag | want && flags & INHIBITED == 0 {
            *first |= (write as u32 * CHANGED) << half;
            return;
        }
        self.touch_others(b, at, flags, write);
    }
    #[inline(never)]
    fn touch_others<B: PpcBus>(&mut self, b: &B, at: u32, flags: u32, write: bool) {
        if flags & INHIBITED != 0 {
            self.clock += b.single_time(flags & ROM != 0, write);
            return;
        }
        let (tag, half) = (at >> 6 << 4, at >> 5 & 1);
        let set = &mut self.cache.lines[(at >> 6 & 63) as usize];
        let way = set.iter().position(|l| l & !15 == tag && l & 3 != 0);
        let mut line = set[way.unwrap_or(7)];
        let mut dirty = false;
        if way.is_none() {
            dirty = line & (3 * CHANGED) != 0;
            line = tag;
        }
        set.copy_within(0..way.unwrap_or(7), 1);
        let hit = line & HERE << half != 0;
        set[0] = line | (HERE | write as u32 * CHANGED) << half;
        if !hit {
            self.clock += b.line_time(flags & ROM != 0, dirty);
        }
    }
    /// Wait for the register of the load just before.
    #[inline(always)]
    fn need(&mut self, reg: u32) {
        if self.loaded.1 > self.clock && reg == self.loaded.0 {
            self.clock = self.loaded.1;
        }
    }
}

// With the cache and the pages, because they decide how long things take.
impl state::State for Ppc {
    fn save(&self, out: &mut Vec<u8>) {
        let last = self.last.map(|(op, single, v)| (op as u8, single, v));
        let last = last.unwrap_or((0xff, false, [0; 3]));
        (self.pc, self.cr, self.lr, self.ctr).save(out);
        (self.xer, self.msr, self.fpscr, self.reserved).save(out);
        (self.gpr, self.fpr, self.sr, self.sprs).save(out);
        (self.time, self.dec, self.dec_pending, self.alarm).save(out);
        (last, self.instructions).save(out);
        (self.cache.lines, self.clock, self.passed).save(out);
        (self.loaded, self.cr_ready, self.link_ready).save(out);
        (self.float_free, self.float_ready).save(out);
        (self.tlb, self.generation, self.line, self.code).save(out);
    }
    fn load(&mut self, from: &mut state::Reader) -> state::Loaded {
        let mut a = (0u32, 0u32, 0u32, 0u32);
        a.load(from)?;
        (self.pc, self.cr, self.lr, self.ctr) = a;
        let mut a = (0u32, 0u32, 0u32, false);
        a.load(from)?;
        let msr;
        (self.xer, msr, self.fpscr, self.reserved) = a;
        self.gpr.load(from)?;
        self.fpr.load(from)?;
        self.sr.load(from)?;
        self.sprs.load(from)?;
        self.time.load(from)?;
        self.dec.load(from)?;
        self.dec_pending.load(from)?;
        self.alarm.load(from)?;
        let mut last = (0u8, false, [0u64; 3]);
        last.load(from)?;
        self.instructions.load(from)?;
        self.cache.lines.load(from)?;
        self.clock.load(from)?;
        self.passed.load(from)?;
        self.loaded.load(from)?;
        self.cr_ready.load(from)?;
        self.link_ready.load(from)?;
        self.float_free.load(from)?;
        self.float_ready.load(from)?;
        self.last = (last.0 != 0xff).then(|| (exec::OPS[last.0 as usize % 9], last.1, last.2));
        self.tlb.load(from)?;
        self.generation.load(from)?;
        self.set_msr(msr);
        self.status_changed();
        self.line.load(from)?;
        self.code.load(from)
    }
}

/// State of the processor that saved states leave out would change the timing
/// after loading, but nothing that a program sees.
#[cfg(test)]
mod tests;
