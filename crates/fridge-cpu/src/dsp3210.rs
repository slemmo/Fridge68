//! AT&T DSP3210, the signal processor of the 840AV.
//!
//! It has an integer half (22 registers, delayed branches) and a floating
//! point half that multiplies and adds once per instruction. The numbers are
//! not IEEE: a 24-bit two's complement mantissa above an 8-bit exponent, with
//! 8 more bits in the four accumulators. All of it is done in integers here.
//!
//! Programs count on the delays of the floating point pipeline, so they are
//! part of the behaviour: a stored result can be read by the fourth
//! instruction after it, the multiplier sees accumulators as they were three
//! instructions ago, and conditions test the flags of four instructions ago.
//!
//! One instruction takes four clocks. Slower outside memory is not counted.
//! Left out: serial port and its DMA, which the 840AV does not connect, and
//! little-endian memory.

use crate::state;
use crate::{BusError, BusResult};
use std::collections::VecDeque;

/// Memory outside of the chip. Addresses are aligned to the size.
pub trait DspBus {
    fn read(&mut self, addr: u32, size: u32) -> BusResult<u32>;
    fn write(&mut self, addr: u32, size: u32, v: u32) -> BusResult<()>;
}

// Flags in `ps`.
const N: u16 = 1;
const Z: u16 = 2;
const V: u16 = 4;
const C: u16 = 8;
const AN: u16 = 0x10;
const AZ: u16 = 0x20;
const AU: u16 = 0x40;
const AV: u16 = 0x80;
const DAU: u16 = 0xf0;

// Codes of special registers.
const PC: usize = 15;
const MINUS: usize = 22;
const PLUS: usize = 23;
const TRACE: usize = 24;
const SP: usize = 25;
const VECTORS: usize = 26;
const PCSH: usize = 30;

const TIMER: u32 = 9;
const EXT1: u32 = 15;

/// How long the external interrupt line stays low, in instructions. Apple's
/// kernel looks at the line itself, and must neither miss it nor see it twice.
const PULSE: u64 = 4;

/// Mantissa with 31 fraction bits and the exponent with a bias of 128. From 1
/// up to 2, or from -2 up to but not -1. Zero has the exponent 0.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Acc {
    m: i64,
    e: i32,
}
const ZERO: Acc = Acc { m: 0, e: 0 };
const MOST: i64 = (1 << 32) - 1;
const LEAST: i64 = -(1 << 32);

/// Shift a mantissa so that its leading bit is at `bit`, and correct the
/// exponent. Bits that do not fit are cut off.
fn normal(m: i64, e: i32, bit: u32) -> (i64, i32) {
    if m == 0 {
        return (0, 0);
    }
    let top = 64 - (if m < 0 { !m } else { m }).leading_zeros() as i32;
    let by = top - 1 - bit as i32;
    (if by > 0 { m >> by } else { m << -by }, e + by)
}
/// The 24 bits of a mantissa, with the one that is not stored.
fn mantissa(w: u32) -> i64 {
    ((w >> 8 ^ 0x80_0000) as i64) - ((w >> 31) as i64) * (1 << 24)
}

impl Acc {
    fn from_word(w: u32) -> Self {
        match w & 0xff {
            0 => ZERO,
            e => Self { m: mantissa(w) << 8, e: e as i32 },
        }
    }
    fn word(self) -> u32 {
        if self.e == 0 {
            return 0;
        }
        ((self.m >> 8) as u32 ^ 0x80_0000) << 8 | self.e as u32 & 0xff
    }
    fn negative(self) -> Self {
        let (m, e) = normal(-self.m, self.e, 31);
        Self { m, e }
    }
    fn from_int(v: i64) -> Self {
        let (m, e) = normal(v, 128 + 31, 31);
        Self { m, e }
    }
    /// The bits where integers are kept: mantissa and guard bits.
    fn lane(self) -> u32 {
        if self.e == 0 {
            0
        } else {
            self.m as u32 ^ 0x8000_0000
        }
    }
    /// The exponent is "unpredictable" then, but must not be that of zero.
    fn from_lane(v: u32, e: i32) -> Self {
        Self { m: v as i32 as i64 + if (v as i32) < 0 { i32::MIN as i64 } else { 1 << 31 }, e: e.max(1) }
    }
    fn round(self) -> Self {
        let (m, e) = normal((self.m + 0x80) & !0xff, self.e, 31);
        Self { m, e }
    }
    /// Rounded as `mode` says and limited to a range.
    fn int(self, mode: u8, least: i64, most: i64) -> i64 {
        if self.e == 0 {
            return 0;
        }
        let up = 128 + 31 - self.e;
        let v = match (mode, up) {
            (_, ..=0) => return if self.m < 0 { least } else { most },
            (_, 63..) => return if mode == 1 && self.m < 0 { (-1).max(least) } else { 0 },
            (1, _) => self.m >> up,
            (3, _) => self.m / (1 << up),
            _ => (self.m + (1 << (up - 1))) >> up,
        };
        v.clamp(least, most)
    }
}

/// `s + x * y`. The mantissas get 60 fraction bits meanwhile.
fn multiply_add(s: Acc, x: u32, y: u32, minus: bool) -> Acc {
    let (ex, ey) = ((x & 0xff) as i32, (y & 0xff) as i32);
    let mut p = if ex == 0 || ey == 0 { 0 } else { (mantissa(x) * mantissa(y)) << 13 };
    if minus {
        p = -p;
    }
    let (s, es, ep) = (s.m << 28, s.e, ex + ey - 128);
    let down = |v: i64, by: i32| v >> by.min(63);
    let (m, e) = match (s, p) {
        (_, 0) => (s, es),
        (0, _) => (p, ep),
        _ if es >= ep => (s + down(p, es - ep), es),
        _ => (p + down(s, ep - es), ep),
    };
    let (m, e) = normal(m, e + (31 - 59), 31);
    Acc { m, e }
}

/// Telephone sound, twice its value.
fn expand(code: u8, a_law: bool) -> i64 {
    let c = if a_law { code ^ 0xd5 } else { !code };
    let (m, n) = ((c & 15) as i64, c >> 4 & 7);
    let v = match (a_law, n) {
        (false, _) => ((33 + 2 * m) << n) - 33,
        (true, 0) => 2 + 4 * m,
        (true, _) => (33 + 2 * m) << n,
    };
    if c & 0x80 != 0 {
        -v
    } else {
        v
    }
}

