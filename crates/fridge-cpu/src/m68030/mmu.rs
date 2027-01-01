//! The 68030's memory management unit.

use super::Abort;
use super::{Bus32, Cpu, Ea, Why, R};
use crate::fc;
use crate::state;

const ATC: usize = 512;

/// One remembered translation.
#[derive(Clone, Copy, Debug)]
struct Entry {
    /// Logical page << 3 | function code, or `EMPTY`.
    key: u64,
    page: u32,
    protected: bool,
    modified: bool,
    inhibit: bool,
}
const EMPTY: Entry = Entry { key: u64::MAX, page: 0, protected: false, modified: false, inhibit: false };

#[derive(Clone, Debug)]
pub struct Mmu {
    pub tc: u32,
    pub crp: [u32; 2],
    pub srp: [u32; 2],
    pub tt: [u32; 2],
    pub psr: u16,
    /// Any kind of translation is on.
    on: bool,
    shift: u32,
    /// More entries than the chip's 22. Software cannot tell.
    atc: Box<[Entry; ATC]>,
}

impl Default for Mmu {
    fn default() -> Self {
        Mmu { tc: 0, crp: [0; 2], srp: [0; 2], tt: [0; 2], psr: 0, on: false, shift: 12, atc: Box::new([EMPTY; ATC]) }
    }
}

impl Mmu {
    pub fn changed(&mut self) {
        self.on = (self.tc | (self.tt[0] | self.tt[1]) << 16) & 0x8000_0000 != 0;
        self.shift = (self.tc >> 20 & 15).max(8);
    }
    pub fn flush(&mut self) {
        self.atc.fill(EMPTY);
    }
    #[inline(always)]
    fn slot(&self, addr: u32, f: u8) -> (usize, u64) {
        let page = addr >> self.shift;
        ((page ^ (f as u32) << 6) as usize & (ATC - 1), (page as u64) << 3 | f as u64)
    }
    /// Cache inhibit if the access passes through untranslated.
    #[inline(always)]
    fn transparent(&self, addr: u32, f: u8, write: bool) -> Option<bool> {
        for tt in self.tt {
            if tt & 0x8000 != 0
                && (addr ^ tt) >> 24 & !(tt >> 16) & 0xff == 0
                && (f as u32 ^ tt >> 4) & !tt & 7 == 0
                && (tt & 0x100 != 0 || (tt & 0x200 != 0) != write)
            {
                return Some(tt & 0x400 != 0);
            }
        }
        None
    }
}

/// Bits of the status register that PTEST reports.
mod psr {
    pub const BUS: u16 = 0x8000;
    pub const LIMIT: u16 = 0x4000;
    pub const SUPER: u16 = 0x2000;
    pub const WRITE: u16 = 0x0800;
    pub const INVALID: u16 = 0x0400;
    pub const MODIFIED: u16 = 0x0200;
    pub const TRANSPARENT: u16 = 0x0040;
}

/// The outcome of a table search.
#[derive(Default)]
struct Walk {
    status: u16,
    /// Address of the last descriptor read.
    descriptor: u32,
    phys: u32,
    inhibit: bool,
    /// Besides the bus cycles.
    clocks: u32,
}

