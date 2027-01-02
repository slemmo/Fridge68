//! SWIM3, the floppy controller of the Power Macs: it finds a sector by itself,
//! and AMIC moves its data.
//!
//! Simulated per sector, like New Age. Time is in clocks of the shared chips.

use crate::iwm::Drive;
use crate::newage::{next_sector, Memory};
use fridge_cpu::state;

const MS: u64 = 7834;
const STEP: u64 = MS * 80 / 1000;
/// From the start of a sector to the end of its address.
const ADDRESS: u64 = MS / 5;

// Mode.
const INTERRUPTS: u8 = 1;
const DRIVE_1: u8 = 2;
const DRIVE_2: u8 = 4;
const GO: u8 = 8;
const WRITE: u8 = 0x10;
const HEAD: u8 = 0x20;
const GO_STEP: u8 = 0x80;
// Causes of an interrupt.
const TIMER: u8 = 1;
const STEPPED: u8 = 2;
const ID_READ: u8 = 4;
const SECTOR_DONE: u8 = 8;

#[derive(Debug)]
pub struct Swim3 {
    regs: [u8; 16],
    mode: u8,
    phases: u8,
    causes: u8,
    error: u8,
    wanted: Option<u8>,
    /// The address of a sector has passed, and its data ends at `access_due`.
    found: Option<u8>,
    timer_due: u64,
    step_due: u64,
    access_due: u64,
}

const PARAMETER: usize = 3;
const PHASES: usize = 4;
const SETUP: usize = 5;
const STEPS: usize = 9;
const TRACK: usize = 10;
const SECTOR: usize = 11;
const FORMAT: usize = 12;
const FIRST: usize = 13;
const COUNT: usize = 14;
const MASK: usize = 15;

impl Swim3 {
    pub fn new() -> Self {
        let mut regs = [0; 16];
        (regs[TRACK], regs[SECTOR], regs[FIRST]) = (0xff, 0x7f, 0xff);
        Self {
            regs,
            mode: 0,
            phases: 0,
            causes: 0,
            error: 0,
            wanted: None,
            found: None,
            timer_due: u64::MAX,
            step_due: u64::MAX,
            access_due: u64::MAX,
        }
    }
    pub fn irq(&self) -> bool {
        self.mode & INTERRUPTS != 0 && self.causes & self.regs[MASK] != 0
    }
    pub fn due(&self) -> u64 {
        self.timer_due.min(self.step_due).min(self.access_due)
    }
    fn unit(&self) -> Option<usize> {
        match self.mode & (DRIVE_1 | DRIVE_2) {
            DRIVE_1 => Some(0),
            DRIVE_2 => Some(1),
            _ => None,
        }
    }
    /// A register of the drive: CA2 CA1 CA0 SEL.
    fn place(&self) -> u8 {
        let p = self.phases;
        (p >> 2 & 1) << 3 | (p >> 1 & 1) << 2 | (p & 1) << 1 | (self.mode & HEAD != 0) as u8
    }