/// What happened during the last instructions and is not visible yet.
#[derive(Clone, Default)]
struct Pipe {
    /// Instructions so far.
    time: u64,
    /// For an accumulator and the flags: when they changed, and from what.
    accs: [(u64, usize, Acc); 4],
    flags: [(u64, u16); 4],
    stores: VecDeque<(u64, u32, u32, u32)>,
}

#[derive(Clone, Copy, Default)]
struct Loop {
    first: u32,
    last: u32,
    /// How often it starts again.
    again: u32,
    active: bool,
    locked: bool,
}

/// Kept by the chip during an interrupt.
#[derive(Clone, Default)]
struct Shadow {
    a: [Acc; 4],
    ps: u16,
    dauc: u8,
    ctr: u8,
    repeat: Loop,
    pipe: Pipe,
    /// The next instruction, which was already read, and its address.
    word: u32,
    at: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Level {
    #[default]
    Base,
    Interrupt,
    Error(bool),
    Dead,
}

/// Where the floating point half found an operand.
#[derive(Clone, Copy)]
struct Operand {
    /// Pointer register and address, if it was in memory.
    at: Option<(usize, u32)>,
    /// The accumulator, if it was in one.
    acc: usize,
    word: u32,
}

pub struct Dsp3210 {
    /// By their code in instructions, so with gaps.
    r: [u32; 32],
    pc: u32,
    next: u32,
    a: [Acc; 4],
    ps: u16,
    emr: u16,
    pcw: u16,
    dauc: u8,
    ctr: u8,
    repeat: Loop,
    pipe: Pipe,
    level: Level,
    shadow: Shadow,
    replay: Option<u32>,
    waiting: bool,
    /// No interrupt before the next instruction.
    hold: bool,
    /// Interrupts that wait, one bit for each vector.
    requests: u16,

    /// Boot ROM, registers and memory on the chip.
    chip: Box<[u8; 0x1_0000]>,
    /// Instructions and pauses since the start.
    cycles: u64,
    timer_end: u64,
    timer: u32,
    line_low_until: u64,
    outputs: u8,
    /// Pin 0 of the bit port has changed: the board's doorbell.
    pub rang: bool,
    pub in_reset: bool,
    /// Instructions done.
    pub count: u64,
}

impl Default for Dsp3210 {
    fn default() -> Self {
        Self::new()
    }
}

/// An error that ends the instruction: its vector.
#[derive(Debug)]
struct Abort(u32);
impl From<BusError> for Abort {
    fn from(_: BusError) -> Self {
        Abort(1)
    }
}

fn extend(size: u32, w: u32, v: u32) -> u32 {
    match (w, size) {
        (1, _) => v as i8 as u32,
        (3, _) => v as i16 as u32,
        (4, _) => v << 8,
        _ => v,
    }
}
/// The kinds of moves: bytes for each.
fn move_size(w: u32) -> u32 {
    match w {
        0 | 1 | 4 => 1,
        2 | 3 => 2,
        _ => 4,
    }
}

impl Dsp3210 {
    pub fn new() -> Self {
        Self {
            r: [0; 32],
            pc: 0,
            next: 4,
            a: [ZERO; 4],
            ps: 0,
            emr: 0,
            pcw: 0x38f,
            dauc: 0,
            ctr: 0,
            repeat: Loop::default(),
            pipe: Pipe { time: 16, ..Default::default() },
            level: Level::Base,
            shadow: Shadow::default(),
            replay: None,
            waiting: false,
            hold: false,
            requests: 0,
            chip: vec![0; 0x1_0000].into_boxed_slice().try_into().unwrap(),
            cycles: 0,
            timer_end: u64::MAX,
            timer: u32::MAX,
            line_low_until: 0,
            outputs: 0,
            rang: false,
            in_reset: true,
            count: 0,
        }
    }
    /// Hold it in reset, or let it go. It begins at address 0.
    pub fn reset(&mut self, hold: bool) {
        if hold {
            *self = Self { cycles: self.cycles, count: self.count, ..Self::new() };
        }
        self.in_reset = hold;
    }
    /// A short pulse on the second interrupt line. Says if the last one is
    /// still unanswered.
    pub fn pulse(&mut self) -> bool {
        self.line_low_until = self.cycles + PULSE;
        let late = self.requests & 1 << EXT1 != 0;
        self.requests |= 1 << EXT1;
        late
    }
    /// How many instruction times until it has something to do.
    pub fn idle_for(&self) -> u64 {
        if self.in_reset || self.level == Level::Dead {
            u64::MAX
        } else if self.waiting && self.requests & self.emr == 0 {
            self.timer_end.saturating_sub(self.cycles)
        } else {
            0
        }
    }
    pub fn describe(&self) -> String {
        let Self { pc, ps, emr, pcw, level, waiting, in_reset, count, requests, .. } = self;
        format!("pc {pc:08x} ps {ps:04x} emr {emr:04x} pcw {pcw:04x} {level:?} waiting {waiting} reset {in_reset} requests {requests:04x} instructions {count}\nr {:08x?}", self.r)
    }

    /// Instruction times since it was made.
    pub fn time(&self) -> u64 {
        self.cycles
    }
    pub fn run_until(&mut self, end: u64, bus: &mut impl DspBus) {
        while self.cycles < end {
            match self.idle_for() {
                0 => self.step(bus),
                idle => {
                    self.settle(bus);
                    self.cycles = end.min(self.cycles.saturating_add(idle));
                }
            }
            if self.cycles >= self.timer_end {
                self.requests |= 1 << TIMER;
                let reload = self.chip[0x413] & 2 != 0;
                self.timer_end = if reload { self.timer_end + self.period() } else { u64::MAX };
                self.timer = if reload { self.timer } else { 0 };
            }
        }
    }

    // ---- memory -------------------------------------------------------------------------

