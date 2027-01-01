//! The 68040's pipeline: how long instructions take, and what overlaps.
//!
//! An instruction works out its address, fetches its operand and executes, each
//! in a stage of its own. A short instruction can so hide behind a long one. The
//! clocks are those of the M68040 User's Manual, section 10, and for the
//! arithmetic with memory operands of the MC68040 Designer's Handbook, section 2.
//! They hold for operands in the cache; bus cycles come on top.

use super::{Bus32, Cpu};
use crate::state;
use std::sync::LazyLock;

/// Clocks in the address stage, clocks that the execute stage would wait for it
/// if it had nothing else to do, and clocks there. `locked`: the address stage
/// stays with the instruction until it executes.
#[derive(Clone, Copy, Debug)]
pub(super) struct Time {
    pub address: u8,
    pub lead: u8,
    pub execute: u8,
    pub locked: bool,
}
const fn t(address: u8, lead: u8, execute: u8) -> Time {
    Time { address, lead, execute, locked: false }
}
const fn locked(address: u8, lead: u8, execute: u8) -> Time {
    Time { address, lead, execute, locked: true }
}

/// By the first word of the instruction.
pub(super) type Table = [Time; 0x1_0000];
pub(super) static TABLE: LazyLock<Box<Table>> = LazyLock::new(|| {
    let all: Vec<Time> = (0..0x1_0000).map(time).collect();
    all.into_boxed_slice().try_into().unwrap()
});

/// Kinds of addresses with times of their own.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Data,
    Address,
    At,
    Step,
    Offset,
    Absolute,
    Relative,
    Indexed,
    RelativeIndexed,
    Immediate,
}
use Kind::*;
fn kind(mode: u32, r: u32) -> Kind {
    match (mode, r) {
        (0, _) => Data,
        (1, _) => Address,
        (2, _) => At,
        (3 | 4, _) => Step,
        (5, _) => Offset,
        (6, _) => Indexed,
        (_, 0 | 1) => Absolute,
        (_, 2) => Relative,
        (_, 3) => RelativeIndexed,
        _ => Immediate,
    }
}
/// Arithmetic with one operand in memory, that takes `execute` clocks. `two`: with
/// these addresses it needs a second clock.
fn operate(k: Kind, two: &[Kind], execute: u8) -> Time {
    match k {
        Relative => t(3, 2, execute),
        Indexed => locked(3, 0, execute + 2),
        RelativeIndexed => locked(5, 1, execute + 3),
        k if two.contains(&k) => t(2, 1, execute),
        _ => t(1, 0, execute),
    }
}
/// MOVE: table 2-5 of the handbook.
fn moving(from: Kind, to: Kind) -> Time {
    let n = match (from, to) {
        (Indexed, Data) | (Indexed, At) => 4,
        (Indexed, Address) => 4,
        (Indexed, Indexed) => 8,
        (Indexed, _) => 5,
        (RelativeIndexed, Data | Address | At) => 5,
        (RelativeIndexed, Indexed) => 9,
        (RelativeIndexed, _) => 6,
        (Relative, Indexed) => 8,
        (Relative, Offset | Absolute) => 4,
        (Relative, _) => 3,
        (_, Data | Address) => 1,
        (Data | Immediate, Indexed) | (Address, Indexed) => 3,
        (_, Indexed) => 4,
        (Data, _) => 1,
        (Address | At, At | Absolute) => 1,
        (Absolute | Immediate, At) => 1,
        _ => 2,
    };
    if from == Indexed || from == RelativeIndexed || to == Indexed {
        locked(n, 0, n)
    } else {
        t(n, n - 1, 1)
    }
}

