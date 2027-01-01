//! What only the 68020 has: its instruction cache, and the calls of modules.

use super::{Bus32, Cpu, Ea, Fault, Why, NOWHERE, R};
use std::sync::LazyLock;

impl<const G: u32> Cpu<G> {
    /// The cache has 64 long words, each with an address of its own. They are in the
    /// place of the 68030's, and their addresses in that of its data cache, which
    /// the 68020 does not have.
    pub(super) fn refill2<B: Bus32>(&mut self, bus: &mut B, a: u32) -> R<()> {
        let (i, w) = ((a >> 4 & 15) as usize, a >> 2 & 3);
        let tag = a & !0xff | self.s as u32;
        let on = self.cacr & 1 != 0;
        if on && self.icache[i].valid >> w & 1 != 0 && self.dcache[i].data[w as usize] == tag {
            self.cold = false;
            self.hold = self.icache[i].data[w as usize];
            self.hold_addr = a & !3;
            return Ok(());
        }
        if a & 1 != 0 {
            return self.trap(Why::Address(a));
        }
        let f = self.fcp();
        let before = bus.now();
        let jumped = self.hold_addr == NOWHERE;
        if jumped {
            self.tail = 0;
        }
        let waits = jumped || self.cold && a != self.start;
        self.cold = jumped;
        let Ok(v) = bus.read(a & !3, 4, f) else {
            return self.fault(Fault { addr: a, fc: f, size: 2, fetch: true, ..Default::default() });
        };
        self.overlap = if waits { 0 } else { (bus.now() - before) as u32 };
        // A frozen cache still replaces nothing.
        if self.cacr & 3 == 1 {
            self.icache[i].valid |= 1 << w;
            self.icache[i].data[w as usize] = v;
            self.dcache[i].data[w as usize] = tag;
        }
        self.hold = v;
        self.hold_addr = a & !3;
        Ok(())
    }
    pub(super) fn set_cacr2(&mut self, v: u32) {
        if v & 8 != 0 {
            self.icache.iter_mut().for_each(|l| l.valid = 0);
        }
        if v & 4 != 0 {
            self.icache[(self.caar >> 4 & 15) as usize].valid &= !(1 << (self.caar >> 2 & 3));
        }
        self.cacr = v & 3;
        self.forget_code();
    }

