//! Addresses: blocks, segments and the page table.

use super::*;

const PRESENT: u32 = 1;
const USER: u32 = 2;
const MAPPED: u32 = 4;
const GENERATION: u32 = 8;

const NO_PAGE: u32 = 0x4000_0000;
const FORBIDDEN: u32 = 0x0800_0000;
const NOT_CODE: u32 = 0x1000_0000;
const DIRECT: u32 = 0x8000_0000;
const STORING: u32 = 0x0200_0000;

/// May memory with these PP bits be read, or written?
fn allowed(key: bool, pp: u32, write: bool) -> bool {
    match (key, pp) {
        (false, 3) | (true, 1 | 3) => !write,
        (true, 0) => false,
        _ => true,
    }
}

impl Ppc {
    /// After the MSR has changed.
    pub(super) fn new_context(&mut self) {
        let user = if self.msr & msr::PR != 0 { USER } else { 0 };
        let common = self.generation * GENERATION | PRESENT | user;
        self.context = [msr::IR, msr::DR].map(|m| if self.msr & m != 0 { common | MAPPED } else { common });
        self.line = u32::MAX;
    }
    /// After anything about the addresses has changed.
    pub(super) fn forget_pages(&mut self) {
        self.generation += 1;
        if self.generation == 512 {
            self.generation = 1;
            self.tlb = [[Entry { tag: 0, at: 0 }; TLB]; 3];
        }
        self.new_context();
    }
    pub(super) fn forget_page(&mut self, addr: u32) {
        let i = (addr >> 12) as usize;
        for t in &mut self.tlb {
            t[i % TLB].tag = 0;
            t[(i ^ TLB / 2) % TLB].tag = 0;
        }
        self.line = u32::MAX;
    }

    /// The physical address, and if it is kept out of the cache. Or why not.
    fn translate<B: PpcBus>(&mut self, b: &mut B, a: u32, how: usize) -> Result<(u32, bool), u32> {
        let write = how == WRITE;
        if self.msr & if how == FETCH { msr::IR } else { msr::DR } == 0 {
            return Ok((a, false));
        }
        let user = self.msr & msr::PR != 0;
        let sr = self.sr[(a >> 28) as usize];
        if self.is_601() {
            if sr >> 31 != 0 {
                // Memory again, with the top digit of its address from here.
                return if sr >> 20 & 0x1ff == 0x7f { Ok((sr << 28 | a & 0x0fff_ffff, true)) } else { Err(DIRECT) };
            }
            for pair in self.sprs[spr::BATS..spr::BATS + 8].chunks_exact(2) {
                let (up, low) = (pair[0], pair[1]);
                let size = (low & 0x3f) << 17 | 0x1_ffff;
                if low & 0x40 != 0 && (a ^ up) & !size & 0xfffe_0000 == 0 {
                    let key = up & if user { 4 } else { 8 } != 0;
                    let pa = low & 0xfffe_0000 & !size | a & size;
                    return if allowed(key, up & 3, write) { Ok((pa, up & 0x20 != 0)) } else { Err(FORBIDDEN) };
                }
            }
        } else {
            let first = spr::BATS + if how == FETCH { 0 } else { 8 };
            for pair in self.sprs[first..first + 8].chunks_exact(2) {
                let (up, low) = (pair[0], pair[1]);
                let size = (up & 0x1ffc) << 15 | 0x1_ffff;
                if up & if user { 1 } else { 2 } != 0 && (a ^ up) & !size & 0xfffe_0000 == 0 {
                    let pa = low & 0xfffe_0000 & !size | a & size;
                    let ok = low & 3 == 2 || low & 1 != 0 && !write;
                    return if ok { Ok((pa, low & 0x20 != 0)) } else { Err(FORBIDDEN) };
                }
            }
            if sr >> 31 != 0 {
                return Err(if how == FETCH { NOT_CODE } else { DIRECT });
            }
            if how == FETCH && sr & 0x1000_0000 != 0 {
                return Err(NOT_CODE);
            }
        }
        let (id, page) = (sr & 0xff_ffff, a >> 12 & 0xffff);
        let sdr = self.sprs[spr::SDR1];
        let hash = id & 0x7_ffff ^ page;
        for second in [0, 1] {
            let h = if second != 0 { !hash } else { hash };
            let group = sdr & 0xffff_0000 | (sdr & 0x1ff) << 16 & (h & 0x7_fc00) << 6 | (h & 0x3ff) << 6;
            let Page::Ram(at) = b.page(group) else { continue };
            let at = (at + (group & 0xfff)) as usize;
            let want = 1 << 31 | id << 7 | second << 6 | page >> 10;
            let table = &mut b.memory()[at..at + 64];
            let Some(e) = table.chunks_exact_mut(8).find(|e| e[..4] == want.to_be_bytes()) else { continue };
            let low = u32::from_be_bytes(e[4..].try_into().unwrap());
            let key = sr & if user { 0x2000_0000 } else { 0x4000_0000 } != 0;
            if !allowed(key, low & 3, write) {
                return Err(FORBIDDEN);
            }
            let used = low | 0x100 | (write as u32) << 7;
            e[4..].copy_from_slice(&used.to_be_bytes());
            return Ok((low & !0xfff | a & 0xfff, low & 0x20 != 0));
        }
        Err(NO_PAGE)
    }
    /// For looking from outside, without any trace.
    pub fn peek_translation<B: PpcBus>(&mut self, b: &mut B, a: u32) -> Option<u32> {
        self.translate(b, a, READ).ok().map(|p| p.0)
    }