impl<const G: u32> Cpu<G> {
    /// Logical to physical. The flag says the caches must not keep the data.
    #[inline(always)]
    pub(super) fn translate<B: Bus32>(
        &mut self,
        bus: &mut B,
        addr: u32,
        f: u8,
        write: bool,
    ) -> Result<(u32, bool), ()> {
        if !self.mmu.on {
            return Ok((addr, false));
        }
        if let Some(ci) = self.mmu.transparent(addr, f, write) {
            return Ok((addr, ci));
        }
        if self.mmu.tc >> 31 == 0 || f == 7 {
            return Ok((addr, false));
        }
        let (i, key) = self.mmu.slot(addr, f);
        let e = self.mmu.atc[i];
        if e.key == key && (!write || e.modified && !e.protected) {
            let low = (1 << self.mmu.shift) - 1;
            return Ok((e.page | addr & low, e.inhibit));
        }
        self.translate_slowly(bus, addr, f, write)
    }
    #[cold]
    fn translate_slowly<B: Bus32>(&mut self, bus: &mut B, addr: u32, f: u8, write: bool) -> Result<(u32, bool), ()> {
        let w = self.walk(bus, addr, f, write, 7, true);
        self.searched(bus, &w);
        self.remember(addr, f, &w);
        if w.status & (psr::BUS | psr::LIMIT | psr::SUPER | psr::INVALID) != 0 || write && w.status & psr::WRITE != 0 {
            return Err(());
        }
        Ok((w.phys, w.inhibit))
    }
    /// The clocks of a table search besides its bus cycles, which have passed.
    /// Put together from the table in section 11.7 of the user's manual: 23, and 3
    /// for each short descriptor, 4 for a long one or 2 if it is the last, and 2
    /// less with a table for the function code.
    fn searched<B: Bus32>(&mut self, bus: &mut B, w: &Walk) {
        (self.overlap, self.tail) = (0, 0);
        self.clk(bus, 23 + w.clocks);
    }
    fn remember(&mut self, addr: u32, f: u8, w: &Walk) {
        let (i, key) = self.mmu.slot(addr, f);
        self.mmu.atc[i] = if w.status & (psr::BUS | psr::LIMIT | psr::SUPER | psr::INVALID) != 0 {
            EMPTY
        } else {
            Entry {
                key,
                page: w.phys & !((1 << self.mmu.shift) - 1),
                protected: w.status & psr::WRITE != 0,
                modified: w.status & psr::MODIFIED != 0,
                inhibit: w.inhibit,
            }
        };
    }