    fn window(&self) -> u32 {
        if self.pcw & 0x400 != 0 {
            0
        } else {
            0x5003
        }
    }
    /// An aligned address, or the error if that is wanted.
    fn aligned(&self, addr: u32, size: u32) -> Result<u32, Abort> {
        if addr & (size - 1) != 0 && self.emr & 0x10 != 0 {
            return Err(Abort(4));
        }
        Ok(addr & !(size - 1))
    }
    fn fetch(&mut self, addr: u32, size: u32, bus: &mut impl DspBus) -> Result<u32, Abort> {
        if addr >> 16 != self.window() {
            return Ok(bus.read(addr, size)?);
        }
        let i = addr as usize & 0xffff;
        if (0x414..0x420).contains(&i) {
            let word = match i >> 2 {
                0x105 => self.count_left(),
                0x107 => {
                    let direction = self.chip[0x41b];
                    let bit = |n: u32| {
                        let out = (self.outputs >> n & 1) as u32;
                        (out << 1 | out & (direction >> n & 1) as u32) << (2 * n)
                    };
                    (0..8).map(bit).sum()
                }
                _ => u32::from_be_bytes(self.chip[i & !3..][..4].try_into().unwrap()),
            };
            return Ok(word >> (8 * (4 - (addr & 3) - size)) & u32::MAX >> (32 - 8 * size));
        }
        Ok(self.chip[i..i + size as usize].iter().fold(0, |v, &b| v << 8 | b as u32))
    }
    fn read(&mut self, addr: u32, size: u32, bus: &mut impl DspBus) -> Result<u32, Abort> {
        let addr = self.aligned(addr, size)?;
        self.fetch(addr, size, bus)
    }
    fn put(&mut self, addr: u32, size: u32, v: u32, bus: &mut impl DspBus) -> Result<(), Abort> {
        if addr >> 16 != self.window() {
            return Ok(bus.write(addr, size, v)?);
        }
        let i = addr as usize & 0xffff;
        let bytes = v.to_be_bytes();
        self.chip[i..i + size as usize].copy_from_slice(&bytes[4 - size as usize..]);
        let touched = |at: usize| i <= at && at < i + size as usize;
        if touched(0x413) {
            self.timer = self.timer_start(self.chip[0x413] & 1 != 0);
        } else if touched(0x417) {
            self.timer = v;
            self.timer_end = u64::MAX;
            self.timer_start(self.chip[0x413] & 1 != 0);
        } else if touched(0x41f) {
            let was = self.outputs;
            for n in 0..8 {
                match v >> (2 * n) & 3 {
                    0 => {}
                    1 => self.outputs &= !(1 << n),
                    2 => self.outputs |= 1 << n,
                    _ => self.outputs ^= 1 << n,
                }
            }
            self.rang |= (was ^ self.outputs) & 1 != 0;
        }
        Ok(())
    }
    /// A store of the integer half happens at once.
    fn write(&mut self, addr: u32, size: u32, v: u32, bus: &mut impl DspBus) -> Result<(), Abort> {
        let addr = self.aligned(addr, size)?;
        if self.pipe.stores.iter().any(|s| s.1 < addr + size && addr < s.1 + s.2) {
            self.settle(bus);
        }
        self.put(addr, size, v, bus)
    }
    /// Stores of the floating point half become visible.
    fn settle(&mut self, bus: &mut impl DspBus) {
        while let Some((_, addr, size, v)) = self.pipe.stores.pop_front() {
            let _ = self.put(addr, size, v, bus);
        }
    }

    // The timer counts instruction times, or half of them.
    fn halves(&self) -> bool {
        self.chip[0x413] >> 5 == 0
    }
    fn period(&self) -> u64 {
        let n = self.timer as u64 + 1;
        if self.halves() {
            n.div_ceil(2)
        } else {
            n
        }
    }
    fn count_left(&self) -> u32 {
        if self.timer_end == u64::MAX {
            return self.timer;
        }
        let n = self.timer_end.saturating_sub(self.cycles + 1);
        (if self.halves() { 2 * n } else { n }) as u32
    }
    /// The value that it begins with stays.
    fn timer_start(&mut self, go: bool) -> u32 {
        if !go {
            let left = self.count_left();
            self.timer_end = u64::MAX;
            return left;
        }
        if self.timer_end == u64::MAX {
            self.timer_end = self.cycles + self.period();
        }
        self.timer
    }

    // ---- interrupts and errors -------------------------------------------------------------

    fn jump(&mut self, to: u32) {
        (self.pc, self.next) = (to, to.wrapping_add(4));
    }
    fn interrupt(&mut self, bus: &mut impl DspBus) -> Result<(), Abort> {
        let vector = (self.requests & self.emr).trailing_zeros();
        self.requests &= !(1 << vector);
        let (at, word) = (self.pc, self.fetch(self.pc, 4, bus)?);
        self.shadow = Shadow {
            a: self.a,
            ps: self.ps,
            dauc: self.dauc,
            ctr: self.ctr,
            repeat: self.repeat,
            pipe: self.pipe.clone(),
            word,
            at,
        };
        self.pipe.stores.clear();
        self.repeat.active = false;
        self.r[PCSH] = self.next;
        self.level = Level::Interrupt;
        self.jump(self.r[VECTORS].wrapping_add(8 * vector));
        self.cycles += 2;
        Ok(())
    }
    /// The instruction that was read before the interrupt runs first.
    fn interrupt_return(&mut self) {
        let s = std::mem::take(&mut self.shadow);
        (self.a, self.dauc, self.ctr) = (s.a, s.dauc, s.ctr);
        self.ps = s.ps;
        self.repeat = s.repeat;
        self.pipe = s.pipe;
        self.replay = Some(s.word);
        (self.pc, self.next) = (s.at, self.r[PCSH]);
        self.level = Level::Base;
    }
    fn error(&mut self, vector: u32, at: u32) {
        let maskable = (4..8).contains(&vector);
        match self.level {
            Level::Error(_) if maskable => return,
            Level::Error(false) => {
                self.level = Level::Dead;
                return;
            }
            _ => self.level = Level::Error(maskable),
        }
        self.repeat.active = false;
        self.replay = None;
        self.waiting = false;
        self.pcw &= !0x2000;
        self.chip[0x413] &= !1;
        self.timer = self.timer_start(false);
        self.r[TRACE] = at.wrapping_add(8);
        self.jump(self.r[VECTORS].wrapping_add(8 * vector));
    }

    // ---- one instruction -------------------------------------------------------------------