    /// Find a page for the table, or a device.
    fn look_up<B: PpcBus>(&mut self, b: &mut B, a: u32, how: usize) -> Run<Result<u32, u32>> {
        match self.translate(b, a, how) {
            Ok((pa, inhibited)) => {
                let (at, rom) = match b.page(pa) {
                    Page::Ram(at) => (at, 0),
                    Page::Rom(at) if how != WRITE => (at, ROM),
                    _ => return Ok(Err(pa)),
                };
                let at = at | rom | if inhibited { INHIBITED } else { 0 };
                let tag = a & !0xfff | self.context[how.min(1)];
                self.tlb[how][(a >> 12) as usize % TLB] = Entry { tag, at };
                self.clock += 20;
                Ok(Ok(at))
            }
            Err(why) if how == FETCH => Err(self.exception(0x400, self.pc, why)),
            Err(why) => {
                self.sprs[spr::DSISR] = why | if how == WRITE { STORING } else { 0 };
                self.sprs[spr::DAR] = a;
                Err(self.exception(0x300, self.pc, 0))
            }
        }
    }

    #[inline(always)]
    pub(super) fn fetch<B: PpcBus>(&mut self, b: &mut B) -> Run<u32> {
        if self.pc >> 5 != self.line {
            self.new_line(b)?;
        }
        Ok(self.code[(self.pc >> 2 & 7) as usize])
    }
    #[inline(never)]
    fn new_line<B: PpcBus>(&mut self, b: &mut B) -> Run<()> {
        let e = self.tlb[FETCH][(self.pc >> 12) as usize % TLB];
        let at = if e.tag == self.pc & !0xfff | self.context[0] {
            e.at
        } else {
            match self.look_up(b, self.pc, FETCH)? {
                Ok(at) => at,
                // There are no instructions in devices.
                Err(_) => return Err(self.exception(0x200, self.pc, 0)),
            }
        };
        let place = at & !0xfff | self.pc & 0xfe0;
        self.touch(b, place, at & 0xfff, false);
        self.line = self.pc >> 5;
        let bytes: &[u8; 32] = b.memory()[place as usize..][..32].try_into().unwrap();
        for (i, c) in self.code.iter_mut().enumerate() {
            *c = u32::from_be_bytes([bytes[4 * i], bytes[4 * i + 1], bytes[4 * i + 2], bytes[4 * i + 3]]);
        }
        Ok(())
    }

