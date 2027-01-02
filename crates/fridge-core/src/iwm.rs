//! IWM floppy controller and two 800K Sony drives, simulated bit by bit.
//!
//! Nothing happens per clock: state is brought up to date when the CPU touches
//! the chip.

use crate::floppy::Floppy;
use crate::gcr::BIT_CLOCKS;
use fridge_cpu::state;

const MS: u64 = 7834;
/// Time for one step of an 800K drive. The exact figure is not published. The
/// ROM's recalibration waits 12 ms per step, halved to 6 ms for double-sided
/// drives, and then fails with cantStepErr if the step is not finished. The
/// Macintosh II's gives up after about 2 ms.
const STEP_TIME: u64 = 3 * MS / 2;
/// A SuperDrive takes the next step command soon after the last one: the SE/30
/// ROM gives up after about 1 ms. It reports the end of the movement with its
/// ready line instead. Both times are estimates.
const SUPERDRIVE_STEP_TIME: u64 = MS / 2;
const SUPERDRIVE_SETTLE: u64 = 8 * MS;
const SPIN_UP: u64 = 400 * MS;

#[derive(Debug, Default)]
pub struct Drive {
    pub disk: Option<Floppy>,
    pub connected: bool,
    /// Reads and writes MFM disks as well.
    pub superdrive: bool,
    /// Switched to MFM: constant speed, and an index pulse for a tachometer.
    pub(crate) mfm: bool,
    pub(crate) track: usize,
    /// Steps go towards track 0.
    outward: bool,
    pub(crate) motor: bool,
    pub(crate) ready_at: u64,
    step_done_at: u64,
    /// The disk has left the drive since the guest last asked. While a disk is
    /// in place the ROM takes this for a request to eject it.
    switched: bool,
    /// The guest ejected the disk; the host should collect it.
    pub ejected: Option<Floppy>,
}

impl Drive {
    pub fn track_number(&self) -> usize {
        self.track
    }
    pub fn motor_on(&self) -> bool {
        self.motor
    }
    /// The disk under the heads, when the drive is reading MFM at full speed.
    pub(crate) fn mfm_media(&mut self, now: u64) -> Option<(usize, &mut Floppy)> {
        let ready = self.mfm && self.motor && now >= self.step_done_at;
        let t = self.track;
        self.disk.as_mut().filter(|_| ready).map(|d| (t, d))
    }
    fn spinning(&self) -> bool {
        self.motor && self.disk.is_some()
    }
    /// The RD line while a status register is selected. `reg` is
    /// CA2 CA1 CA0 SEL.
    pub(crate) fn sense(&self, reg: u8, now: u64) -> bool {
        if !self.connected {
            return true;
        }
        match reg {
            0b0000 => self.outward,
            0b0001 => self.disk.is_none(),
            0b0010 => now >= self.step_done_at,
            0b0011 => self.disk.as_ref().is_some_and(|d| !d.write_protected),
            0b0100 => !self.motor,
            0b0101 => self.track != 0,
            0b0110 => self.switched,
            0b1010 => self.superdrive,
            0b1011 if self.superdrive => self.mfm,
            // Two pulses of 2 ms per revolution.
            0b0111 if self.mfm => self.spinning() && now % (100 * MS) < 2 * MS,
            // The read data lines of the two heads; in MFM mode they carry the
            // index pulse, which the ROM waits for before formatting a track.
            0b1000 | 0b1001 if self.mfm => self.spinning() && now % (200 * MS) < 2 * MS,
            // High-density disk in place, active low.
            0b1111 => !(self.superdrive && self.disk.as_ref().is_some_and(|d| d.mfm_sectors() == 18)),
            0b0111 => {
                // 60 pulses per revolution
                let rev = crate::gcr::track_bits(self.track) as u64 * BIT_CLOCKS;
                self.spinning() && now % rev * 120 / rev & 1 != 0
            }
            0b1100 => true, // double-sided drive
            0b1101 => !(self.spinning() && now >= self.ready_at && now >= self.step_done_at),
            0b1110 => false, // drive installed
            _ => true,
        }
    }
    pub(crate) fn command(&mut self, reg: u8, now: u64) {
        if !self.connected {
            return;
        }
        match reg {
            0b0000 => self.outward = false,
            0b1000 => self.outward = true,
            0b0010 => {
                self.track = if self.outward { self.track.saturating_sub(1) } else { (self.track + 1).min(79) };
                self.step_done_at = now + if self.superdrive { SUPERDRIVE_STEP_TIME } else { STEP_TIME };
                if self.superdrive {
                    self.ready_at = self.ready_at.max(now + SUPERDRIVE_SETTLE);
                }
            }
            0b0100 => {
                if !self.motor {
                    self.motor = true;
                    self.ready_at = now + SPIN_UP;
                }
            }
            0b1100 => self.motor = false,
            0b0011 => self.mfm = self.superdrive,
            0b1011 => self.mfm = false,
            0b1001 => self.switched = false,
            0b1110 => {
                if let Some(mut d) = self.disk.take() {
                    self.switched = true;
                    d.flush();
                    self.ejected = Some(d);
                }
                self.motor = false;
            }
            _ => {}
        }
    }
}