    /// CALLM and RTM. What changes the access level (type 1) needs chips that no
    /// Mac has, and ends like an access to them that fails: in a format error.
    pub(super) fn module<B: Bus32>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let f = self.fcd();
        let register = |s: &mut Self, n: u32, v: u32| match n {
            15 => {} // the stack pointer gets its right value anyway
            8.. => s.a[n as usize & 7] = v,
            _ => s.d[n as usize] = v,
        };
        if op & 0x30 == 0 {
            let frame = self.a[7];
            let head = self.rd(bus, frame, f, 4)?;
            if head >> 24 & 0x1f != 0 || !matches!(head >> 29, 0 | 4) {
                return self.trap(Why::Before(14));
            }
            let arguments = self.rd(bus, frame.wrapping_add(4), f, 2)? & 0xff;
            let to = self.rd(bus, frame.wrapping_add(12), f, 4)?;
            let data = self.rd(bus, frame.wrapping_add(16), f, 4)?;
            register(self, op & 15, data);
            self.a[7] = frame.wrapping_add(24 + arguments);
            self.set_ccr(head as u8);
            self.jump(to);
            return Ok(());
        }
        if !super::exec::allowed(op, 0x7e4) {
            return self.trap(Why::Before(4));
        }
        let arguments = self.fetch(bus)? & 0xff;
        let Ea::M(at, _) = self.ea_as::<{ super::exec::CALCULATE }, B>(bus, op, 4)? else { unreachable!() };
        let head = self.rd(bus, at, f, 4)?;
        if head >> 24 & 0x1f != 0 || !matches!(head >> 29, 0 | 4) {
            return self.trap(Why::Before(14));
        }
        let entry = self.rd(bus, at.wrapping_add(4), f, 4)?;
        let data = self.rd(bus, at.wrapping_add(8), f, 4)?;
        let word = self.rd(bus, entry, self.fcp(), 2)?;
        let n = word >> 12;
        let old = if n & 8 != 0 { self.a[n as usize & 7] } else { self.d[n as usize] };
        let sp = self.a[7];
        let frame = sp.wrapping_sub(24);
        let ccr = self.ccr() as u32;
        for (i, v) in [head & 0xff00_0000 | ccr, arguments << 16, at, self.pc, old, sp].into_iter().enumerate() {
            self.wr(bus, frame.wrapping_add(4 * i as u32), f, 4, v)?;
        }
        self.a[7] = frame;
        register(self, n, data);
        self.jump(entry.wrapping_add(2));
        Ok(())
    }

    /// `n` clocks besides the bus cycles. The first ones, its `head`, can pass beside
    /// the end of a write.
    #[inline(always)]
    pub(super) fn step2<B: Bus32>(&mut self, bus: &mut B, n: u32, head: u32) {
        if Self::M020 {
            let hidden = self.tail.min(head).min(n);
            self.tail = if n <= head { self.tail - hidden } else { 0 };
            self.work(bus, n - hidden);
        }
    }
    /// The clocks that the first word of an instruction tells of.
    #[inline(always)]
    pub(super) fn enter2<B: Bus32>(&mut self, bus: &mut B, op: u32) {
        let (n, head) = TABLE[op as u16 as usize];
        // A write goes on for 2 clocks after MOVE from a register is done with it, and
        // for 1 after another MOVE, as in the manual's worked examples. The rest is
        // taken to be like the second.
        self.ends = (matches!(op >> 12, 1..=3) && op & 0x30 == 0) as i8;
        self.step2(bus, n as u32, head as u32);
    }
    /// What the 68020's own addresses take more than a short index.
    pub(super) fn full_format2<B: Bus32>(&mut self, bus: &mut B, w: u32) {
        let pointer = w & 7 != 0;
        let n = match w >> 4 & 3 {
            2 if !pointer && w & 0xc0 == 0 => 0,
            2 => 2,
            3 => 6,
            _ => 0,
        } + if pointer { 2 } else { 0 }
            + if w & 2 != 0 { 2 } else { 0 };
        self.step2(bus, n, 0);
    }
}

/// Clocks besides the bus cycles, and how many of them can pass beside a write
/// that is still going on: the difference of the "cache case" and the "best case" in
/// section 8 of the MC68020 User's Manual.
type Time = (u8, u8);
/// By the first word of the instruction.
static TABLE: LazyLock<Box<[Time; 0x1_0000]>> = LazyLock::new(|| {
    let all: Vec<Time> = (0..0x1_0000).map(time).collect();
    all.into_boxed_slice().try_into().unwrap()
});