    fn step(&mut self, bus: &mut impl DspBus) {
        self.cycles += 1;
        self.count += 1;
        if self.waiting {
            // One instruction more, then the interrupt.
            self.waiting = false;
            self.hold = true;
        }
        let free =
            !std::mem::take(&mut self.hold) && self.replay.is_none() && !(self.repeat.active && self.repeat.locked);
        if free && self.level == Level::Base && self.requests & self.emr & 0xff00 != 0 {
            if let Err(Abort(v)) = self.interrupt(bus) {
                return self.error(v, self.pc);
            }
        }
        self.pipe.time += 1;
        while self.pipe.stores.front().is_some_and(|s| s.0 + 4 <= self.pipe.time) {
            let (_, addr, size, v) = self.pipe.stores.pop_front().unwrap();
            if let Err(Abort(v)) = self.put(addr, size, v, bus) {
                return self.error(v, self.pc);
            }
        }
        let at = self.pc;
        let word = match self.replay.take() {
            Some(w) => Ok(w),
            None => self.fetch(at & !3, 4, bus),
        };
        self.pc = self.next;
        self.next = self.pc.wrapping_add(4);
        if self.repeat.active && at == self.repeat.last {
            if self.repeat.again == 0 {
                self.repeat.active = false;
            } else {
                self.repeat.again -= 1;
                self.jump(self.repeat.first);
            }
        }
        if let Err(Abort(v)) = word.and_then(|w| self.execute(w, at, bus)) {
            self.error(v, at);
        }
    }

    /// A register as an operand. `at` is the address of the instruction.
    fn get(&self, code: usize, at: u32) -> u32 {
        match code {
            0 => 0,
            PC => at.wrapping_add(8),
            MINUS => u32::MAX,
            PLUS => 1,
            _ => self.r[code],
        }
    }
    fn set(&mut self, code: usize, v: u32) {
        if !matches!(code, 0 | PC | MINUS | PLUS) {
            self.r[code] = v;
        }
    }
    fn branch(&mut self, to: u32) {
        self.next = to;
        self.hold = true;
    }
    fn condition(&self, code: u32) -> bool {
        // The flags of the floating point half as they were.
        let now = self.pipe.time;
        let old = self.pipe.flags.iter().filter(|f| f.0 + 4 > now && f.0 != 0).min_by_key(|f| f.0);
        let ps = self.ps & !DAU | old.map_or(self.ps & DAU, |f| f.1);
        let is = |mask: u16| ps & mask != 0;
        let v = match code >> 1 {
            0 => true,
            1 => is(N),
            2 => is(Z),
            3 => is(V),
            4 => is(C),
            5 => is(N) != is(V),
            6 => is(Z) || is(N) != is(V),
            7 => is(C) || is(Z),
            8 => is(AU),
            9 => is(AN),
            10 => is(AZ),
            11 => is(AV),
            12 => is(AN) || is(AZ),
            // The serial port stands still, and the first line is never used.
            16 | 20 | 21 => false,
            17 | 22 => true,
            23 => self.cycles >= self.line_low_until,
            _ => return false,
        };
        v == (code & 1 != 0)
    }

    fn flags(&mut self, v: u32, overflow: bool, carry: bool) -> u32 {
        self.ps = self.ps & !0xf | (v >> 31) as u16 * N | (v == 0) as u16 * Z | overflow as u16 * V | carry as u16 * C;
        v
    }
    /// 16-bit work happens in the upper half, so that the flags are the same.
    fn sum(&mut self, a: u32, b: u32, carry: u32, short: bool) -> u32 {
        let (a, b, one) = if short { (a << 16, b << 16, carry << 16) } else { (a, b, carry) };
        let wide = a as u64 + b as u64 + one as u64;
        let v = wide as u32;
        self.flags(v, ((a ^ v) & (b ^ v)) >> 31 != 0, wide >> 32 != 0);
        if short {
            (v as i32 >> 16) as u32
        } else {
            v
        }
    }
    fn difference(&mut self, a: u32, b: u32, short: bool) -> u32 {
        let (a, b) = if short { (a << 16, b << 16) } else { (a, b) };
        let v = a.wrapping_sub(b);
        self.flags(v, ((a ^ b) & (a ^ v)) >> 31 != 0, a < b);
        if short {
            (v as i32 >> 16) as u32
        } else {
            v
        }
    }
    /// The result, unless there is only a comparison.
    fn alu(&mut self, f: u32, a: u32, b: u32, short: bool) -> Option<u32> {
        let cut = |v: u32| if short { v as i16 as u32 } else { v };
        let by = b & 31;
        let from = if short { a & 0xffff } else { a };
        let carry = (self.ps & C != 0) as u32;
        let v = match f {
            0 => return Some(self.sum(a, b, 0, short)),
            2 => return Some(self.difference(b, a, short)),
            3 => {
                let high = if short { 16 } else { 0 };
                let turn = |v: u32| (v << high).reverse_bits();
                let wide = turn(a << high >> high) as u64 + turn(b << high >> high) as u64;
                let v = (wide as u32 & u32::MAX >> high).reverse_bits();
                self.flags(v, false, wide >> (32 - high) != 0);
                return Some(if short { (v as i32 >> 16) as u32 } else { v });
            }
            4 => return Some(self.difference(a, b, short)),
            7 => {
                self.difference(a, b, short);
                return None;
            }
            9 => {
                let v = cut(from >> 1 | carry << if short { 15 } else { 31 });
                return Some(self.flags(v, false, a & 1 != 0));
            }
            11 => return Some(self.sum(a, a, carry, short)),
            1 | 12 => {
                // Not extended, unlike all others.
                let v = if f == 1 { from << by } else { from >> by };
                self.flags(cut(v), false, false);
                return Some(if short { v & 0xffff } else { v });
            }
            6 => cut(a & !b),
            8 => cut(a ^ b),
            10 => cut(a | b),
            13 => cut((cut(a) as i32 >> by) as u32),
            14 => cut(a & b),
            15 => {
                self.flags(cut(a & b), false, false);
                return None;
            }
            _ => return None,
        };
        Some(self.flags(v, false, false))
    }