    pub fn read(&mut self, reg: usize, drives: &[Drive; 3], now: u64) -> u8 {
        match reg {
            1 if self.timer_due != u64::MAX => ((self.timer_due - now) * 1000 / MS) as u8,
            1 => 0,
            2 => std::mem::take(&mut self.error),
            PHASES => self.phases,
            6 => self.mode,
            7 => {
                let line = self.unit().is_none_or(|u| drives[u].sense(self.place(), now));
                (line as u8) * 0xc | self.irq() as u8
            }
            8 => std::mem::take(&mut self.causes),
            _ => self.regs[reg],
        }
    }
    pub fn write(&mut self, reg: usize, v: u8, drives: &mut [Drive; 3], now: u64) {
        match reg {
            1 => self.timer_due = if v == 0 { u64::MAX } else { now + v as u64 * MS / 1000 + 1 },
            PHASES => {
                let was = std::mem::replace(&mut self.phases, v & 15);
                if v & !was & 8 != 0 {
                    if let Some(u) = self.unit() {
                        drives[u].command(self.place(), now);
                    }
                }
            }
            6 => {
                self.mode &= !v;
                if v & GO != 0 {
                    (self.access_due, self.found) = (u64::MAX, None);
                }
                if v & GO_STEP != 0 {
                    self.step_due = u64::MAX;
                }
            }
            7 => {
                let new = v & !self.mode;
                self.mode |= v;
                if new & GO_STEP != 0 {
                    self.step_due = now + 1;
                }
                if new & GO != 0 {
                    (self.wanted, self.found) = (Some(self.regs[FIRST]), None);
                    self.look(drives, now);
                }
            }
            PARAMETER | SETUP | STEPS | FORMAT | FIRST | COUNT | MASK => self.regs[reg] = v,
            _ => {}
        }
    }

    /// Wait for the next address on the track.
    fn look(&mut self, drives: &[Drive; 3], now: u64) {
        self.access_due = u64::MAX;
        let Some(d) = self.unit().map(|u| &drives[u]) else { return };
        let side = (self.mode & HEAD != 0) as usize;
        if d.motor && d.disk.as_ref().is_some_and(|f| side < f.sides() && (f.mfm_sectors() != 0) == d.mfm) {
            let (_, start, _) = next_sector(d, now.max(d.ready_at), |_| true).unwrap();
            self.access_due = start + ADDRESS;
        }
    }
    pub fn event(&mut self, drives: &mut [Drive; 3], memory: &mut impl Memory) {
        let now = self.due();
        if self.timer_due == now {
            self.timer_due = u64::MAX;
            self.causes |= TIMER;
        }
        if self.step_due == now {
            self.step_due = u64::MAX;
            if self.regs[STEPS] != 0 {
                if let Some(u) = self.unit() {
                    drives[u].command(self.place(), now);
                }
                self.regs[STEPS] -= 1;
                if self.regs[STEPS] == 0 {
                    self.causes |= STEPPED;
                } else {
                    self.step_due = now + STEP;
                }
            }
        }
        if self.access_due == now {
            self.access(drives, memory, now);
        }
    }
    fn access(&mut self, drives: &mut [Drive; 3], memory: &mut impl Memory, now: u64) {
        self.access_due = u64::MAX;
        let Some(u) = self.unit() else { return };
        let d = &mut drives[u];
        let (track, side) = (d.track, (self.mode & HEAD != 0) as usize);
        if let Some(number) = self.found.take() {
            let Some(disk) = d.disk.as_mut() else { return };
            let n = number.wrapping_sub((disk.mfm_sectors() != 0) as u8) as usize;
            if self.mode & WRITE == 0 {
                if let Some(s) = disk.sector(track, side, n) {
                    memory.put(s);
                }
            }
            self.regs[COUNT] = self.regs[COUNT].wrapping_sub(1);
            if self.regs[COUNT] == 0 {
                self.causes |= SECTOR_DONE;
                self.mode &= !GO;
                return;
            }
            self.wanted = None;
            return self.look(drives, now);
        }
        let Some((number, _, end)) = next_sector(d, now - ADDRESS - 1, |_| true) else { return };
        let Some(disk) = &d.disk else { return };
        self.regs[TRACK] = track as u8 | (side as u8) << 7;
        self.regs[SECTOR] = number | 0x80;
        self.regs[FORMAT] = if disk.mfm_sectors() != 0 { 2 } else { disk.format() };
        self.causes |= ID_READ;
        if self.wanted.is_none_or(|w| w == number) && self.regs[COUNT] != 0 {
            self.found = Some(number);
            self.access_due = end;
        } else {
            self.look(drives, now);
        }
    }
}

state!(Swim3 { regs, mode, phases, causes, error, wanted, found, timer_due, step_due, access_due });