fn time(op: u32) -> Time {
    let (mode, r) = (op >> 3 & 7, op & 7);
    let k = kind(mode, r);
    let memory = !matches!(k, Data | Address);
    const STEP: [Kind; 2] = [Step, Offset];
    const FAR: [Kind; 3] = [Step, Offset, Absolute];
    match op >> 12 {
        1..=3 => {
            let to = kind(op >> 6 & 7, op >> 9 & 7);
            let mut v = moving(k, to);
            // MOVEA.W extends the sign.
            if op >> 12 == 3 && to == Address && !matches!(k, Data | Immediate) {
                v.execute += 1;
            }
            v
        }
        0 if op & 0x138 == 0x108 => t(1, 0, 1),
        0 if op & 0x100 != 0 || op >> 9 & 7 == 4 => {
            // Bits, by a register or by a number that follows.
            let by_register = (op & 0x100 != 0) as u8;
            let change = if op >> 6 & 3 == 0 { 0 } else { 2 };
            match k {
                Offset | Absolute if by_register == 0 => t(2, 1, 1 + change),
                Indexed => locked(3, 0, 3 + by_register + change),
                RelativeIndexed => locked(5, 1, 4 + by_register + change),
                Relative => t(3, 2, 1 + by_register + change),
                _ => t(1, 0, 1 + by_register + change),
            }
        }
        0 => operate(k, &FAR, 1),
        4 => line4(op, k, mode),
        5 if op & 0xc0 == 0xc0 => match (mode, r) {
            (1, _) => locked(4, 0, 4), // DBcc; changed if it loops
            (7, 2..=4) => locked(5, 0, 5),
            (6, _) => locked(4, 0, 5),
            _ => t(1, 0, 2),
        },
        5 => operate(k, &STEP, 1),
        6 if op >> 8 & 15 == 1 => t(2, 1, 1),
        6 => t(3, 0, 1), // changed if it branches
        8 | 0xc if op & 0xc0 == 0xc0 => {
            let signed = op & 0x100 != 0;
            if op & 0x4000 != 0 {
                operate(k, &[], if signed { 16 } else { 14 })
            } else if k == Indexed || k == RelativeIndexed {
                locked(11, 0, 30)
            } else {
                locked(8, 0, 27)
            }
        }
        0xc if op & 0x1f8 == 0x188 => t(1, 0, 1), // EXG Dy,Ax
        0xc if op & 0x1f8 == 0x148 => t(2, 1, 1),
        0xc if op & 0x1f8 == 0x140 => t(1, 0, 1),
        0xb if op & 0xc0 == 0xc0 => operate(k, &STEP, 1),
        0xb if op & 0x138 == 0x108 => t(3, 1, 2), // CMPM
        9 | 0xd if op & 0xc0 == 0xc0 => match k {
            Indexed => locked(4, 0, 5),
            RelativeIndexed => locked(5, 1, 5),
            Relative => t(3, 2, 2),
            // The two rows are printed like this.
            Data => t(1, 0, if op >> 12 == 9 { 1 } else { 2 }),
            Address | Immediate => t(1, 0, if op >> 12 == 9 { 2 } else { 1 }),
            Step | Offset => t(2, 1, 2),
            _ => t(1, 0, 2),
        },
        // ADDX and SUBX in memory: taken to be like CMPM.
        9 | 0xd if op & 0x138 == 0x108 => t(3, 1, 2),
        8..=0xd => operate(k, &[], 1),
        0xe if op & 0xc0 == 0xc0 => {
            if op & 0x800 != 0 {
                return bits(op, k);
            }
            let left = op & 0x100 != 0;
            let n = match (op >> 9 & 3, left) {
                (0, true) | (3, _) => 3,
                _ => 2,
            };
            if memory && k == Indexed {
                locked(3, 0, n + 2)
            } else {
                t(1, 0, n)
            }
        }
        0xe => {
            let left = op & 0x100 != 0;
            let n = match (op >> 3 & 3, left) {
                (0, true) | (3, _) => 3,
                (2, _) => 5,
                _ => 2,
            };
            t(1, 0, n + (op & 0x20 != 0) as u8)
        }
        0xf if op >> 9 & 7 == 1 => floating(op, k),
        _ => t(1, 0, 1),
    }
}
fn line4(op: u32, k: Kind, mode: u32) -> Time {
    if op & 0x1c0 == 0x1c0 {
        return match k {
            _ if mode == 0 => t(1, 0, 1), // EXTB
            Offset => t(2, 1, 1),
            Relative => t(4, 3, 1),
            Indexed => locked(4, 0, 4),
            RelativeIndexed => locked(5, 1, 4),
            _ => t(1, 0, 1),
        };
    }
    match op >> 6 & 0x3f {
        0x21 => match k {
            Data => t(1, 0, 2), // SWAP
            Relative => t(4, 3, 1),
            Indexed => locked(4, 1, 3),
            RelativeIndexed => locked(6, 2, 4),
            _ => t(2, 1, 1),
        },
        0x22 if mode == 0 => t(1, 0, 2),
        0x23 if mode == 0 => t(1, 0, 1),
        // MOVEM: the registers are counted later.
        0x22 | 0x23 if k == Indexed => locked(9, 2, 7),
        0x22 | 0x23 => locked(2, 1, 1),
        0x32 | 0x33 => match k {
            Relative => locked(4, 2, 2),
            Indexed | RelativeIndexed => locked(10, 2, 8),
            _ => locked(3, 1, 2),
        },
        0x2b => match k {
            Data => t(1, 0, 2),
            Indexed => locked(27, 0, 27),
            _ => locked(26, 2, 24),
        },
        0x30 => operate(k, &[Offset, Absolute], 20),
        0x31 => match k {
            Offset | Absolute => locked(11, 2, 44),
            Immediate => locked(10, 1, 44),
            Indexed | RelativeIndexed => locked(12, 0, 47),
            _ => locked(9, 0, 44),
        },
        0x39 => match op & 0x3f {
            0..=15 => t(1, 0, 1), // the exception has its own time
            0x10..=0x17 => t(3, 2, 1),
            0x18..=0x1f => t(2, 1, 1),
            0x31 => locked(8, 1, 7),
            0x33 => locked(2, 0, 13),
            0x34 | 0x35 | 0x37 => locked(5, 0, 5),
            0x36 => locked(5, 0, 5),
            _ => t(1, 0, 1),
        },
        0x3a | 0x3b => match k {
            Offset => t(4, 3, 1),
            Relative => t(6, 5, 1),
            Indexed => locked(6, 0, 6),
            RelativeIndexed => locked(7, 1, 6),
            _ => t(3, 2, 1),
        },
        _ => operate(k, &[], 1),
    }
}
/// Bit fields, by constants inside a long word.
fn bits(op: u32, k: Kind) -> Time {
    // 0 TST, 1 EXTU, 2 CHG, 3 EXTS, 4 CLR, 5 FFO, 6 SET, 7 INS
    let (register, memory) = match op >> 8 & 7 {
        0 => ((1, 3), 7),
        1 | 3 => ((1, 4), 7),
        5 => ((3, 6), 9),
        7 => ((2, 5), 7),
        _ => ((3, 6), 8),
    };
    match k {
        Data => locked(register.0, 0, register.1),
        Indexed | RelativeIndexed => locked(10, 0, memory + 3),
        _ => locked(9, 2, memory),
    }
}
/// What a floating-point instruction needs of the integer unit. FMOVE to memory
/// and FMOVEM set their own.
fn floating(op: u32, k: Kind) -> Time {
    match (op >> 6 & 7, k) {
        (0, Absolute) => t(3, 1, 2),
        (0, Indexed | RelativeIndexed) => locked(5, 0, 5),
        (0, Data) => t(2, 1, 2),
        (0, _) => t(2, 0, 2),
        (1, Address) => locked(11, 1, 9),
        (1, Data) => locked(5, 0, 6),
        (1, _) => locked(4, 0, 5),
        (2 | 3, _) => locked(6, 0, 6), // and 1 if it branches
        (4, _) => locked(12, 1, 11),
        (5, _) => locked(13, 1, 12),
        _ => t(1, 0, 1),
    }
}

