//! What sets the 68040 apart: its caches, memory management and line F.
//!
//! The caches keep addresses only. A hit costs no bus time, a miss a burst, and
//! a line that was written to is written back when it makes way, so the timing
//! is that of a copy-back cache. The data itself is always in memory. Programs
//! see a difference only if they rely on stale lines.

use super::{Abort, Bus32, Cpu, Fault, Replay, Why, R};
use crate::fc;
use crate::state;

/// How a page may be cached.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    WriteThrough,
    CopyBack,
    /// Not cached, and accesses keep their order.
    Serialized,
    Uncached,
}
impl Mode {
    fn of(v: u32) -> Self {
        [Self::WriteThrough, Self::CopyBack, Self::Serialized, Self::Uncached][v as usize >> 5 & 3]
    }
    #[inline(always)]
    fn cached(self) -> bool {
        matches!(self, Self::WriteThrough | Self::CopyBack)
    }
}

/// 4 KB: 64 sets of 4 lines of 16 bytes.
#[derive(Clone, Debug)]
struct Cache {
    /// Line address, with bit 0 set if valid.
    tags: [u32; 256],
    dirty: [bool; 256],
    /// The way to replace next, for all sets, as on the chip.
    next: usize,
}
impl Cache {
    #[inline(always)]
    fn find(&self, p: u32) -> Option<usize> {
        let set = (p >> 2 & 0xfc) as usize;
        let tag = p & !15 | 1;
        let ways: &[u32; 4] = self.tags[set..set + 4].first_chunk().unwrap();
        ways.iter().position(|&t| t == tag).map(|w| set + w)
    }
    #[cold]
    fn fill<B: Bus32>(&mut self, bus: &mut B, p: u32) -> usize {
        let set = (p >> 2 & 0xfc) as usize;
        let i = (set..set + 4).find(|&i| self.tags[i] == 0).unwrap_or_else(|| {
            self.next = self.next + 1 & 3;
            set + self.next
        });
        self.empty(bus, i);
        bus.line_burst(p & !15, false);
        self.tags[i] = p & !15 | 1;
        i
    }
    /// Write a line back if it needs that, and forget it.
    fn empty<B: Bus32>(&mut self, bus: &mut B, i: usize) {
        if self.dirty[i] {
            bus.line_burst(self.tags[i] & !15, true);
            self.dirty[i] = false;
        }
        self.tags[i] = 0;
    }
}

const ATC: usize = 512;
#[derive(Clone, Copy, Debug)]
struct Entry {
    /// Page << 2 | supervisor << 1 | instruction fetch, or `EMPTY`.
    key: u32,
    page: u32,
    mode: Mode,
    /// Writes need no table search: allowed, and marked in the table.
    writable: bool,
    global: bool,
}
const EMPTY: Entry = Entry { key: u32::MAX, page: 0, mode: Mode::WriteThrough, writable: false, global: false };

/// Bits of the MMU status register.
mod sr {
    pub const BUS: u32 = 0x800;
    pub const GLOBAL: u32 = 0x400;
    pub const SUPER: u32 = 0x80;
    pub const MODIFIED: u32 = 0x10;
    pub const PROTECTED: u32 = 4;
    pub const TRANSPARENT: u32 = 2;
    pub const RESIDENT: u32 = 1;
}