    fn execute(&mut self, w: u32, at: u32, bus: &mut impl DspBus) -> Result<(), Abort> {
        let field = |low: u32| (w >> low & 31) as usize;
        let near = w as i16 as u32;
        let far = (w >> 21 & 0xff) << 16 | w & 0xffff;
        let link = at.wrapping_add(8);
        let short = w >> 31 == 0;
        match w >> 26 {
            0 | 1 | 2 | 0x0f | 0x16 | 0x17 | 0x22 => return Err(Abort(2)),
            0x03 => {
                let n = self.get(field(21), at);
                self.hold = true;
                if n as i32 >= 0 {
                    self.branch(self.get(field(16), at).wrapping_add(near));
                }
                self.set(field(21), n.wrapping_sub(1));
            }
            0x04 => {
                self.branch(self.get(field(16), at).wrapping_add(near));
                self.set(field(21), link);
            }
            0x05 | 0x25 => {
                let v = self.sum(self.get(field(16), at), near, 0, short);
                self.set(field(21), v);
            }
            0x06 | 0x26 => {
                let f = w >> 21 & 15;
                let d = field(16);
                if w >> 25 & 1 != 0 {
                    if let Some(v) = self.alu(f, self.get(d, at), near, short) {
                        self.set(d, v);
                    }
                } else if self.condition(w >> 5 & 63) {
                    let (s1, s2) = (field(11), field(0));
                    let mut b = self.get(s2, at);
                    if d == SP && s1 == SP && matches!(s2, MINUS | PLUS) {
                        b = b.wrapping_mul(4);
                        self.hold = true;
                    }
                    if let Some(v) = self.alu(f, self.get(s1, at), b, short) {
                        self.set(d, v);
                    }
                }
            }
            0x07 | 0x27 => self.moves(w, at, bus)?,
            0x08..=0x1d => self.multiply(w, bus)?,
            0x1e | 0x1f => self.special(w, bus)?,
            0x20 | 0x21 => {
                if w == 0x803e_0000 {
                    self.interrupt_return();
                    return Ok(());
                }
                self.hold = true;
                if self.condition(w >> 21 & 63) {
                    self.branch(self.get(field(16), at).wrapping_add(near));
                }
            }
            0x23 => {
                let count = if w >> 25 & 1 != 0 { self.get(field(0), at) } else { w };
                let more = if w >> 23 & 1 != 0 { 0 } else { w >> 11 & 127 };
                self.repeat = Loop {
                    first: self.pc,
                    last: self.pc.wrapping_add(4 * more),
                    again: count & 0x7ff,
                    active: true,
                    locked: w >> 24 & 1 != 0,
                };
            }
            0x24 => {
                let v = self.flags(self.get(field(16), at) | w << 16, false, false);
                self.set(field(21), v);
            }
            0x28..=0x2f => self.branch(self.get(field(16), at).wrapping_add(far)),
            0x30..=0x37 => self.set(field(16), far),
            _ => {
                self.set(field(16), link);
                self.branch(far);
            }
        }
        Ok(())
    }

    // ---- moves ---------------------------------------------------------------------------

    fn moves(&mut self, w: u32, at: u32, bus: &mut impl DspBus) -> Result<(), Abort> {
        let kind = w >> 21 & 7;
        let size = move_size(kind);
        let out = w >> 24 & 1 != 0;
        let h = (w >> 16 & 31) as usize;
        let special = w >> 25 & 1 != 0;
        let lane = |v: u32| if kind == 4 { v >> 8 } else { v };
        if w >> 31 != 0 && !special && w >> 10 & 1 != 0 {
            // Between the two kinds of registers.
            let io = w & 31;
            if out {
                self.set_io(io, size, lane(self.get(h, at)));
            } else {
                let v = self.io(io);
                self.loaded(h, kind, size, v);
            }
            return Ok(());
        }
        let addr = if w >> 31 == 0 {
            self.window() << 16 | w & 0xffff
        } else {
            let p = (w >> 11 & 31) as usize;
            let addr = self.get(p, at);
            let by = match (w & 31) as usize {
                MINUS => size.wrapping_neg(),
                PLUS => size,
                i => self.get(i, at),
            };
            self.set(p, addr.wrapping_add(by));
            addr
        };
        if out {
            let v = if special { self.io(h as u32) } else { lane(self.get(h, at)) };
            let mask = u32::MAX >> (32 - 8 * size);
            self.write(addr, size, v & mask, bus)
        } else {
            let v = self.read(addr, size, bus)?;
            if special {
                self.hold = true;
                self.set_io(h as u32, size, v);
            } else {
                self.loaded(h, kind, size, v);
            }
            Ok(())
        }
    }
    fn loaded(&mut self, h: usize, kind: u32, size: u32, v: u32) {
        let v = extend(size, kind, v & u32::MAX >> (32 - 8 * size));
        self.flags(v, false, false);
        self.set(h, v);
        self.hold = true;
    }
    fn io(&self, code: u32) -> u32 {
        match code {
            0 => self.ps as u32 | 0x1200 | ((self.cycles >= self.line_low_until) as u32) << 13,
            8 => self.emr as u32,
            12 => self.pcw as u32,
            14 => self.dauc as u32,
            15 => self.ctr as u32,
            _ => 0,
        }
    }
    fn set_io(&mut self, code: u32, size: u32, v: u32) {
        match code {
            0 => self.ps = self.ps & !0xf | v as u16 & 0xf,
            8 => {
                self.emr = v as u16;
                if v & 1 != 0 {
                    // Forgets a pulse that was not answered.
                    self.requests &= !(1 << EXT1);
                }
            }
            10 => match size {
                1 => self.level = Level::Base,
                2 => self.level = Level::Dead,
                _ => self.waiting = self.requests & self.emr == 0,
            },
            12 if self.pcw & 0x2000 == 0 => self.pcw = v as u16,
            14 => self.dauc = v as u8 & 0x7f,
            15 => self.ctr = v as u8 & 0x3f,
            _ => {}
        }
    }

    // ---- floating point ----------------------------------------------------------------------