/// FMOVE to memory: a `whole` number, or a real one, perhaps `extended`.
pub(super) fn storing(whole: bool, extended: bool, mode: u32, r: u32) -> Time {
    let k = kind(mode, r);
    let more = extended as u8;
    match k {
        Data if whole => t(9, 9, 3),
        Indexed if whole => t(8, 6, 5),
        _ if whole => t(8, 9, 2),
        Data => t(2, 1, 3),
        Indexed => locked(5 + more, 0, 5 + more),
        _ if extended => t(4, 1, 3),
        Absolute => t(3, 1, 2),
        _ => t(2, 1, 2),
    }
}

#[derive(Clone, Debug)]
pub(super) struct Pipeline {
    table: &'static Table,
    /// Of the instruction being executed.
    pub time: Time,
    /// When the last instruction starts to execute, and when it is done.
    starts: u64,
    ends: u64,
    /// Address registers that this instruction changes at its very end.
    late: u8,
    /// When a change of an address register can be used.
    ready: [u64; 8],
}
impl Default for Pipeline {
    fn default() -> Self {
        Self { table: &TABLE, time: t(1, 0, 1), starts: 0, ends: 0, late: 0, ready: [0; 8] }
    }
}

impl<const G: u32> Cpu<G> {
    #[inline(always)]
    pub(super) fn enter<B: Bus32>(&mut self, bus: &mut B, op: u32) {
        if Self::M020 {
            self.enter2(bus, op);
        }
        if Self::M040 {
            self.pipe.time = self.pipe.table[op as u16 as usize];
        }
    }
    /// The time for the processor, which may be ahead of its last bus cycle.
    #[inline(always)]
    pub(super) fn instant<B: Bus32>(&self, bus: &B) -> u64 {
        bus.processor_clocks().saturating_sub(self.overlap as u64)
    }
    /// More clocks in both stages.
    #[inline(always)]
    pub(super) fn longer(&mut self, address: u8, execute: u8) {
        if Self::M040 {
            self.pipe.time.address += address;
            self.pipe.time.execute += execute;
        }
    }
    /// The instruction leaves the address stage.
    #[inline(always)]
    pub(super) fn leave<B: Bus32>(&mut self, bus: &mut B) {
        if !Self::M040 {
            return;
        }
        let now = self.instant(bus);
        let p = &mut self.pipe;
        let own = now + 2 + p.time.lead as u64;
        let starts = own.max(p.ends);
        let mut clocks = p.time.address as u64;
        if p.time.locked {
            clocks += starts - own;
        }
        // The stage between the two holds one instruction.
        clocks = clocks.max(p.starts.saturating_sub(now));
        p.starts = starts;
        p.ends = starts + p.time.execute as u64;
        if p.late != 0 {
            for r in 0..8 {
                if p.late >> r & 1 != 0 {
                    p.ready[r] = p.ends;
                }
            }
            p.late = 0;
        }
        self.work(bus, clocks as u32);
    }
    /// Change an address register in the last stage.
    #[inline(always)]
    pub(super) fn set_a(&mut self, r: usize, v: u32) {
        self.a[r] = v;
        if Self::M040 {
            self.pipe.late |= 1 << r;
        }
    }
    /// An address waits for a register that is still being worked out. The manual
    /// gives no clocks for this; they follow from the stages.
    #[inline(always)]
    pub(super) fn settle<B: Bus32>(&mut self, bus: &mut B, r: usize) {
        if Self::M040 {
            let left = self.pipe.ready[r].saturating_sub(self.instant(bus));
            if left != 0 {
                self.work(bus, left as u32);
            }
        }
    }
}

state!(Time { address, lead, execute, locked });
state!(Pipeline { time, starts, ends, late, ready; skip table });