#[derive(Clone, Debug)]
pub struct Mmu040 {
    pub tc: u32,
    /// Transparent translation: two for instructions, two for data.
    pub tt: [u32; 4],
    pub status: u32,
    /// Root pointers for user and supervisor.
    pub root: [u32; 2],
    on: bool,
    shift: u32,
    /// Holds more than the chip's 128. Software cannot tell.
    atc: Box<[Entry; ATC]>,
    data: Cache,
    code: Cache,
}
impl Default for Mmu040 {
    fn default() -> Self {
        let cache = Cache { tags: [0; 256], dirty: [false; 256], next: 0 };
        Self {
            tc: 0,
            tt: [0; 4],
            status: 0,
            root: [0; 2],
            on: false,
            shift: 12,
            atc: Box::new([EMPTY; ATC]),
            data: cache.clone(),
            code: cache,
        }
    }
}
impl Mmu040 {
    /// By MOVEC number.
    pub(super) fn register(&mut self, n: u32) -> &mut u32 {
        match n {
            3 => &mut self.tc,
            4..=7 => &mut self.tt[n as usize - 4],
            0x805 => &mut self.status,
            _ => &mut self.root[n as usize & 1],
        }
    }
    #[inline(always)]
    fn slot(&self, addr: u32, s: bool, fetch: bool) -> (usize, u32) {
        let page = addr >> self.shift;
        let kind = (s as u32) << 1 | fetch as u32;
        ((page ^ kind << 7) as usize & (ATC - 1), page << 2 | kind)
    }
    fn transparent(&self, addr: u32, s: bool, fetch: bool) -> Option<u32> {
        let pair = if fetch { [self.tt[0], self.tt[1]] } else { [self.tt[2], self.tt[3]] };
        pair.into_iter().find(|tt| {
            tt & 0x8000 != 0
                && (addr ^ tt) >> 24 & !(tt >> 16) & 0xff == 0
                && (tt & 0x4000 != 0 || (tt & 0x2000 != 0) == s)
        })
    }
}

impl<const G: u32> Cpu<G> {
    pub(super) fn set_mmu4(&mut self, n: u32, v: u32) {
        let keep = match n {
            3 => 0xc000,
            4..=7 => 0xffff_e364,
            0x805 => u32::MAX,
            _ => !0x1ff,
        };
        *self.m040.register(n) = v & keep;
        let m = &mut self.m040;
        m.on = (m.tc | m.tt[0] | m.tt[1] | m.tt[2] | m.tt[3]) & 0x8000 != 0;
        m.shift = if m.tc & 0x4000 != 0 { 13 } else { 12 };
        if n != 0x805 {
            m.atc.fill(EMPTY);
            self.forget_code();
        }
    }

    // ---- translation --------------------------------------------------------------------

    #[inline(always)]
    fn translate4<B: Bus32>(
        &mut self,
        bus: &mut B,
        a: u32,
        s: bool,
        fetch: bool,
        write: bool,
    ) -> Result<(u32, Mode), ()> {
        if !self.m040.on {
            return Ok((a, Mode::WriteThrough));
        }
        let (i, key) = self.m040.slot(a, s, fetch);
        let e = &self.m040.atc[i];
        if e.key == key && (!write || e.writable) {
            return Ok((e.page | a & ((1 << self.m040.shift) - 1), e.mode));
        }
        self.translate_slowly4(bus, a, s, fetch, write)
    }
    #[cold]
    fn translate_slowly4<B: Bus32>(
        &mut self,
        bus: &mut B,
        a: u32,
        s: bool,
        fetch: bool,
        write: bool,
    ) -> Result<(u32, Mode), ()> {
        let (i, key) = self.m040.slot(a, s, fetch);
        let low = (1 << self.m040.shift) - 1;
        let page = a & !low;
        let e = if let Some(tt) = self.m040.transparent(a, s, fetch) {
            Entry { key, page, mode: Mode::of(tt), writable: tt & 4 == 0, global: true }
        } else if self.m040.tc & 0x8000 == 0 {
            Entry { key, page, mode: Mode::WriteThrough, writable: true, global: true }
        } else {
            let w = self.walk4(bus, a, s, write, true);
            if w & sr::RESIDENT == 0 || w & sr::SUPER != 0 && !s {
                self.m040.atc[i] = EMPTY;
                return Err(());
            }
            Entry {
                key,
                page: w & !low,
                mode: Mode::of(w),
                writable: w & sr::MODIFIED != 0 && w & sr::PROTECTED == 0,
                global: w & sr::GLOBAL != 0,
            }
        };
        self.m040.atc[i] = e;
        if write && !e.writable {
            Err(())
        } else {
            Ok((e.page | a & low, e.mode))
        }
    }
    /// Search the three levels of tables. The result is what PTEST reports:
    /// page address and status bits. With `update`, mark what was used.
    fn walk4<B: Bus32>(&mut self, bus: &mut B, a: u32, s: bool, write: bool, update: bool) -> u32 {
        self.search4(bus, a, s, write, update).unwrap_or(sr::BUS)
    }
    fn search4<B: Bus32>(
        &mut self,
        bus: &mut B,
        a: u32,
        s: bool,
        write: bool,
        update: bool,
    ) -> Result<u32, crate::BusError> {
        const F: u8 = fc::SUPER_DATA;
        let mut protected = 0;
        let mut at = self.m040.root[s as usize] | a >> 25 << 2;
        for level in 0..2 {
            let d = bus.read(at, 4, F)?;
            if d & 2 == 0 {
                return Ok(0);
            }
            protected |= d & 4;
            if update && d & 8 == 0 {
                bus.write(at, 4, F, d | 8)?;
            }
            at = match level {
                0 => d & !0x1ff | a >> 16 & 0x1fc,
                _ if self.m040.shift == 13 => d & !0x7f | a >> 11 & 0x7c,
                _ => d & !0xff | a >> 10 & 0xfc,
            };
        }
        let mut d = bus.read(at, 4, F)?;
        if d & 3 == 2 {
            at = d & !3;
            d = bus.read(at, 4, F)?;
        }
        if d & 1 == 0 {
            return Ok(0);
        }
        protected |= d & 4;
        let mut new = d;
        if update {
            new |= 8;
            if write && protected == 0 && (s || d & sr::SUPER == 0) {
                new |= sr::MODIFIED;
            }
            if new != d {
                bus.write(at, 4, F, new)?;
            }
        }
        // The descriptor and the status register share most of their layout.
        Ok(new & 0xffff_f7f0 & !(if self.m040.shift == 13 { 0x1000 } else { 0 }) | protected | sr::RESIDENT)
    }
    pub(super) fn peek4<B: Bus32>(&mut self, bus: &mut B, a: u32) -> Option<u32> {
        let s = self.supervisor();
        if self.m040.tc & 0x8000 == 0 || self.m040.transparent(a, s, false).is_some() {
            return Some(a);
        }
        let w = self.walk4(bus, a, s, false, false);
        let low = (1 << self.m040.shift) - 1;
        (w & sr::RESIDENT != 0).then_some(w & !low | a & low)
    }

