//! New Age, the floppy controller of the 840AV: a NEC 72070 that takes whole
//! commands ("read these sectors") and works the SuperDrive by itself.
//!
//! Simulated per sector: each one passes the head at its place in the
//! revolution, and its data crosses to memory in one go at its end. Time is in
//! clocks of the shared chips, 7.8336 MHz.
//!
//! Missing: Raw Dump, transfers without the PSC, and tag bytes.

use crate::gcr;
use crate::iwm::Drive;
use fridge_cpu::state;

const MS: u64 = 7834;
const MOTOR_START: u64 = 400 * MS;
// Estimates, within the limits of the chip's specification.
const STEP: u64 = 3 * MS;
const SETTLE: u64 = 12 * MS;
const NEW_MODE: u64 = 200 * MS;
/// Commands to the drive that move nothing.
const SHORT: u64 = MS / 10;
/// The chip gives up looking for an address after this long.
const SEARCH: u64 = 400 * MS;
/// How often it looks for disks going in or out, and its rest after a find.
const POLL: u64 = 20 * MS;
const POLL_REST: u64 = 100 * MS;
/// How long a sector's data can wait for the PSC.
const LATE: u64 = MS / 4;

// Main status.
const READY: u8 = 0x80;
const TO_HOST: u8 = 0x40;
const BUSY: u8 = 0x10;

// Status 0.
const ABNORMAL: u8 = 0x40;
const INVALID: u8 = 0x80;
const DISK_CHANGE: u8 = 0xc0;
const SEEK_END: u8 = 0x20;
const CHECK: u8 = 0x10;
const NOT_READY: u8 = 8;
const NO_DISK: u8 = 2;
// Status 1.
const END_OF_TRACK: u8 = 0x80;
const OVERRUN: u8 = 0x10;
const NO_DATA: u8 = 4;
const PROTECTED: u8 = 2;
const NO_ADDRESS: u8 = 1;