#[derive(Debug, Default)]
pub struct Iwm {
    /// CA0, CA1, CA2, LSTRB, ENABLE, SELECT, Q6, Q7 from bit 0.
    lines: u8,
    mode: u8,
    /// Internal, external, and one that is never there.
    pub drives: [Drive; 3],
    /// A signal beside the chip selects a second internal drive.
    pub other_internal: bool,

    /// Time up to which the data path has been simulated, on a bit boundary.
    synced: u64,
    shift: u8,
    data: u8,

    write_buffer: Option<u8>,
    /// End of the byte being shifted out, while writing.
    write_until: Option<u64>,
    underrun: bool,
}

const LSTRB: u8 = 8;
const ENABLE: u8 = 16;
const SELECT: u8 = 32;
const Q6: u8 = 64;
const Q7: u8 = 128;

impl Iwm {
    pub fn new() -> Self {
        let mut s = Self::default();
        s.drives[0].connected = true;
        s
    }
    pub fn reset(&mut self) {
        self.lines = 0;
        self.mode = 0;
        self.write_until = None;
    }
    // The SWIM's second register set drives the same lines.
    pub(crate) fn phases(&self) -> u8 {
        self.lines & 15
    }
    pub(crate) fn set_phases(&mut self, v: u8, sel: bool, now: u64) {
        let was = self.lines;
        self.lines = self.lines & !15 | v & 15;
        if self.lines & !was & LSTRB != 0 && self.lines & ENABLE != 0 {
            let (reg, d) = (self.reg(sel), self.selected());
            self.drives[d].command(reg, now);
        }
    }
    pub(crate) fn set_enable(&mut self, on: bool, second: bool, now: u64) {
        self.lines = self.lines & 15 | if on { ENABLE } else { 0 } | if second { SELECT } else { 0 };
        self.synced = now;
    }
    pub(crate) fn ism_sense(&self, sel: bool, now: u64) -> bool {
        self.lines & ENABLE == 0 || self.drives[self.selected()].sense(self.reg(sel), now)
    }
    pub(crate) fn at_mode_register(&self) -> bool {
        self.lines & (Q6 | Q7 | ENABLE) == Q6 | Q7
    }

    pub(crate) fn selected(&self) -> usize {
        match self.lines & SELECT != 0 {
            true => 1,
            false if self.other_internal => 2,
            false => 0,
        }
    }
    pub fn active(&self) -> bool {
        self.lines & ENABLE != 0 && self.drives[self.selected()].motor
    }
    fn reg(&self, sel: bool) -> u8 {
        (self.lines >> 2 & 1) << 3 | (self.lines >> 1 & 1) << 2 | (self.lines & 1) << 1 | sel as u8
    }