    // ---- accesses, inside one long word -----------------------------------------------------

    #[inline(always)]
    fn data_line<B: Bus32>(&mut self, bus: &mut B, p: u32) -> usize {
        match self.m040.data.find(p) {
            Some(i) => i,
            None => {
                let before = bus.now();
                let i = self.m040.data.fill(bus, p);
                // The processor goes on when the first long word has come.
                self.overlap = (bus.now() - before) as u32 / 2;
                i
            }
        }
    }
    #[inline(always)]
    pub(super) fn read4<B: Bus32>(&mut self, bus: &mut B, a: u32, f: u8, sz: u32, locked: bool) -> R<u32> {
        let bad = Fault { addr: a, fc: f, size: sz as u8, write: false, locked, fetch: false, atc: true, data: 0 };
        let Ok((p, mode)) = self.translate4(bus, a, f & 4 != 0, false, locked) else { return self.fault(bad) };
        if mode.cached() && !locked && self.cacr >> 31 != 0 && bus.cacheable(p) {
            self.data_line(bus, p);
            return Ok(bus.cached_read(p, sz));
        }
        match bus.read(p, sz, f) {
            Ok(v) => Ok(v),
            Err(_) => self.fault(Fault { atc: false, ..bad }),
        }
    }
    #[inline(always)]
    pub(super) fn write4<B: Bus32>(&mut self, bus: &mut B, a: u32, f: u8, sz: u32, v: u32, locked: bool) -> R<()> {
        let bad = Fault { addr: a, fc: f, size: sz as u8, write: true, locked, fetch: false, atc: true, data: v };
        let Ok((p, mode)) = self.translate4(bus, a, f & 4 != 0, false, true) else { return self.fault(bad) };
        if mode == Mode::CopyBack && !locked && self.cacr >> 31 != 0 && bus.cacheable(p) {
            let i = self.data_line(bus, p);
            self.m040.data.dirty[i] = true;
            bus.cached_write(p, sz, v);
            return Ok(());
        }
        let before = bus.now();
        let done = bus.write(p, sz, f, v);
        if mode != Mode::Serialized {
            self.overlap = (bus.now() - before) as u32;
        }
        if done.is_err() {
            self.fault(Fault { atc: false, ..bad })
        } else {
            Ok(())
        }
    }
    #[inline(always)]
    pub(super) fn refill4<B: Bus32>(&mut self, bus: &mut B, a: u32) -> R<()> {
        if a & !14 == self.code_line {
            self.hold = bus.cached_read(self.code_at | a & 12, 4);
            self.hold_addr = a & !3;
            return Ok(());
        }
        self.new_line4(bus, a)
    }
    fn new_line4<B: Bus32>(&mut self, bus: &mut B, a: u32) -> R<()> {
        if a & 1 != 0 {
            self.why = Why::Address(a);
            return Err(Abort);
        }
        let f = self.fcp();
        let bad = Fault { addr: a, fc: f, size: 2, write: false, locked: false, fetch: true, atc: true, data: 0 };
        let Ok((p, mode)) = self.translate4(bus, a, self.s, true, false) else { return self.fault(bad) };
        if mode.cached() && self.cacr & 0x8000 != 0 && bus.cacheable(p) {
            if self.m040.code.find(p).is_none() {
                let before = bus.now();
                self.m040.code.fill(bus, p);
                self.overlap = (bus.now() - before) as u32 / 2;
            }
            (self.code_line, self.code_at) = (a & !15, p & !15);
            self.hold = bus.cached_read(p & !3, 4);
        } else {
            let before = bus.now();
            let Ok(v) = bus.read(p & !3, 4, f) else { return self.fault(Fault { atc: false, ..bad }) };
            self.overlap = (bus.now() - before) as u32;
            self.hold = v;
        }
        self.hold_addr = a & !3;
        Ok(())
    }