    /// Search the translation tables, `levels` deep at most. With `update`,
    /// mark what was used the way an access does.
    fn walk<B: Bus32>(&mut self, bus: &mut B, addr: u32, f: u8, write: bool, levels: u32, update: bool) -> Walk {
        let mut out = Walk::default();
        let tc = self.mmu.tc;
        let root = if tc & 0x0200_0000 != 0 && f & 4 != 0 { self.mmu.srp } else { self.mmu.crp };
        let mut limit = root[0];
        let mut limited = true;
        let mut dt = root[0] & 3;
        let mut table = root[1] & !15;
        let mut used = tc >> 16 & 15;
        let mut by_function = tc & 0x0100_0000 != 0;
        let mut fields = [tc >> 12 & 15, tc >> 8 & 15, tc >> 4 & 15, tc & 15].into_iter().take_while(|&n| n != 0);
        let rest = |used: u32| if used >= 32 { 0 } else { addr & (u32::MAX >> used) };
        if dt == 1 {
            // The root itself is a page: addresses move by a constant.
            out.phys = (root[1] & !0xff).wrapping_add(rest(used));
            out.status = psr::MODIFIED;
            return out;
        }
        let mut level = 0;
        loop {
            // `table` holds descriptors of kind `dt`.
            let mut clocks = if dt == 3 { 4 } else { 3 };
            let (index, indirect) = if by_function {
                clocks -= 2;
                by_function = false;
                (Some(f as u32), false)
            } else if let Some(bits) = fields.next() {
                let i = addr << used >> (32 - bits);
                used += bits;
                if limited {
                    let bound = limit >> 16 & 0x7fff;
                    if if limit >> 31 == 0 { i > bound } else { i < bound } {
                        out.status |= psr::LIMIT | psr::INVALID;
                        break;
                    }
                }
                (Some(i), false)
            } else {
                (None, true)
            };
            if level >= levels {
                break;
            }
            let long = dt == 3;
            let at = table.wrapping_add(index.unwrap_or(0) * if long { 8 } else { 4 });
            level += 1;
            out.descriptor = at;
            out.clocks += clocks;
            let Ok(d0) = bus.read(at, 4, fc::SUPER_DATA) else {
                out.status |= psr::BUS | psr::INVALID;
                break;
            };
            let d1 = if long && d0 & 3 != 0 {
                match bus.read(at.wrapping_add(4), 4, fc::SUPER_DATA) {
                    Ok(v) => v,
                    Err(_) => {
                        out.status |= psr::BUS | psr::INVALID;
                        break;
                    }
                }
            } else {
                d0
            };
            let kind = d0 & 3;
            if kind == 0 {
                out.status |= psr::INVALID;
                break;
            }
            if indirect && kind != 1 {
                // Points at the page descriptor proper.
                let at = d1 & !3;
                if level >= levels {
                    break;
                }
                level += 1;
                out.descriptor = at;
                out.clocks += if kind == 3 { 2 } else { 3 };
                self.page_descriptor(bus, at, kind == 3, write, update, f, rest(used), &mut out);
                break;
            }
            if d0 & 4 != 0 {
                out.status |= psr::WRITE;
            }
            if long && d0 & 0x100 != 0 && f & 4 == 0 {
                out.status |= psr::SUPER;
            }
            if kind == 1 {
                if long && out.clocks >= 2 {
                    out.clocks -= 2;
                }
                // A page, perhaps before all index fields were used.
                if long
                    && fields.next().is_some_and(|bits| {
                        let i = addr << used >> (32 - bits);
                        let bound = d0 >> 16 & 0x7fff;
                        if d0 >> 31 == 0 {
                            i > bound
                        } else {
                            i < bound
                        }
                    })
                {
                    out.status |= psr::LIMIT | psr::INVALID;
                    break;
                }
                self.finish_page(bus, at, d0, d1, write, update, rest(used), &mut out);
                break;
            }
            if update && d0 & 8 == 0 {
                out.clocks += 2;
                if bus.write(at, 4, fc::SUPER_DATA, d0 | 8).is_err() {
                    out.status |= psr::BUS | psr::INVALID;
                    break;
                }
            }
            limited = long;
            limit = d0;
            table = d1 & !15;
            dt = kind;
        }
        out.status |= level as u16;
        out
    }
    #[allow(clippy::too_many_arguments)]
    fn page_descriptor<B: Bus32>(
        &mut self,
        bus: &mut B,
        at: u32,
        long: bool,
        write: bool,
        update: bool,
        f: u8,
        rest: u32,
        out: &mut Walk,
    ) {
        let d0 = bus.read(at, 4, fc::SUPER_DATA);
        let d1 = if long { bus.read(at.wrapping_add(4), 4, fc::SUPER_DATA) } else { d0 };
        let (Ok(d0), Ok(d1)) = (d0, d1) else {
            out.status |= psr::BUS | psr::INVALID;
            return;
        };
        if d0 & 3 != 1 {
            out.status |= psr::INVALID;
            return;
        }
        if d0 & 4 != 0 {
            out.status |= psr::WRITE;
        }
        if long && d0 & 0x100 != 0 && f & 4 == 0 {
            out.status |= psr::SUPER;
        }
        self.finish_page(bus, at, d0, d1, write, update, rest, out);
    }
    #[allow(clippy::too_many_arguments)]
    fn finish_page<B: Bus32>(
        &mut self,
        bus: &mut B,
        at: u32,
        d0: u32,
        d1: u32,
        write: bool,
        update: bool,
        rest: u32,
        out: &mut Walk,
    ) {
        let mut new = d0;
        if update && out.status & psr::SUPER == 0 {
            new |= 8;
            if write && out.status & psr::WRITE == 0 {
                new |= 0x10;
            }
            if new != d0 && bus.write(at, 4, fc::SUPER_DATA, new).is_err() {
                out.status |= psr::BUS | psr::INVALID;
            }
        }
        if new & 0x10 != 0 {
            out.status |= psr::MODIFIED;
        }
        out.inhibit = d0 & 0x40 != 0;
        out.phys = (d1 & !0xff).wrapping_add(rest);
    }

