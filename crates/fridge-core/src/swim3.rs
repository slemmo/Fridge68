//! SWIM3, the floppy controller of the Power Macs: it finds a sector by itself,
//! and AMIC moves its data.
//!
//! Simulated per sector, like New Age. On Apple's own disks the driver works
//! with the 6-bit values of a sector. For writing, memory holds everything that
//! goes to the disk, with $99 before marks and commands to the chip. Time is in clocks of the shared chips.

use crate::gcr::{read_code, BIT_CLOCKS};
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
const FORMATTING: u8 = 0x40;
const GO_STEP: u8 = 0x80;
// Setup.
const GCR: u8 = 4;
// Errors.
const UNDERRUN: u8 = 1;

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
    /// The track is written; the end of it is at `access_due`.
    formatted: bool,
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

/// What the driver wants on the disk.
#[derive(Default)]
struct Stream {
    sectors: Vec<Written>,
    /// Bytes on the disk, in all and up to the end of the first address.
    len: u64,
    first: u64,
}
struct Written {
    /// Track, side and number, if an address came before the data.
    address: Option<[u8; 3]>,
    tag: Vec<u8>,
    data: Vec<u8>,
}
impl Stream {
    /// None if memory ends before the stream does.
    fn read(memory: &mut impl Memory, gcr: bool) -> Option<Self> {
        let mut next = || {
            let mut b = [0];
            (memory.get(&mut b).0 == 1).then_some(b[0])
        };
        let mut out = Self::default();
        let mut address = None;
        let mut last = [0; 3];
        loop {
            let b = next()?;
            out.len += 1;
            last = [last[1], last[2], b];
            let mut take = |n: usize| (0..n).map(|_| next()).collect::<Option<Vec<u8>>>();
            let mut addressed = |out: &mut Self, a| {
                address = Some(a);
                if out.first == 0 {
                    out.first = out.len;
                }
            };
            if b == 0x99 {
                match take(1)?[0] {
                    0x08 => return Some(out),
                    0x04 => out.len += 1,
                    0xfe => {
                        let a = take(4)?;
                        out.len += 6;
                        addressed(&mut out, [a[0], a[1], a[2].wrapping_sub(1)]);
                    }
                    0x0f => {
                        out.len += 511;
                        let data = take(512)?;
                        out.sectors.push(Written { address: address.take(), tag: vec![0; 12], data });
                    }
                    _ => {}
                }
            } else if gcr && last == [0xd5, 0xaa, 0] {
                let a = take(5)?;
                out.len += 5;
                addressed(&mut out, [a[0] | (a[2] & 1) << 6, a[2] >> 5, a[1]]);
            } else if gcr && last == [0xd5, 0xaa, 0x0b] {
                let code = take(704)?;
                out.len += 704;
                let address = address.take();
                if let Some(body) = read_code(&code[1..]) {
                    out.sectors.push(Written { address, tag: body[..12].into(), data: body[12..].into() });
                }
            }
        }
    }
}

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
            formatted: false,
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
                    (self.access_due, self.found, self.formatted) = (u64::MAX, None, false);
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
                    if self.mode & FORMATTING != 0 {
                        self.access_due = now + 1;
                    } else {
                        self.look(drives, now);
                    }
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
    /// Write a whole track. Returns when that is done.
    fn format(&mut self, drives: &mut [Drive; 3], u: usize, memory: &mut impl Memory, now: u64) -> u64 {
        let d = &mut drives[u];
        let (track, side, gcr) = (d.track, (self.mode & HEAD != 0) as usize, self.regs[SETUP] & GCR != 0);
        let stream = Stream::read(memory, gcr).unwrap_or_else(|| {
            self.error |= UNDERRUN;
            Stream::default()
        });
        let Some(disk) = d.disk.as_mut() else { return now + MS };
        if (disk.mfm_sectors() == 0) == gcr {
            for s in &stream.sectors {
                if let Some([t, h, n]) = s.address {
                    if (t as usize, h as usize) == (track, side) {
                        disk.put_tagged(track, side, n as usize, &s.tag, &s.data);
                    }
                }
            }
        }
        if !gcr {
            // From one index pulse to the next.
            return (now / (200 * MS) + 2) * (200 * MS);
        }
        // The driver writes more than fits on the track, and then measures how
        // long it takes the first sector to come round. Our sectors have fixed
        // places, so the end moves instead.
        let byte = 8 * BIT_CLOCKS;
        let turn = crate::gcr::track_bits(track) as u64 * BIT_CLOCKS;
        let end = now + stream.len * byte;
        let pause = (turn + stream.first * byte).saturating_sub(stream.len * byte);
        match next_sector(d, end - end.min(turn / 2) + pause, |n| n == 0) {
            Some((_, start, _)) => (start + ADDRESS).saturating_sub(pause).max(now + 1) + (pause == 0) as u64 * 9,
            None => end,
        }
    }
    fn access(&mut self, drives: &mut [Drive; 3], memory: &mut impl Memory, now: u64) {
        self.access_due = u64::MAX;
        let Some(u) = self.unit() else { return };
        let d = &mut drives[u];
        let (track, side) = (d.track, (self.mode & HEAD != 0) as usize);
        if self.mode & FORMATTING != 0 {
            if std::mem::take(&mut self.formatted) {
                self.causes |= SECTOR_DONE;
                self.mode &= !GO;
                return;
            }
            self.formatted = true;
            self.access_due = self.format(drives, u, memory, now);
            return;
        }
        if let Some(number) = self.found.take() {
            let Some(disk) = d.disk.as_mut() else { return };
            let n = number.wrapping_sub((disk.mfm_sectors() != 0) as u8) as usize;
            if self.mode & WRITE != 0 {
                let stream = Stream::read(memory, self.regs[SETUP] & GCR != 0);
                match stream.as_ref().and_then(|s| s.sectors.first()) {
                    Some(s) => disk.put_tagged(track, side, n, &s.tag, &s.data),
                    None => self.error |= UNDERRUN,
                }
            } else if disk.mfm_sectors() == 0 {
                disk.sector_code(track, side, n).map(|s| memory.put(&s));
            } else {
                disk.sector(track, side, n).map(|s| memory.put(s));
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

state!(Swim3 { regs, mode, phases, causes, error, wanted, found, formatted, timer_due, step_due, access_due });