    // ---- access errors -----------------------------------------------------------------------

    /// The chip can leave writes for the handler to finish. We report none: the
    /// faulted write is done again after RTE, like a read.
    pub(super) fn access_error<B: Bus32>(&mut self, bus: &mut B, f: Fault) -> R<()> {
        self.restart_state();
        let token = self.next_token;
        self.next_token = self.next_token.wrapping_add(1).max(1);
        if self.saved.len() >= 16 {
            self.saved.remove(0);
        }
        self.saved.push(Replay { token, data: !f.fetch, n: if f.fetch { 0 } else { self.log_n }, log: self.log });
        let ssw = (f.atc as u32) << 10
            | (f.locked as u32) << 9
            | (!f.write as u32) << 8
            | [0u32, 0x20, 0x40, 0x60, 0][f.size as usize]
            | f.fc as u32;
        let mut x = [(4, 0); 15];
        x[0] = (4, token); // +$38, a push buffer that MOVE16 would use
        x[9] = (4, f.addr); // +$14
        for i in 10..13 {
            x[i] = (2, 0); // write-back status: nothing to write
        }
        x[13] = (2, ssw); // +$C
        x[14] = (4, f.addr); // +$8
        self.exception(bus, 2, 7, self.start, &x)
    }
    /// RTE from an access error: what the instruction had already done.
    pub(super) fn resume4<B: Bus32>(&mut self, bus: &mut B, sp: u32) -> R<Option<Replay>> {
        let token = self.rd(bus, sp.wrapping_add(0x38), fc::SUPER_DATA, 4)?;
        Ok(self.saved.iter().position(|r| r.token == token).map(|i| self.saved.remove(i)))
    }

    // ---- instructions ------------------------------------------------------------------------