    // ---- instructions -------------------------------------------------------------------

    fn mmu_fc(&mut self, w: u32) -> R<u8> {
        Ok(match w & 0x1f {
            0 => self.sfc,
            1 => self.dfc,
            n if n & 0x18 == 8 => self.d[n as usize & 7] as u8 & 7,
            n if n & 0x18 == 0x10 => n as u8 & 7,
            _ => return self.illegal_f(),
        })
    }
    fn illegal_f<T>(&mut self) -> R<T> {
        self.why = Why::Before(11);
        Err(Abort)
    }

    /// Coprocessor 0: the memory management instructions.
    pub(super) fn op_mmu<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        if !self.s {
            self.why = Why::Before(8);
            return Err(Abort);
        }
        if op & 0x1c0 != 0 {
            return self.illegal_f();
        }
        let w = self.fetch(bus)?;
        match w >> 13 {
            0 | 2 | 3 => self.pmove(bus, op, w),
            1 => {
                let mode = w >> 10 & 7;
                if mode == 1 {
                    self.mmu.flush();
                    self.link(bus, 0, 12, 0);
                    return Ok(());
                }
                // Longer if the function code is in SFC or DFC.
                let more = if w & 0x1f < 2 { 4 } else { 0 };
                if mode == 0 {
                    // PLOAD
                    let f = self.mmu_fc(w)?;
                    let a = self.mmu_ea(bus, op)?;
                    self.link(bus, 0, 8 + more, 0);
                    let r = self.walk(bus, a, f, w & 0x200 == 0, 7, true);
                    self.searched(bus, &r);
                    self.remember(a, f, &r);
                    return Ok(());
                }
                let f = self.mmu_fc(w)? as u64;
                let m = (w >> 5 & 7) as u64;
                let page = if mode & 2 != 0 { Some((self.mmu_ea(bus, op)? >> self.mmu.shift) as u64) } else { None };
                self.link(bus, 0, 16 + more, 0);
                for e in self.mmu.atc.iter_mut() {
                    if (e.key ^ f) & m == 0 && page.is_none_or(|p| e.key >> 3 == p) {
                        *e = EMPTY;
                    }
                }
                Ok(())
            }
            4 => {
                let f = self.mmu_fc(w)?;
                let a = self.mmu_ea(bus, op)?;
                let (level, write) = (w >> 10 & 7, w & 0x200 == 0);
                self.link(bus, 0, 22, 0);
                if self.mmu.transparent(a, f, write).is_some() {
                    self.mmu.psr = psr::TRANSPARENT;
                    return Ok(());
                }
                if level == 0 {
                    // Only the ATC is searched. Ours can hold more than the
                    // chip's, which is as if the entry had not been replaced.
                    let (i, key) = self.mmu.slot(a, f);
                    let e = self.mmu.atc[i];
                    self.mmu.psr = if e.key == key {
                        (e.protected as u16 * psr::WRITE) | (e.modified as u16 * psr::MODIFIED)
                    } else {
                        psr::INVALID
                    };
                    return Ok(());
                }
                let r = self.walk(bus, a, f, write, level, false);
                // 88 for six long descriptors.
                self.clk(bus, 20 + r.clocks);
                self.mmu.psr = r.status;
                if w & 0x100 != 0 {
                    self.a[w as usize >> 5 & 7] = r.descriptor;
                }
                Ok(())
            }
            _ => self.illegal_f(),
        }
    }
    fn mmu_ea<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<u32> {
        if !super::exec::allowed(op, super::exec::CONTROL_ALT) {
            return self.illegal_f();
        }
        self.link(bus, 2, 2, 0);
        match self.ea_as::<{ super::exec::CALCULATE }, B>(bus, op, 4)? {
            Ea::M(a, _) => Ok(a),
            _ => self.illegal_f(),
        }
    }
    fn pmove<B: Bus32>(&mut self, bus: &mut B, op: u32, w: u32) -> R<()> {
        let a = self.mmu_ea(bus, op)?;
        let f = self.fcd();
        let (to_memory, keep_atc) = (w & 0x200 != 0, w & 0x100 != 0);
        // Without the operand's cycles.
        let n = match (w >> 10, to_memory) {
            (2 | 3, true) => 6,
            (2 | 3, false) => 10,
            (0x12 | 0x13, true) => 0,
            (0x12 | 0x13, false) => 8,
            (_, true) => 2,
            (0x18, false) => 4,
            _ => 12,
        };
        self.link(bus, if n == 2 { 2 } else { 0 }, n, if to_memory { 0 } else { super::NEVER });
        match w >> 10 {
            r @ (2 | 3) => {
                let i = r as usize - 2;
                if to_memory {
                    return self.wr(bus, a, f, 4, self.mmu.tt[i]);
                }
                self.mmu.tt[i] = self.rd(bus, a, f, 4)?;
                self.mmu.tt[i] &= 0xffff_8777;
            }
            0x10 => {
                if to_memory {
                    return self.wr(bus, a, f, 4, self.mmu.tc);
                }
                let v = self.rd(bus, a, f, 4)?;
                if !keep_atc {
                    self.mmu.flush();
                }
                self.mmu.tc = v & 0x83ff_ffff;
                if v >> 31 != 0 {
                    self.clk(bus, 24);
                    let fields = [v >> 12 & 15, v >> 8 & 15, v >> 4 & 15, v & 15];
                    let bits: u32 = fields.iter().take_while(|&&n| n != 0).sum();
                    if v >> 23 & 1 == 0 || fields[0] == 0 || (v >> 20 & 15) + (v >> 16 & 15) + bits != 32 {
                        self.mmu.tc &= 0x7fff_ffff;
                        self.mmu.changed();
                        self.why = Why::After(56);
                        return Err(Abort);
                    }
                }
            }
            r @ (0x12 | 0x13) => {
                let root = if r == 0x12 { self.mmu.srp } else { self.mmu.crp };
                if to_memory {
                    self.wr(bus, a, f, 4, root[0])?;
                    return self.wr(bus, a.wrapping_add(4), f, 4, root[1]);
                }
                let v = [self.rd(bus, a, f, 4)?, self.rd(bus, a.wrapping_add(4), f, 4)?];
                if !keep_atc {
                    self.mmu.flush();
                }
                *(if r == 0x12 { &mut self.mmu.srp } else { &mut self.mmu.crp }) = [v[0] & 0xffff_0003, v[1] & !15];
                if v[0] & 3 == 0 {
                    self.why = Why::After(56);
                    return Err(Abort);
                }
            }
            0x18 => {
                if to_memory {
                    return self.wr(bus, a, f, 2, self.mmu.psr as u32);
                }
                self.mmu.psr = self.rd(bus, a, f, 2)? as u16 & 0xee47;
            }
            _ => return self.illegal_f(),
        }
        self.mmu.changed();
        Ok(())
    }

    /// Empty the data cache of a 68030, after memory was changed behind it.
    pub fn forget_data(&mut self) {
        self.dcache.iter_mut().for_each(|l| l.valid = 0);
    }
    /// For a debugger: the physical address, or None. Changes nothing.
    pub fn peek_translation<B: Bus32>(&mut self, bus: &mut B, addr: u32) -> Option<u32> {
        if Self::M040 {
            return self.peek4(bus, addr);
        }
        let f = self.fcd();
        if !self.mmu.on || self.mmu.transparent(addr, f, false).is_some() || self.mmu.tc >> 31 == 0 {
            return Some(addr);
        }
        let w = self.walk(bus, addr, f, false, 7, false);
        (w.status & (psr::BUS | psr::LIMIT | psr::INVALID) == 0).then_some(w.phys)
    }
}

state!(Entry { key, page, protected, modified, inhibit });
state!(Mmu { tc, crp, srp, tt, psr, on, shift, atc });