    /// Fields are a pointer register and what happens to it afterwards.
    fn modify(&mut self, p: usize, how: u32, size: u32) {
        let by = match how {
            0 => 0,
            6 => size.wrapping_neg(),
            7 => size,
            i => self.r[16 + i as usize],
        };
        self.r[p] = self.r[p].wrapping_add(by);
    }
    /// `x` is the operand before, which this one can share its pointer with.
    fn operand(&mut self, f: u32, size: u32, x: Option<&Operand>, bus: &mut impl DspBus) -> Result<Operand, Abort> {
        let (p, how) = ((f >> 3 & 15) as usize, f & 7);
        let p = if p == 15 { x.and_then(|x| x.at).map_or(0, |a| a.0) } else { p };
        if p == 0 {
            let acc = how as usize & 3;
            return Ok(Operand { at: None, acc, word: self.a[acc].word() });
        }
        let addr = self.r[p];
        let word = self.read(addr, size, bus)?;
        self.modify(p, how, size);
        Ok(Operand { at: Some((p, addr)), acc: 0, word })
    }
    /// With all bits, as the adder gets it.
    fn whole(&self, o: &Operand) -> Acc {
        if o.at.is_some() {
            Acc::from_word(o.word)
        } else {
            self.a[o.acc]
        }
    }
    /// As the multiplier gets it.
    fn factor(&self, o: &Operand) -> u32 {
        if o.at.is_some() {
            o.word
        } else {
            self.before(o.acc)
        }
    }
    /// An accumulator three instructions ago.
    fn before(&self, acc: usize) -> u32 {
        let now = self.pipe.time;
        let old = self.pipe.accs.iter().filter(|c| c.1 == acc && c.0 + 3 > now && c.0 != 0).min_by_key(|c| c.0);
        old.map_or(self.a[acc], |c| c.2).word()
    }
    fn result(&mut self, acc: usize, v: Acc) {
        let t = self.pipe.time;
        self.pipe.accs[t as usize & 3] = (t, acc, self.a[acc]);
        self.a[acc] = v;
    }
    /// Limit a result, and set the flags for it.
    fn judge(&mut self, v: Acc) -> (Acc, bool) {
        let (v, flags) = match v {
            Acc { m: 0, .. } => (ZERO, AZ),
            Acc { m, e: 256.. } => (Acc { m: if m < 0 { LEAST } else { MOST }, e: 255 }, AV),
            Acc { e: ..=0, .. } => (ZERO, AU | AZ),
            _ => (v, 0),
        };
        let negative = v.m < 0;
        self.dau_flags(flags | negative as u16 * AN);
        self.ctr = self.ctr << 1 & 0x3f | negative as u8;
        (v, flags & (AV | AU) != 0 && self.emr & 0x20 != 0)
    }
    fn dau_flags(&mut self, flags: u16) {
        let t = self.pipe.time;
        self.pipe.flags[t as usize & 3] = (t, self.ps & DAU);
        self.ps = self.ps & !DAU | flags;
    }
    /// The third field: where a result goes. Its pointer can be that of `y`.
    fn store(&mut self, f: u32, y: &Operand, size: u32, v: Option<u32>) -> Result<(), Abort> {
        let (p, how) = ((f >> 3 & 15) as usize, f & 7);
        let (p, addr) = match (p, y.at) {
            (0, _) | (15, None) => return Ok(()),
            (15, Some(at)) => at,
            _ => (p, self.r[p]),
        };
        if let Some(v) = v {
            let addr = self.aligned(addr, size)?;
            self.pipe.stores.push_back((self.pipe.time, addr, size, v & u32::MAX >> (32 - 8 * size)));
        }
        self.modify(p, how, size);
        Ok(())
    }

    fn multiply(&mut self, w: u32, bus: &mut impl DspBus) -> Result<(), Abort> {
        const ONE: u32 = 0x80;
        let (form, m, n) = (w >> 29, w >> 26 & 7, (w >> 21 & 3) as usize);
        let x = self.operand(w >> 14 & 127, 4, None, bus)?;
        let y = self.operand(w >> 7 & 127, 4, Some(&x), bus)?;
        let (mut s, factor) = if form == 1 {
            let factor = match m {
                0..=3 => self.before(m as usize),
                4 => 0,
                _ => ONE,
            };
            (self.whole(&y), factor)
        } else {
            let s = match m {
                0..=3 => self.a[m as usize],
                4 => ZERO,
                _ => Acc::from_word(ONE),
            };
            (s, self.factor(&y))
        };
        if w >> 24 & 1 != 0 {
            s = s.negative();
        }
        let v = multiply_add(s, factor, self.factor(&x), w >> 23 & 1 != 0);
        let (v, bad) = self.judge(v);
        // Some forms pass the second operand on instead of the result.
        let passed = form == 2 || form == 1 && m == 6;
        self.store(w & 127, &y, 4, Some(if passed { y.word } else { v.word() }))?;
        self.result(n, v);
        if bad {
            Err(Abort(5))
        } else {
            Ok(())
        }
    }