    /// Any access flips one state line, then reads or writes a register.
    fn touch(&mut self, addr: u8, sel: bool, now: u64) {
        self.catch_up(sel, now);
        let bit = 1 << (addr >> 1 & 7);
        let was = self.lines;
        if addr & 1 != 0 {
            self.lines |= bit
        } else {
            self.lines &= !bit
        }
        if self.lines & !was & LSTRB != 0 && self.lines & ENABLE != 0 {
            let (reg, d) = (self.reg(sel), self.selected());
            // For commands CA2 is the value written, so SEL picks the latch.
            self.drives[d].command(reg, now);
        }
        if was & Q7 != 0 && self.lines & Q7 == 0 {
            self.write_until = None;
            self.write_buffer = None;
            self.shift = 0;
        }
        if was & Q7 == 0 && self.lines & Q7 != 0 {
            self.underrun = false;
        }
    }
    pub fn read(&mut self, addr: u8, sel: bool, now: u64) -> u8 {
        self.touch(addr, sel, now);
        match (self.lines & Q7 != 0, self.lines & Q6 != 0) {
            (false, false) => {
                if self.lines & ENABLE == 0 {
                    return 0xff;
                }
                let v = self.data;
                if v & 0x80 != 0 {
                    self.data = 0;
                }
                v
            }
            (false, true) => {
                let on = self.lines & ENABLE != 0;
                let sense = !on || self.drives[self.selected()].sense(self.reg(sel), now);
                (sense as u8) << 7 | (on as u8) << 5 | self.mode & 0x1f
            }
            (true, false) => (self.write_buffer.is_none() as u8) << 7 | (!self.underrun as u8) << 6 | 0x3f,
            (true, true) => 0xff,
        }
    }
    pub fn write(&mut self, addr: u8, sel: bool, now: u64, v: u8) {
        self.touch(addr, sel, now);
        if self.lines & (Q6 | Q7) != Q6 | Q7 {
            return;
        }
        if self.lines & ENABLE == 0 {
            self.mode = v;
            return;
        }
        self.write_buffer = Some(v);
        if self.write_until.is_none() && !self.underrun {
            self.start_byte(sel, now);
        }
    }

    /// The side being read or written: SEL, while RDDATA is addressed.
    fn head(&self, sel: bool) -> usize {
        sel as usize
    }
    /// Move the buffered byte to the shifter and onto the disk.
    fn start_byte(&mut self, sel: bool, at: u64) {
        let Some(b) = self.write_buffer.take() else {
            self.write_until = None;
            self.underrun = true;
            return;
        };
        self.write_until = Some(at + 8 * BIT_CLOCKS);
        let head = self.head(sel);
        let sel = self.selected();
        let d = &mut self.drives[sel];
        let t = d.track;
        if !d.spinning() {
            return;
        }
        let Some(disk) = d.disk.as_mut().filter(|d| !d.write_protected) else { return };
        if let Some(track) = disk.track(t, head) {
            let mut pos = (at / BIT_CLOCKS) as usize % track.len;
            track.put_byte(&mut pos, b);
            disk.touched(t, head);
        }
    }

    /// Simulate the data path up to `now`.
    fn catch_up(&mut self, sel: bool, now: u64) {
        if self.lines & ENABLE == 0 {
            self.synced = now;
            return;
        }
        if self.lines & Q7 != 0 {
            while let Some(end) = self.write_until.filter(|&e| e <= now) {
                self.start_byte(sel, end);
            }
            self.synced = now;
            return;
        }
        let head = self.head(sel);
        let d = self.selected();
        let d = &mut self.drives[d];
        let t = d.track;
        let on = d.spinning() && now >= d.step_done_at;
        let mut from = self.synced / BIT_CLOCKS;
        let to = now / BIT_CLOCKS;
        self.synced = now;
        let reading = self.lines & 7 == 4;
        if !on || !reading {
            return;
        }
        let Some(track) = d.disk.as_mut().and_then(|d| d.track(t, head)) else { return };
        // Only the last few bytes matter after a long gap.
        from = from.max(to.saturating_sub(2000));
        for i in from..to {
            self.shift = self.shift << 1 | track.get(i as usize % track.len) as u8;
            if self.shift & 0x80 != 0 {
                self.data = self.shift;
                self.shift = 0;
            }
        }
    }
    /// SEL moved: finish reading from the old head first.
    pub fn before_select_change(&mut self, sel: bool, now: u64) {
        self.catch_up(sel, now);
    }
}

state!(Drive { disk, connected, superdrive, mfm, track, outward, motor, ready_at, step_done_at, switched, ejected });
state!(Iwm { lines, mode, drives, other_internal, synced, shift, data, write_buffer, write_until, underrun });