fn and(a: Time, b: Time) -> Time {
    (a.0 + b.0, a.1 + b.1)
}
/// Table 8.2.1: an operand is fetched.
fn fetch(mode: u32, r: u32, long: bool) -> Time {
    match (mode, r) {
        (0 | 1, _) => (0, 0),
        (2, _) => (1, 1),
        (3, _) => (1, 0),
        (4 | 5, _) | (7, 2) => (2, 2),
        (6, _) | (7, 3) => (4, 3),
        (_, 0 | 1) => (1, 1),
        _ if long => (4, 4),
        _ => (2, 2),
    }
}
/// 8.2.2: after an immediate number or another word.
fn fetch_after(mode: u32, r: u32, long: bool) -> Time {
    match (mode, r, long) {
        (0 | 1, ..) => [(2, 2), (4, 3)][long as usize],
        (2, ..) => (1, 1),
        (3, ..) => [(3, 2), (5, 3)][long as usize],
        (4 | 5, ..) | (7, 0 | 2, _) => [(2, 2), (4, 3)][long as usize],
        (6, ..) | (7, 3, _) => [(6, 5), (8, 6)][long as usize],
        (_, 1, _) => [(3, 3), (5, 4)][long as usize],
        _ => [(4, 4), (8, 7)][long as usize],
    }
}
/// 8.2.3: only the address is needed.
fn address(mode: u32, r: u32) -> Time {
    match (mode, r) {
        (0 | 1, _) => (0, 0),
        (6, _) | (7, 1 | 3) => (4, 3),
        _ => (2, 0),
    }
}
/// 8.2.4: and after another word.
fn address_after(mode: u32, r: u32) -> Time {
    match (mode, r) {
        (0..=2, _) => (2, 2),
        (3 | 4, _) | (7, 1) => (4, 2),
        (6, _) | (7, 3) => (6, 6),
        _ => (4, 3),
    }
}
/// 8.2.5
fn target(mode: u32, r: u32) -> Time {
    match (mode, r) {
        (2, _) | (7, 0 | 1) => (2, 2),
        (6, _) | (7, 3) => (6, 3),
        _ => (4, 3),
    }
}
/// 8.2.6. All of its rows and columns are sums like these.
fn moving(op: u32) -> Time {
    let (mode, r, to, to_r) = (op >> 3 & 7, op & 7, op >> 6 & 7, op >> 9 & 7);
    let indexed = to == 6;
    if mode < 2 || mode == 7 && r == 4 {
        let (n, head) = match (to, to_r) {
            (0 | 1, _) => (2, 2),
            (2, _) | (7, 0) => (1, 1),
            (3, _) => (1, 0),
            (4 | 5, _) => (2, 2),
            (6, _) => (4, 3),
            _ => (3, 1),
        };
        let long = op >> 12 == 2;
        let more = match (mode, long) {
            (0 | 1, _) => 0,
            (_, true) if indexed => 2,
            (_, true) => 4,
            _ if indexed => 0,
            _ => 2,
        };
        return (n + more, head + more);
    }
    let (n, head) = match (mode, r) {
        (2, _) | (7, 0 | 1) => (3, 3),
        (3, _) => (3, 2),
        (6, _) | (7, 3) => (6, 5),
        _ => (4, 4),
    };
    match (to, to_r) {
        (0 | 1, _) => (n, head),
        (6, _) | (7, 1) => (n, head - 2),
        _ => (n - 2, head - 2),
    }
}
/// The instructions: 8.2.7 to 8.2.16.
fn time(op: u32) -> Time {
    let (mode, r) = (op >> 3 & 7, op & 7);
    let memory = mode > 1;
    let long = op >> 6 & 3 == 2;
    let size = op >> 6 & 3;
    // With one operand in memory that is changed.
    let change = |ea: Time| if memory { and(ea, (1, 1)) } else { (2, 2) };
    match op >> 12 {
        0 if op & 0x138 == 0x108 => [(6, 2), (5, 3)][(op >> 7 & 1) as usize],
        0 if op & 0x100 != 0 || op >> 9 & 7 == 4 => {
            let ea = if op & 0x100 != 0 { fetch(mode, r, false) } else { fetch_after(mode, r, false) };
            match size {
                _ if !memory => (4, 3),
                0 => and(ea, (4, 0)),
                _ => and(ea, (1, 0)),
            }
        }
        0 if size == 3 => match op >> 9 & 7 {
            0..=2 => and(fetch_after(mode, r, false), (12, 2)),
            3 if memory => and(fetch_after(mode, r, false), (6, 2)),
            3 => (7, 1),
            _ if op & 0x3f == 0x3c => (13, 2),
            _ => and(address_after(mode, r), (9, 0)),
        },
        0 if op >> 9 & 7 == 7 => and(address_after(mode, r), (3, 0)),
        0 if op & 0x3f == 0x3c => (12, 3),
        0 => {
            let ea = fetch_after(mode, r, long);
            and(ea, if memory && op >> 9 & 7 != 6 { (1, 1) } else { (2, 2) })
        }
        1..=3 => moving(op),
        4 => line4(op, mode, r),
        5 if size == 3 => match (mode, r) {
            (0, _) => (4, 3),
            (1, _) => (0, 0), // see `dbcc`
            (7, 2) => (6, 3),
            (7, 3) => (8, 3),
            (7, 4) => (4, 3),
            _ => and(address(mode, r), (3, 0)),
        },
        5 => change(fetch(mode, r, false)),
        7 => (2, 2),
        8 | 0xc if size == 3 => {
            let n = match (op >> 12, op & 0x100 != 0) {
                (8, false) => 44,
                (8, true) => 56,
                _ => 27,
            };
            and(fetch(mode, r, false), (n, 2))
        }
        8 | 0xc if op & 0x130 == 0x100 => match (op >> 12, size, mode) {
            (_, 0, 0) => (4, 0),
            (_, 0, _) => (7, 2),
            (8, _, 1) => (7, 2),
            (8, 1, _) => (6, 3),
            (8, ..) => (8, 3),
            _ => (2, 2), // EXG
        },
        9 | 0xd if size == 3 => and(fetch(mode, r, op & 0x100 != 0), (2, 2)),
        9 | 0xd if op & 0x130 == 0x100 => [(2, 0), (3, 2)][mode as usize],
        0xb if size == 3 => and(fetch(mode, r, op & 0x100 != 0), (4, 3)),
        0xb if op & 0x138 == 0x108 => (3, 1),
        8 | 9 | 0xb..=0xd if op & 0x100 != 0 => change(fetch(mode, r, false)),
        8 | 9 | 0xb..=0xd => and(fetch(mode, r, long), (2, 2)),
        0xe if size == 3 && op & 0x800 == 0 => {
            let n = match (op >> 9 & 3, op & 0x100 != 0) {
                (3, _) => 4,
                (0, true) => 3,
                _ => 2,
            };
            and(fetch(mode, r, false), (n, 0))
        }
        0xe if size == 3 => {
            // TST, EXTU, CHG, EXTS, CLR, FFO, SET, INS
            let i = (op >> 8 & 7) as usize;
            if memory {
                and(address_after(mode, r), ([8, 10, 10, 10, 10, 21, 10, 8][i], 0))
            } else {
                ([6, 8, 12, 8, 12, 18, 12, 10][i], 3)
            }
        }
        0xe => match (op >> 3 & 3, op & 0x100 != 0) {
            (0, true) | (3, _) => (8, 3),
            (0, false) => (6, 3),
            (1, _) => (4 + (op >> 4 & 2) as u8, 3),
            _ => (12, 3),
        },
        _ => (0, 0), // branches, and the coprocessors
    }
}
fn line4(op: u32, mode: u32, r: u32) -> Time {
    let memory = mode > 1;
    if op & 0x100 != 0 {
        return match op >> 6 & 3 {
            3 if mode == 0 => (4, 3), // EXTB
            3 => and(address(mode, r), (2, 0)),
            k => and(fetch(mode, r, k == 0), (8, 0)),
        };
    }
    match op >> 6 & 0x3f {
        3 | 0xb if memory => and(address(mode, r), (2, 0)),
        3 | 0xb => (4, 3),
        0x13 => and(fetch(mode, r, false), (4, 0)),
        0x1b => and(fetch(mode, r, false), (8, 0)),
        8..=10 if memory => and(address(mode, r), (1, 1)), // CLR
        0..=0x1a if memory => and(fetch(mode, r, false), (1, 1)),
        0..=0x1a => (2, 2),
        0x20 if mode == 1 => (3, 2), // LINK.L
        0x20 if mode == 0 => (6, 0),
        0x20 => and(fetch(mode, r, false), (4, 0)), // not in the table
        0x21 if mode == 0 => (4, 3),
        0x21 => and(address(mode, r), (2, 2)),
        0x22 | 0x23 if mode == 0 => (4, 3),
        0x22 | 0x23 => and(address_after(mode, r), (4, 0)), // MOVEM
        0x32 | 0x33 => and(address_after(mode, r), (8, 0)),
        k @ 0x28..=0x2a => and(fetch(mode, r, k == 0x2a), (2, 2)),
        0x2b if memory => and(address(mode, r), (6, 0)),
        0x2b => (4, 3),
        k @ (0x30 | 0x31) => {
            let ea = if (mode, r) == (7, 4) { (6, 6) } else { fetch_after(mode, r, false) };
            // DIVS: 12 more.
            and(ea, if k == 0x30 { (43, 2) } else { (78, 2) })
        }
        0x39 => match op & 0x3f {
            0x10..=0x17 => (2, 2),
            0x18..=0x1f => (3, 1),
            0x20..=0x2f => (2, 2),
            0x31 => (2, 0),
            0x32 => (8, 0),
            0x34 | 0x35 => (7, 1),
            0x36 => (4, 3),
            0x37 => (8, 1),
            0x3a => (6, 3),
            0x3b => (12, 3),
            _ => (0, 0),
        },
        0x3a => and(target(mode, r), (2, 2)),
        0x3b => and(target(mode, r), (4, 3)),
        _ => (0, 0),
    }
}