    fn special(&mut self, w: u32, bus: &mut impl DspBus) -> Result<(), Abort> {
        let (g, n) = (w >> 23 & 15, (w >> 21 & 3) as usize);
        let y = self.operand(w >> 7 & 127, [4, 1, 2][(g == 0) as usize + 2 * (g == 2) as usize], None, bus)?;
        let v = self.whole(&y);
        // Integers sit at the top of an accumulator.
        let int = |bits: u32| {
            let w = if y.at.is_some() { y.word << (32 - bits) } else { v.lane() };
            (w as i32 >> (32 - bits)) as i64
        };
        let mode = self.dauc >> 4 & 3;
        let mode = if mode & 1 == 0 { 0 } else { mode };
        let mut error = None;
        let mut keep = false;
        let (result, size, out) = match g {
            0 => {
                let code = int(8) as u8;
                let half = |v: Acc| if v.e == 0 { v } else { Acc { e: v.e - 1, ..v } };
                let r = match self.dauc & 5 {
                    0 => half(Acc::from_int(expand(code, false))),
                    1 => half(Acc::from_int(expand(code, true))),
                    _ => Acc::from_int(code as i64),
                };
                let r = self.judge(r).0;
                (r, 4, r.word())
            }
            1 => {
                let code = if self.dauc & 8 != 0 {
                    v.int(mode, 0, 255) as u8
                } else {
                    let twice =
                        if v.e == 0 { v } else { Acc { e: v.e + 1, ..v } }.int(0, i32::MIN as i64, i32::MAX as i64);
                    let a_law = self.dauc & 2 != 0;
                    (0..=255).min_by_key(|&c| (expand(c, a_law) - twice).abs()).unwrap()
                };
                (Acc::from_lane((code as u32) << 24, v.e), 1, code as u32)
            }
            2 | 8 => {
                let r = self.judge(Acc::from_int(int(if g == 2 { 16 } else { 32 }))).0;
                (r, 4, r.word())
            }
            3 => {
                let i = v.int(mode, i16::MIN as i64, i16::MAX as i64) as u32;
                (Acc::from_lane(i << 16, v.e), 2, i)
            }
            9 => {
                let i = v.int(mode, i32::MIN as i64, i32::MAX as i64) as u32;
                (Acc::from_lane(i, v.e), 4, i)
            }
            4 => {
                let (r, bad) = self.judge(v.round());
                error = bad.then_some(5);
                (r, 4, r.word())
            }
            5..=7 => {
                let yes = match g {
                    5 => self.ps & AN != 0,
                    6 => self.ps & AZ != 0,
                    _ => self.ps & (AN | AZ) == 0,
                };
                keep = !yes && self.dauc & 0x40 != 0;
                let r = if yes { v } else { self.a[n] };
                (r, 4, r.word())
            }
            12 => (v, 4, to_ieee(v)),
            13 => {
                let (sign, e, f) = (y.word >> 31 != 0, (y.word >> 23 & 0xff) as i32, y.word & 0x7f_ffff);
                let m = (1 << 31 | (f as i64) << 8) * if sign { -1 } else { 1 };
                let r = match e {
                    0 => ZERO,
                    255 => Acc { m: if sign { LEAST } else { MOST }, e: 256 },
                    _ => {
                        let (m, e) = normal(m, e + 1, 31);
                        Acc { m, e }
                    }
                };
                let (r, bad) = self.judge(r);
                error = if e == 255 && f != 0 && self.emr & 0x40 != 0 { Some(6) } else { bad.then_some(5) };
                (r, 4, r.word())
            }
            14 => {
                let r = y.word ^ 0x7fff_ffff;
                (self.judge(Acc::from_word(r)).0, 4, r)
            }
            _ => return Ok(()),
        };
        self.store(w & 127, &y, size, (!keep).then_some(out))?;
        self.result(n, result);
        error.map_or(Ok(()), |v| Err(Abort(v)))
    }
}

fn to_ieee(v: Acc) -> u32 {
    if v.e == 0 {
        return 0;
    }
    // From 1 up to 2, or just 2.
    let (size, two) = (v.m.abs(), v.m == LEAST);
    let e = v.e - 1 + two as i32;
    let sign = (v.m < 0) as u32;
    let f = if two { 0 } else { (size >> 8) as u32 & 0x7f_ffff };
    match e {
        ..=0 => sign << 31,
        255.. => sign << 31 | 0x7f80_0000,
        _ => sign << 31 | (e as u32) << 23 | f,
    }
}

state!(Acc { m, e });
state!(Pipe { time, accs, flags, stores });
state!(Loop { first, last, again, active, locked });
state!(Shadow { a, ps, dauc, ctr, repeat, pipe, word, at });
state!(
    enum Level {
        Base,
        Interrupt,
        Error(x),
        Dead,
    }
);
state!(Dsp3210 {
    r,
    pc,
    next,
    a,
    ps,
    emr,
    pcw,
    dauc,
    ctr,
    repeat,
    pipe,
    level,
    shadow,
    replay,
    waiting,
    hold,
    requests,
    chip,
    cycles,
    timer_end,
    timer,
    line_low_until,
    outputs,
    rang,
    in_reset,
    count
});

#[cfg(test)]
mod tests {
    use super::*;

    struct Ram(Vec<u8>);
    impl DspBus for Ram {
        fn read(&mut self, addr: u32, size: u32) -> BusResult<u32> {
            let bytes = self.0.get(addr as usize..(addr + size) as usize).ok_or(BusError)?;
            Ok(bytes.iter().fold(0, |v, &b| v << 8 | b as u32))
        }
        fn write(&mut self, addr: u32, size: u32, v: u32) -> BusResult<()> {
            let to = self.0.get_mut(addr as usize..(addr + size) as usize).ok_or(BusError)?;
            to.copy_from_slice(&v.to_be_bytes()[4 - size as usize..]);
            Ok(())
        }
    }

    const NOP: u32 = 0x8000_0000;
    fn load(r: u32, v: u32) -> u32 {
        0xc000_0000 | (v >> 16 & 0xff) << 21 | r << 16 | v & 0xffff
    }
    /// Run a program from address 0.
    fn start(code: &[u32], data: &[(u32, u32)], slots: u64) -> (Dsp3210, Ram) {
        let mut ram = Ram(vec![0; 0x2000]);
        for (i, w) in code.iter().enumerate() {
            ram.write(4 * i as u32, 4, *w).unwrap();
        }
        data.iter().for_each(|&(a, v)| ram.write(a, 4, v).unwrap());
        let mut d = Dsp3210::new();
        d.reset(false);
        d.run_until(slots, &mut ram);
        (d, ram)
    }
    fn number(v: f64) -> Acc {
        let (mut m, mut e) = (v, 128);
        while v != 0. && !(1. ..2.).contains(&m) && !(-2. ..-1.).contains(&m) {
            (m, e) = if m.abs() < 1. || m == -1. { (m * 2., e - 1) } else { (m / 2., e + 1) };
        }
        if v == 0. {
            ZERO
        } else {
            Acc { m: (m * (1u64 << 31) as f64) as i64, e }
        }
    }

    #[test]
    fn numbers() {
        assert_eq!(number(1.).word(), 0x80);
        assert_eq!(number(-1.).word(), 0x8000_007f);
        for v in [1., -1., 2., -2., 0.75, -0.375, 100.5, -1000.] {
            let a = number(v);
            assert_eq!(Acc::from_word(a.word()), a, "{v}");
            assert_eq!(a.negative(), number(-v), "{v}");
            assert_eq!(f32::from_bits(to_ieee(a)) as f64, v);
            for w in [3., -3., 0.5, -1., 1.] {
                assert_eq!(multiply_add(a, number(w).word(), number(v).word(), false), number(v + w * v), "{v} {w}");
                assert_eq!(multiply_add(a, number(w).word(), number(v).word(), true), number(v - w * v), "{v} {w}");
            }
        }
        let int = |v: f64, mode| number(v).int(mode, -100, 100);
        assert_eq!([0, 1, 3].map(|m| int(-2.5, m)), [-2, -3, -2]);
        assert_eq!([0, 1, 3].map(|m| int(2.75, m)), [3, 2, 2]);
        assert_eq!([int(1e6, 0), int(-1e6, 1), int(-1e-9, 1), int(1e-9, 0)], [100, -100, -1, 0]);
        for v in [0, 1, -1, 12345, i32::MIN, i32::MAX] {
            let a = Acc::from_int(v as i64);
            assert_eq!(a.int(0, i32::MIN as i64, i32::MAX as i64), v as i64);
            assert_eq!(Acc::from_lane(v as u32, 5).lane(), v as u32);
        }
        assert_eq!((expand(0, false), expand(0x80, false), expand(0xff, false)), (-8031, 8031, 0));
    }