    /// Where `size` bytes are in memory, if they are in one page of it.
    #[inline(always)]
    fn place<B: PpcBus>(&mut self, b: &mut B, a: u32, size: u32, how: usize) -> Option<usize> {
        let e = self.tlb[how][(a >> 12) as usize % TLB];
        if e.tag == a & !0xfff | self.context[1] && a & 0xfff <= 0x1000 - size {
            let at = e.at & !0xfff | a & 0xfff;
            self.touch(b, at, e.at & 0xfff, how == WRITE);
            return Some(at as usize);
        }
        None
    }
    #[inline(always)]
    pub(super) fn read<const N: usize, B: PpcBus>(&mut self, b: &mut B, a: u32) -> Run<[u8; N]> {
        match self.place(b, a, N as u32, READ) {
            Some(i) => Ok(b.memory()[i..i + N].try_into().unwrap()),
            None => self.read_slowly(b, a),
        }
    }
    #[inline(always)]
    pub(super) fn write<const N: usize, B: PpcBus>(&mut self, b: &mut B, a: u32, v: [u8; N]) -> Run<()> {
        match self.place(b, a, N as u32, WRITE) {
            Some(i) => {
                b.memory()[i..i + N].copy_from_slice(&v);
                Ok(())
            }
            None => self.write_slowly(b, a, v),
        }
    }
    #[inline(never)]
    fn read_slowly<const N: usize, B: PpcBus>(&mut self, b: &mut B, a: u32) -> Run<[u8; N]> {
        let mut out = [0; N];
        if a & 0xfff > 0x1000 - N as u32 {
            for (i, v) in out.iter_mut().enumerate() {
                *v = self.read::<1, B>(b, a.wrapping_add(i as u32))?[0];
            }
            return Ok(out);
        }
        match self.look_up(b, a, READ)? {
            Ok(_) => self.read(b, a),
            Err(pa) => {
                self.tell_time(b);
                for (i, part) in out.chunks_mut(if pa & 3 == 0 { 4 } else { N.min(4) }).enumerate() {
                    let n = part.len() as u32;
                    let v = b.read(pa.wrapping_add(4 * i as u32), n);
                    part.copy_from_slice(&v.to_be_bytes()[4 - n as usize..]);
                }
                self.after_device(b);
                Ok(out)
            }
        }
    }
    #[inline(never)]
    fn write_slowly<const N: usize, B: PpcBus>(&mut self, b: &mut B, a: u32, v: [u8; N]) -> Run<()> {
        if a & 0xfff > 0x1000 - N as u32 {
            // Both pages have to be there before anything is written.
            let _ = self.look_up(b, a.wrapping_add(N as u32 - 1), WRITE)?;
            for (i, v) in v.iter().enumerate() {
                self.write(b, a.wrapping_add(i as u32), [*v])?;
            }
            return Ok(());
        }
        match self.look_up(b, a, WRITE)? {
            Ok(_) => self.write(b, a, v),
            Err(pa) => {
                self.tell_time(b);
                for (i, part) in v.chunks(4).enumerate() {
                    let n = part.len() as u32;
                    let v = part.iter().fold(0, |v, &x| v << 8 | x as u32);
                    b.write(pa.wrapping_add(4 * i as u32), n, v);
                }
                self.after_device(b);
                Ok(())
            }
        }
    }
    fn after_device<B: PpcBus>(&mut self, b: &mut B) {
        if b.take_moved() {
            self.forget_pages();
        }
    }
    /// For instructions about the cache: is it there, and the page's flags.
    pub(super) fn probe<B: PpcBus>(&mut self, b: &mut B, a: u32, write: bool) -> Run<Option<(usize, bool)>> {
        let how = if write { WRITE } else { READ };
        Ok(self.look_up(b, a, how)?.ok().map(|at| ((at & !0xfff | a & 0xfff) as usize, at & INHIBITED != 0)))
    }
}