/// The PSC's side of a transfer.
pub trait Memory {
    /// Up to so many bytes to memory: how many went, and if the count ran out.
    fn put(&mut self, data: &[u8]) -> (usize, bool);
    fn get(&mut self, data: &mut [u8]) -> (usize, bool);
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Phase {
    #[default]
    Command,
    Execution,
    Result,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Work {
    #[default]
    Nothing,
    /// A command to the drive ends with this status.
    Drive(u8),
    ReadId,
    Read,
    Write,
    Format,
    /// Nothing was found. The status bytes 0 and 1.
    Fail(u8, u8),
}

#[derive(Debug, Default)]
pub struct NewAge {
    phase: Phase,
    bytes: Vec<u8>,
    results: Vec<u8>,
    work: Work,
    irq: bool,
    /// Status for Sense Interrupt Status, and the cylinder after a seek.
    pending: Option<(u8, Option<u8>)>,
    seeking: [bool; 2],
    enabled: Option<usize>,
    cylinder: [u8; 2],
    /// If the host knows of a disk in the drive.
    seen: [bool; 2],
    /// The sector being looked for, and when its data must have gone.
    sector: u8,
    late_at: u64,
    work_due: u64,
    poll_due: u64,
}

/// How many bytes a command has.
fn length(op: u8) -> usize {
    match op & 0x1f {
        0x08 if op == 0x08 => 1,
        0x03 if op == 0x03 => 3,
        0x13 if op == 0x13 => 4,
        0x12 if matches!(op, 0x12 | 0x32 | 0x52) => 2,
        0x04 | 0x07 if op < 0x20 => 2,
        0x0f if op == 0x0f => 3,
        0x0a if op & 0xa0 == 0 => 2,
        0x05 | 0x06 => 9,
        0x0d if op & 0x80 == 0 => 6,
        0x01 if op & 0x80 == 0 => 5,
        0x1e if op & 0x80 == 0 => 8,
        0x1a | 0x1b | 0x0b if op & 0x60 == 0 => 2,
        0x1c if op & 0xa0 == 0 => 2,
        _ => 1,
    }
}

/// How the sectors of a track lie under the head: how many, the time of one
/// revolution, and the number of the sector in each place.
fn layout(d: &Drive) -> (u64, u64, impl Fn(u64) -> u8) {
    let mfm = d.disk.as_ref().map_or(0, |f| f.mfm_sectors());
    let n = if mfm != 0 { mfm } else { gcr::sectors_on(d.track) };
    let turn = if mfm != 0 { 200 * MS } else { gcr::track_bits(d.track) as u64 * gcr::BIT_CLOCKS };
    let number = move |place: u64| match place as usize % n {
        p if mfm != 0 => p as u8 + 1,
        p if p % 2 == 0 => (p / 2) as u8,
        p => (n.div_ceil(2) + p / 2) as u8,
    };
    (n as u64, turn, number)
}
/// The first sector from now on that `wanted` accepts: its number, when it
/// begins and when it is over.
pub(crate) fn next_sector(d: &Drive, now: u64, wanted: impl Fn(u8) -> bool) -> Option<(u8, u64, u64)> {
    let (n, turn, number) = layout(d);
    let start = |i: u64| (i * turn).div_ceil(n);
    let first = (now * n).div_ceil(turn);
    (first..first + n).find(|&i| wanted(number(i))).map(|i| (number(i), start(i), start(i) + turn / n * 15 / 16))
}

impl NewAge {
    pub fn new() -> Self {
        Self { work_due: u64::MAX, ..Self::default() }
    }
    pub fn irq(&self) -> bool {
        self.irq
    }
    pub fn due(&self) -> u64 {
        self.work_due.min(if self.enabled.is_none() { self.poll_due } else { u64::MAX })
    }

    // ---- registers --------------------------------------------------------------------

    pub fn status(&self) -> u8 {
        let seeking = self.seeking[0] as u8 | (self.seeking[1] as u8) << 1;
        seeking
            | match self.phase {
                Phase::Command if self.bytes.is_empty() => READY,
                Phase::Command => READY | BUSY,
                Phase::Execution => BUSY,
                Phase::Result => READY | TO_HOST | BUSY,
            }
    }
    /// The data rate register. Only its reset matters here.
    pub fn control(&mut self, v: u8) {
        if v & 0x80 != 0 {
            *self = Self { seen: self.seen, cylinder: self.cylinder, poll_due: self.poll_due, ..Self::new() };
        }
    }
    pub fn read(&mut self) -> u8 {
        if self.phase != Phase::Result {
            return 0;
        }
        self.irq = false;
        let v = self.results.remove(0);
        if self.results.is_empty() {
            self.phase = Phase::Command;
        }
        v
    }
    pub fn write(&mut self, v: u8, drives: &mut [Drive; 3], now: u64) {
        if self.phase != Phase::Command {
            return;
        }
        self.irq = false;
        self.bytes.push(v);
        if self.bytes.len() == length(self.bytes[0]) {
            let c = std::mem::take(&mut self.bytes);
            self.command(&c, drives, now);
        }
    }

    // ---- commands ---------------------------------------------------------------------

    fn answer(&mut self, bytes: &[u8]) {
        self.results = bytes.to_vec();
        self.phase = Phase::Result;
    }
    /// The drive is busy until a time, and the command ends with this status.
    fn drive_until(&mut self, at: u64, status: u8) {
        self.work = Work::Drive(status);
        self.work_due = at;
        self.phase = Phase::Execution;
    }
    fn start(&mut self, work: Work, at: u64) {
        self.work = work;
        self.work_due = at;
        self.phase = Phase::Execution;
    }
    fn command(&mut self, c: &[u8], drives: &mut [Drive; 3], now: u64) {
        let on = c[0] & 0x80 != 0;
        let unit = c.get(1).map_or(0, |v| v & 1);
        let i = unit as usize;
        let d = &mut drives[i];
        // Most commands need the drive to be enabled first.
        let there = d.connected && self.enabled == Some(i);
        let base = unit | (d.disk.is_none() as u8) * NO_DISK;
        match c[0] {
            // Specify, Perpendicular Mode, Configure, Select Drive Type
            0x03 | 0x12 | 0x13 | 0x32 => {}
            0x04 => {
                let v = if there { self.lines(d, now) } else { 0xff };
                self.answer(&[v]);
            }
            0x08 => match self.pending.take() {
                None => self.answer(&[INVALID]),
                Some((s, cylinder)) => {
                    let i = (s & 1) as usize;
                    if s & DISK_CHANGE == DISK_CHANGE {
                        self.seen[i] = s & NO_DISK == 0;
                    }
                    self.seeking[i] = false;
                    match cylinder {
                        Some(cyl) => self.answer(&[s, cyl]),
                        None => self.answer(&[s]),
                    }
                }
            },
            0x07 | 0x0f => {
                self.seeking[i] = true;
                self.work = Work::Drive(base | SEEK_END | ABNORMAL | CHECK);
                self.work_due = now + MOTOR_START;
                if there && d.disk.is_some() {
                    let to = if c[0] == 7 { 0 } else { c[2].min(79) as usize };
                    self.work = Work::Drive(base | SEEK_END);
                    self.work_due = now.max(d.ready_at) + d.track.abs_diff(to) as u64 * STEP + SETTLE;
                    d.track = to;
                    d.ready_at = d.ready_at.max(self.work_due);
                }
                self.phase = Phase::Execution;
            }
            0x1b | 0x9b => {
                self.enabled = on.then_some(i);
                self.poll_due = now + POLL;
                self.drive_until(now + SHORT, base);
            }
            0x1a | 0x9a => {
                let failed = there && on && d.disk.is_none() || !there;
                if there && on && !d.motor && d.disk.is_some() {
                    d.ready_at = now + MOTOR_START;
                }
                if there {
                    d.motor = on && d.disk.is_some();
                }
                let at = if d.motor { d.ready_at.max(now + SHORT) } else { now + SHORT };
                self.drive_until(at, if failed { base | ABNORMAL | CHECK } else { base });
            }
            0x1c | 0x5c => {
                let mfm = c[0] & 0x40 != 0;
                let changed = d.mfm != mfm;
                if there {
                    d.mfm = mfm;
                }
                self.drive_until(now + if changed { NEW_MODE } else { SHORT }, base);
            }
            0x52 => {
                if there {
                    d.command(0b1110, now);
                }
                self.drive_until(now + SHORT, unit);
            }
            0x0b | 0x8b => self.drive_until(now + SHORT, base),
            0x20 => self.answer(&[1, 1]),
            _ => match c[0] & 0x1f {
                0x0a => self.look(c, d, there, Work::ReadId, now),
                0x06 => self.look(c, d, there, Work::Read, now),
                0x05 => self.look(c, d, there, Work::Write, now),
                0x0d => self.look(c, d, there, Work::Format, now),
                0x01 | 0x1e if length(c[0]) > 1 => self.look(c, d, there, Work::Nothing, now),
                _ => {
                    self.answer(&[INVALID]);
                    self.irq = true;
                }
            },
        }
    }
    /// What Sense Drive Status gives: mostly lines of the drive, active low.
    fn lines(&self, d: &Drive, now: u64) -> u8 {
        let disk = d.disk.as_ref();
        let dense = d.superdrive && disk.is_some_and(|f| f.mfm_sectors() == 18);
        let protected = disk.is_some_and(|f| f.write_protected);
        let ready = d.motor && disk.is_some() && now >= d.ready_at;
        (!dense as u8) << 7
            | (!protected as u8) << 6
            | (!ready as u8) << 5
            | ((d.track != 0) as u8) << 4
            | (d.superdrive as u8) << 3
            | 0b110
            | !d.mfm as u8
    }

    // ---- sectors ----------------------------------------------------------------------

    /// Begin a command that works on a track.
    fn look(&mut self, c: &[u8], d: &mut Drive, there: bool, work: Work, now: u64) {
        self.bytes = c.to_vec();
        self.phase = Phase::Execution;
        let mfm = c[0] & 0x40 != 0;
        let turning = there && d.motor && d.disk.is_some();
        let fail = |s: &mut Self, st0, st1, after| s.start(Work::Fail(st0, st1), now + after);
        if !turning {
            return fail(self, NOT_READY, NO_ADDRESS, SEARCH);
        }
        let disk = d.disk.as_ref().unwrap();
        if matches!(work, Work::Write | Work::Format) && disk.write_protected {
            return fail(self, 0, PROTECTED, SHORT);
        }
        let side = (c[1] >> 2 & 1) as usize;
        if work == Work::Nothing || (disk.mfm_sectors() != 0) != mfm || d.mfm != mfm || side >= disk.sides() {
            return fail(self, 0, NO_ADDRESS, SEARCH);
        }
        let now = now.max(d.ready_at);
        match work {
            Work::ReadId => {
                let (n, start, _) = next_sector(d, now, |_| true).unwrap();
                self.sector = n;
                self.start(work, start + MS / 4);
            }
            Work::Format => {
                let (_, turn, _) = layout(d);
                // With an index hole it waits for it.
                let from = if mfm { now.next_multiple_of(turn) } else { now };
                self.start(work, from + turn);
            }
            _ if c[2] as usize != d.track => fail(self, 0, NO_DATA, SEARCH),
            _ => {
                self.sector = c[4];
                self.next(work, d, now);
            }
        }
    }
    /// Wait for the next sector of a transfer.
    fn next(&mut self, work: Work, d: &Drive, now: u64) {
        let wanted = self.sector;
        match next_sector(d, now, |n| n == wanted) {
            Some((_, _, end)) => {
                self.start(work, end);
                self.late_at = end + LATE;
            }
            None => self.start(Work::Fail(0, NO_DATA), now + SEARCH),
        }
    }
    /// A command with seven result bytes is over.
    fn finish(&mut self, st0: u8, st1: u8, d: &Drive) {
        let c = std::mem::take(&mut self.bytes);
        let head = c[1] >> 2 & 1;
        let disk = d.disk.as_ref();
        let size = match disk {
            Some(f) if f.mfm_sectors() == 0 => f.format(),
            _ => 2,
        };
        let bad = if st0 | st1 != 0 { ABNORMAL } else { 0 };
        let st0 = st0 | bad | head << 2 | c[1] & 1 | (disk.is_none() as u8) * NO_DISK;
        self.answer(&[st0, st1, 0, d.track as u8, head, self.sector, size]);
        self.irq = true;
    }

    pub fn event(&mut self, drives: &mut [Drive; 3], memory: &mut impl Memory) {
        let now = self.due();
        if now < self.work_due {
            return self.poll(drives, now);
        }
        self.work_due = u64::MAX;
        let work = std::mem::take(&mut self.work);
        if let Work::Drive(status) = work {
            let i = (status & 1) as usize;
            self.pending = Some((status, (status & SEEK_END != 0).then_some(drives[i].track as u8)));
            self.phase = Phase::Command;
            self.irq = true;
            return;
        }
        let (op, unit) = (self.bytes[0], self.bytes[1]);
        let d = &mut drives[(unit & 1) as usize];
        let (track, side) = (d.track, (unit >> 2 & 1) as usize);
        let Some(disk) = d.disk.as_mut() else { return self.finish(0, NO_ADDRESS, d) };
        let mfm = op & 0x40 != 0;
        let number = self.sector.wrapping_sub(mfm as u8) as usize;
        let mut data = [0; 512];
        let (moved, over) = match work {
            Work::Fail(st0, st1) => return self.finish(st0, st1, d),
            Work::ReadId => return self.finish(0, 0, d),
            Work::Format => {
                // For each sector there are its cylinder, head, number and size.
                let mut id = [0; 4];
                for _ in 0..self.bytes[3] {
                    if memory.get(&mut id).0 < 4 {
                        break;
                    }
                    let number = id[2].wrapping_sub(mfm as u8) as usize;
                    if (id[0] as usize, id[1] as usize) == (track, side) {
                        disk.put_sector(track, side, number, &[self.bytes[5]; 512]);
                    }
                }
                return self.finish(0, 0, d);
            }
            Work::Read => match disk.sector(track, side, number) {
                Some(s) => memory.put(s),
                None => return self.finish(0, NO_DATA, d),
            },
            _ => {
                let r = memory.get(&mut data);
                // What the PSC doesn't fill stays zero.
                if r.0 != 0 {
                    disk.put_sector(track, side, number, &data);
                }
                r
            }
        };
        if moved == 0 {
            if now < self.late_at {
                self.start(work, now + MS / 50);
                return;
            }
            return self.finish(0, OVERRUN, d);
        }
        let last = self.sector == self.bytes[6];
        if over || last {
            return self.finish(0, if over { 0 } else { END_OF_TRACK }, d);
        }
        self.sector += 1;
        self.next(work, d, now);
    }
    /// With no drive enabled the chip looks if disks went in or out.
    fn poll(&mut self, drives: &[Drive; 3], now: u64) {
        self.poll_due = now + POLL;
        if self.phase != Phase::Command || !self.bytes.is_empty() {
            return;
        }
        for (i, d) in drives[..2].iter().enumerate().filter(|(_, d)| d.connected) {
            if d.disk.is_some() != self.seen[i] {
                let gone = d.disk.is_none() as u8 * NO_DISK;
                self.pending = Some((DISK_CHANGE | gone | i as u8, None));
                self.irq = true;
                self.poll_due = now + POLL_REST;
                return;
            }
        }
    }
}

state!(
    enum Phase {
        Command,
        Execution,
        Result,
    }
);
state!(
    enum Work {
        Nothing,
        Drive(x),
        ReadId,
        Read,
        Write,
        Format,
        Fail(x, y),
    }
);
state!(NewAge {
    phase,
    bytes,
    results,
    work,
    irq,
    pending,
    seeking,
    enabled,
    cylinder,
    seen,
    sector,
    late_at,
    work_due,
    poll_due
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::floppy::Floppy;

    /// Memory for a transfer of so many bytes.
    struct Buffer(Vec<u8>, usize);
    impl Memory for Buffer {
        fn put(&mut self, data: &[u8]) -> (usize, bool) {
            let n = data.len().min(self.1 - self.0.len());
            self.0.extend(&data[..n]);
            (n, self.0.len() == self.1)
        }
        fn get(&mut self, data: &mut [u8]) -> (usize, bool) {
            let n = data.len().min(self.0.len());
            data[..n].copy_from_slice(&self.0[..n]);
            self.0.drain(..n);
            (n, self.0.is_empty())
        }
    }
    struct Bench {
        chip: NewAge,
        drives: [Drive; 3],
        memory: Buffer,
        now: u64,
    }
    impl Bench {
        fn new(bytes: usize) -> Self {
            let image = (0..bytes).map(|i| (i / 512 * 7 + i) as u8).collect();
            let mut drives: [Drive; 3] = Default::default();
            (drives[0].connected, drives[0].superdrive) = (true, true);
            drives[0].disk = Some(Floppy::from_file(image).unwrap());
            Self { chip: NewAge::new(), drives, memory: Buffer(vec![], 0), now: 0 }
        }
        /// Send a command, wait for its interrupt and take the results.
        fn run(&mut self, c: &[u8]) -> Vec<u8> {
            for &b in c {
                assert_eq!(self.chip.status() & 0xc0, READY);
                self.chip.write(b, &mut self.drives, self.now);
            }
            while !self.chip.irq() {
                self.now = self.chip.due();
                self.chip.event(&mut self.drives, &mut self.memory);
            }
            if self.chip.phase != Phase::Result {
                self.chip.write(8, &mut self.drives, self.now);
            }
            let mut out = vec![];
            while self.chip.status() & TO_HOST != 0 {
                out.push(self.chip.read());
            }
            out
        }
        fn begin(&mut self, mode: u8, track: u8) {
            assert_eq!(self.run(&[]), [DISK_CHANGE]);
            assert_eq!(self.run(&[0x9b, 0]), [0]);
            assert_eq!(self.run(&[0x9a, 0]), [0]);
            assert_eq!(self.run(&[mode, 0]), [0]);
            assert_eq!(self.run(&[0x0f, 0, track]), [SEEK_END, track]);
        }
    }

    #[test]
    fn reads_and_writes_mfm_sectors() {
        let mut b = Bench::new(1_474_560);
        b.begin(0x5c, 3);
        b.memory.1 = 1024;
        assert_eq!(b.run(&[0x46, 4, 3, 1, 17, 2, 18, 0x1b, 0]), [4, 0, 0, 3, 1, 18, 2]);
        let at = ((3 * 2 + 1) * 18 + 16) * 512;
        assert!(b.memory.0 == (at..at + 1024).map(|i| (i / 512 * 7 + i) as u8).collect::<Vec<_>>());
        b.memory.0 = vec![0xa5; 512];
        assert_eq!(b.run(&[0x45, 4, 3, 1, 18, 2, 18, 0x1b, 0])[..3], [4, 0, 0]);
        let out = b.drives[0].disk.as_mut().unwrap().to_file();
        assert!(out[at + 512..at + 1024] == [0xa5; 512] && out[at + 1024] == (at / 512 * 7 + 14) as u8);
    }

    #[test]
    fn finds_nothing_in_the_wrong_mode() {
        let mut b = Bench::new(819_200);
        b.begin(0x5c, 0);
        assert_eq!(b.run(&[0x4a, 0])[..2], [ABNORMAL, NO_ADDRESS]);
        assert_eq!(b.run(&[0x1c, 0]), [0]);
        assert_eq!(b.run(&[0x0a, 0])[6], 0x22);
        // Without the end of the PSC's count, it runs into the end of the track.
        b.memory.1 = 100_000;
        assert_eq!(b.run(&[0x06, 0, 0, 0, 0, 0x22, 11, 0x1b, 0])[..2], [ABNORMAL, END_OF_TRACK]);
        assert_eq!(b.memory.0.len(), 12 * 512);
    }
}