    #[test]
    fn a_jump_takes_one_instruction_along() {
        // goto $10 with r1 set in its shadow, then what is jumped over
        let (d, _) = start(&[0xa000_0010, load(1, 5), load(2, 6), load(3, 7), load(4, 8), NOP], &[], 4);
        assert_eq!(d.r[1..5], [5, 0, 0, 8]);
    }

    #[test]
    fn arithmetic() {
        let mut d = Dsp3210::new();
        let flags = |d: &Dsp3210| d.ps & 15;
        assert_eq!(d.alu(0, 0x7fff_ffff, 1, false), Some(0x8000_0000));
        assert_eq!(flags(&d), N | V);
        assert_eq!(d.alu(0, 0x7fff, 1, true), Some(0xffff_8000));
        assert_eq!(flags(&d), N | V);
        assert_eq!(d.alu(4, 1, 2, false), Some(u32::MAX));
        assert_eq!(flags(&d), N | C);
        assert_eq!(d.alu(2, 1, 2, true), Some(1));
        assert_eq!(flags(&d), 0);
        assert_eq!(d.alu(1, 0x4001, 1, true), Some(0x8002));
        assert_eq!(flags(&d), N);
        // The carry goes to the right: an address in reversed bits.
        assert_eq!(d.alu(3, 0x40, 0x40, false), Some(0x20));
        assert_eq!(d.alu(9, 1, 0, false), Some(0));
        assert_eq!(flags(&d), Z | C);
        assert_eq!(d.alu(9, 2, 0, true), Some(0xffff_8001));
    }

    #[test]
    fn a_loop_of_products() {
        // r1 -> x, r2 -> y; a0 = 0; do 4 times { a0 = a0 + *r2++ * *r1++ }; *r3 = a0
        let xy = 1 << 17 | 7 << 14 | 2 << 10 | 7 << 7;
        let clear = 3 << 29 | 4 << 26;
        let sum = 3 << 29 | xy;

        let store = 0x78 << 24 | 4 << 23 | 2 << 21 | 3 << 3;
        let code =
            [load(1, 0x100), load(2, 0x110), load(3, 0x120), clear, 0x8c00_0003, sum, NOP, store, NOP, NOP, NOP, NOP];
        let n = |v| number(v).word();
        let data = [(0x100, n(1.)), (0x104, n(2.)), (0x108, n(-3.)), (0x10c, n(0.5))];
        let more = [(0x110, n(4.)), (0x114, n(5.)), (0x118, n(6.)), (0x11c, n(8.))];
        let (d, mut ram) = start(&code, &[data, more].concat(), 16);
        assert_eq!(d.a[0], ZERO, "4 + 10 - 18 + 4");
        assert_eq!((d.r[1], d.r[2]), (0x110, 0x120));
        assert_eq!(ram.read(0x120, 4), Ok(0));
        let (d, mut ram) = start(&code, &[&data[..], &more[..3], &[(0x11c, n(10.))]].concat(), 16);
        assert_eq!(d.a[0], number(1.));
        assert_eq!(ram.read(0x120, 4), Ok(0x80));
    }

    #[test]
    fn a_stored_result_is_visible_after_four_instructions() {
        // *r1 = round(a0) with a0 = 0, then loads of it into r5 to r8
        let store = 0x78 << 24 | 4 << 23 | 1 << 3;
        let get = |r: u32| 0x9c00_0000 | 7 << 21 | r << 16 | 1 << 11;
        let (d, _) = start(&[load(1, 0x100), store, get(5), get(6), get(7), get(8)], &[(0x100, 9)], 6);
        assert_eq!(d.r[5..9], [9, 9, 9, 0]);
    }

    #[test]
    fn sleeps_until_the_timer() {
        // At vector 9 of a table at $200: r4 = 1, return.
        let set = |io: u32, w: u32, r: u32| 0x9d00_0400 | w << 21 | r << 16 | io;
        let code = [
            load(26, 0x200),
            load(1, 0x200),
            set(8, 2, 1), // emr
            load(2, 99),
            0x1de2_0414, // timer = 99
            load(2, 0x21),
            0x1d22_0413,   // start it
            set(10, 7, 0), // sleep
            load(3, 3),
            load(5, 5),
            0xa000_0028, // stay here
            NOP,
        ];
        let (mut d, mut ram) = start(&code, &[(0x248, load(4, 1)), (0x24c, 0x803e_0000)], 50);
        assert!(d.idle_for() > 20, "{}", d.describe());
        assert_eq!(d.r[3], 0);
        d.run_until(d.time() + 80, &mut ram);
        assert_eq!((d.r[3], d.r[4], d.r[5]), (3, 1, 5), "{}", d.describe());
        assert_eq!(d.level, Level::Base);
    }

    #[test]
    fn rings_the_bell() {
        let (mut d, mut ram) = start(&[load(1, 3), 0x1d61_041e, 0x1d61_041e, NOP], &[], 2);
        assert!(std::mem::take(&mut d.rang));
        d.run_until(d.time() + 1, &mut ram);
        assert!(d.rang);
    }

    #[test]
    fn a_bad_address_is_an_error() {
        // *r1 with r1 beyond the memory; the table is at $200
        let (d, _) = start(&[load(26, 0x200), load(1, 0x90_0000), 0x9ce5_0800, NOP], &[(0x208, load(4, 1))], 4);
        assert_eq!(d.r[4], 1);
        assert_eq!(d.r[TRACE], 16);
    }
}