    /// $F4xx to $F7xx.
    pub(super) fn line_f4<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let r = op as usize & 7;
        let illegal = Why::Before(11);
        if op & 0x200 != 0 {
            return if op & 0x1c0 == 0 && op & 0x3f < 0x28 { self.move16(bus, op) } else { self.trap(illegal) };
        }
        match op >> 6 & 7 {
            cache @ 0..=3 if op >> 3 & 3 != 0 => {
                self.need_supervisor()?;
                let a = self.a[r];
                let (push, mask) = (op & 0x20 != 0, [0, !15, !0xfff, 0][op as usize >> 3 & 3]);
                let mask = if op >> 3 & 3 == 2 && self.m040.shift == 13 { mask << 1 } else { mask };
                self.clk4(bus, if mask == !15 { 2 } else { 60 });
                let m = &mut self.m040;
                for (on, c) in [(cache & 1 != 0, &mut m.data), (cache & 2 != 0, &mut m.code)] {
                    for i in 0..if on { 256 } else { 0 } {
                        if c.tags[i] != 0 && (c.tags[i] ^ a) & mask & !15 == 0 {
                            c.dirty[i] &= push;
                            c.empty(bus, i);
                        }
                    }
                }
                self.forget_code();
                Ok(())
            }
            4 if op & 0x20 == 0 => {
                self.need_supervisor()?;
                self.clk4(bus, 2);
                let (s, a, keep_global) = (self.dfc & 4 != 0, self.a[r], op & 8 == 0);
                let shift = self.m040.shift;
                for e in self.m040.atc.iter_mut() {
                    let here = op & 0x10 != 0 || e.key >> 2 == a >> shift && (e.key & 2 != 0) == s;
                    if here && !(keep_global && e.global) {
                        *e = EMPTY;
                    }
                }
                self.forget_code();
                Ok(())
            }
            5 if op & 0x18 == 8 => {
                self.need_supervisor()?;
                self.clk4(bus, 24);
                let (s, a, write) = (self.dfc & 4 != 0, self.a[r], op & 0x20 == 0);
                self.m040.status = if self.m040.transparent(a, s, self.dfc & 2 != 0).is_some() {
                    sr::TRANSPARENT | sr::RESIDENT
                } else if self.m040.tc & 0x8000 == 0 {
                    a & !0xfff | sr::RESIDENT
                } else {
                    self.walk4(bus, a, s, write, true)
                };
                Ok(())
            }
            _ => self.trap(illegal),
        }
    }
    fn need_supervisor(&mut self) -> R<()> {
        if self.s {
            Ok(())
        } else {
            self.trap(Why::Before(8))
        }
    }
    fn move16<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let r = op as usize & 7;
        let (from, to, other) = if op & 0x20 != 0 {
            let w = self.fetch(bus)?;
            if w & 0x8000 == 0 {
                return self.trap(Why::Before(11));
            }
            let other = w as usize >> 12 & 7;
            (self.a[r], self.a[other], Some(other))
        } else {
            let l = self.fetch32(bus)?;
            if op & 8 == 0 {
                (self.a[r], l, None)
            } else {
                (l, self.a[r], None)
            }
        };
        let (from, to) = (from & !15, to & !15);
        let f = self.fcd();
        let mut line = [0; 4];
        for (i, v) in line.iter_mut().enumerate() {
            *v = self.rd(bus, from + 4 * i as u32, f, 4)?;
        }
        let bad =
            Fault { addr: to, fc: f, size: 4, write: true, locked: false, fetch: false, atc: true, data: line[0] };
        let Ok((p, _)) = self.translate4(bus, to, self.s, false, true) else { return self.fault(bad) };
        if bus.cacheable(p) {
            bus.line_burst(p, true);
            for (i, v) in line.into_iter().enumerate() {
                bus.cached_write(p + 4 * i as u32, 4, v);
            }
        } else {
            for (i, v) in line.into_iter().enumerate() {
                if bus.write(p + 4 * i as u32, 4, f, v).is_err() {
                    return self.fault(Fault { atc: false, ..bad });
                }
            }
        }
        if op & 0x10 == 0 {
            self.a[r] = self.a[r].wrapping_add(16);
        }
        if let Some(o) = other.filter(|&o| o != r) {
            self.a[o] = self.a[o].wrapping_add(16);
        }
        Ok(())
    }
}

state!(
    enum Mode {
        WriteThrough,
        CopyBack,
        Serialized,
        Uncached,
    }
);
state!(Cache { tags, dirty, next });
state!(Entry { key, page, mode, writable, global });
state!(Mmu040 { tc, tt, status, root, on, shift, atc, data, code });
