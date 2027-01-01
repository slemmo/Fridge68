//! SWIM: an IWM plus a second register set (ISM) that reads and writes MFM.
//!
//! Time is in 7.8336 MHz clocks, like the IWM's.

use crate::iwm::Iwm;
use crate::mfm;
use fridge_cpu::state;

/// 200 ms, one revolution in MFM mode.
const REVOLUTION: u64 = 1_566_720;

const CLEAR_FIFO: u8 = 1;
const ACTION: u8 = 8;
const WRITE: u8 = 0x10;
const HDSEL: u8 = 0x20;
const ISM: u8 = 0x40;
const MOTOR: u8 = 0x80;

const ERR_UNDERRUN: u8 = 1;
const ERR_MARK: u8 = 2;
const ERR_OVERRUN: u8 = 4;

const CRC_TOKEN: u16 = 0x200;

#[derive(Debug, Default)]
pub struct Swim {
    pub iwm: Iwm,
    /// Progress of the four writes that switch to the ISM registers.
    knock: u8,
    ism: bool,
    mode: u8,
    setup: u8,
    /// Directions of the phase lines; their levels live in the IWM.
    phase_dir: u8,
    error: u8,
    param: [u8; 16],
    param_at: usize,
    /// Byte cells, with bit 15 set where the CRC came out as zero.
    fifo: [u16; 2],
    count: usize,
    crc: u16,
    last_good: bool,
    searching: bool,
    /// Second half of a CRC being written.
    crc_low: Option<u8>,
    was_mark: bool,
    /// Byte cell up to which the data path has been simulated.
    cell: u64,
}

impl Swim {
    pub fn new() -> Self {
        let mut s = Self { iwm: Iwm::new(), ..Default::default() };
        s.iwm.drives[0].superdrive = true;
        s.reset();
        s
    }
    pub fn reset(&mut self) {
        self.iwm.reset();
        (self.knock, self.ism, self.mode, self.setup) = (0, false, 0, 0);
        (self.phase_dir, self.error, self.param_at, self.count) = (0xf0, 0, 0, 0);
        self.param = [0; 16];
        self.crc = 0xffff;
    }
    /// SEL moved: finish reading from the old head first.
    pub fn before_select_change(&mut self, sel: bool, now: u64) {
        if self.ism {
            self.catch_up(sel, now);
        } else {
            self.iwm.before_select_change(sel, now);
        }
    }

    pub fn read(&mut self, reg: u8, sel: bool, now: u64) -> u8 {
        if !self.ism {
            return self.iwm.read(reg, sel, now);
        }
        self.catch_up(sel, now);
        match reg & 15 {
            8 | 9 if self.mode & ACTION == 0 => 0, // correction values: none needed
            r @ (8 | 9) => {
                if self.count == 0 {
                    self.fail(ERR_OVERRUN);
                    return 0xff;
                }
                let v = self.fifo[0];
                self.fifo[0] = self.fifo[1];
                self.count -= 1;
                self.last_good = v & 0x8000 != 0;
                if v & mfm::MARK != 0 && r == 8 {
                    self.fail(ERR_MARK);
                }
                v as u8
            }
            10 => std::mem::take(&mut self.error),
            11 => {
                let v = self.param[self.param_at];
                self.param_at = (self.param_at + 1) & 15;
                v
            }
            12 => self.phase_dir | self.iwm.phases(),
            13 => self.setup,
            14 => self.mode,
            15 => {
                let writing = self.mode & WRITE != 0;
                let ready = if writing { 2 - self.count } else { self.count };
                let head = self.fifo[0];
                let have = self.count > 0 && !writing;
                let good = if have { head & 0x8000 != 0 } else { self.last_good };
                let sense = self.iwm.ism_sense(self.sel(sel), now);
                (have && head & mfm::MARK != 0) as u8
                    | (!good as u8) << 1
                    | (sense as u8) << 3
                    | (self.mode & MOTOR) >> 3
                    | ((self.error != 0) as u8) << 5
                    | ((ready == 2) as u8) << 6
                    | ((ready >= 1) as u8) << 7
            }
            _ => 0xff,
        }
    }

    pub fn write(&mut self, reg: u8, sel: bool, now: u64, v: u8) {
        if !self.ism {
            self.iwm.write(reg, sel, now, v);
            if self.iwm.at_mode_register() {
                let bit = v & 0x40 != 0;
                self.knock = match (self.knock, bit) {
                    (0, true) => 1,
                    (1, false) => 2,
                    (2, true) => 3,
                    (3, true) => {
                        self.ism = true;
                        self.mode = ISM;
                        self.cell = now;
                        self.lines(sel, now);
                        0
                    }
                    (_, true) => 1,
                    _ => 0,
                };
            }
            return;
        }
        self.catch_up(sel, now);
        match reg & 15 {
            0 => self.push(v as u16),
            1 => self.push(v as u16 | mfm::MARK),
            2 if self.mode & ACTION != 0 => self.push(CRC_TOKEN),
            2 => {}
            3 => {
                self.param[self.param_at] = v;
                self.param_at = (self.param_at + 1) & 15;
            }
            4 => {
                self.phase_dir = v & 0xf0;
                self.iwm.set_phases(v & 15, self.sel(sel), now);
            }
            5 => self.setup = v,
            6 => {
                self.param_at = 0;
                self.set_mode(self.mode & !v, sel, now);
            }
            7 => self.set_mode(self.mode | v, sel, now),
            _ => {}
        }
    }

    /// SEL as the drive sees it.
    fn sel(&self, via: bool) -> bool {
        if self.setup & 1 != 0 {
            self.mode & HDSEL != 0
        } else {
            via
        }
    }
    fn lines(&mut self, _sel: bool, now: u64) {
        let on = self.mode & MOTOR != 0;
        self.iwm.set_enable(on && self.mode & 6 != 0, self.mode & 4 != 0, now);
    }
    fn set_mode(&mut self, v: u8, sel: bool, now: u64) {
        let was = std::mem::replace(&mut self.mode, v);
        if v & CLEAR_FIFO != 0 {
            self.count = 0;
            self.crc = 0xffff;
            self.error = 0;
            self.crc_low = None;
            self.was_mark = false;
        }
        if v & !was & ACTION != 0 {
            self.searching = true;
            self.cell = self.cell_at(now);
        }
        self.lines(sel, now);
        if v & ISM == 0 {
            self.ism = false;
            self.mode = 0;
        }
    }
    fn fail(&mut self, e: u8) {
        if self.error == 0 {
            self.error = e;
        }
    }
    fn push(&mut self, v: u16) {
        if self.count == 2 {
            return self.fail(ERR_OVERRUN);
        }
        self.fifo[self.count] = v;
        self.count += 1;
    }

    fn cells(&self) -> u64 {
        let d = &self.iwm.drives[self.iwm.selected()];
        mfm::track_bytes(d.disk.as_ref().map_or(18, |f| f.mfm_sectors())) as u64
    }
    fn cell_at(&self, now: u64) -> u64 {
        // In two steps, to stay clear of overflow.
        let n = self.cells();
        now / REVOLUTION * n + now % REVOLUTION * n / REVOLUTION
    }
    /// Simulate the data path up to `now`.
    fn catch_up(&mut self, sel: bool, now: u64) {
        if self.mode & (ACTION | MOTOR) != ACTION | MOTOR {
            return;
        }
        let to = self.cell_at(now);
        let from = std::mem::replace(&mut self.cell, to);
        let side = self.sel(sel) as usize;
        let d = self.iwm.selected();
        if self.mode & WRITE != 0 {
            for c in from..to {
                let Some(b) = self.next_out() else {
                    self.fail(ERR_UNDERRUN);
                    self.mode &= !ACTION;
                    return;
                };
                if let Some((t, disk)) = self.iwm.drives[d].mfm_media(now) {
                    if !disk.write_protected {
                        if let Some(cells) = disk.mfm_track(t, side) {
                            let n = cells.len() as u64;
                            cells[(c % n) as usize] = b;
                            disk.touched(t, side);
                        }
                    }
                }
            }
            return;
        }
        let Self { iwm, fifo, count, crc, searching, error, .. } = self;
        let Some((t, disk)) = iwm.drives[d].mfm_media(now) else { return };
        let Some(cells) = disk.mfm_track(t, side) else { return };
        let n = cells.len() as u64;
        for c in from.max(to.saturating_sub(2 * n))..to {
            let b = cells[(c % n) as usize];
            if *searching {
                if b != mfm::MARK | 0xa1 {
                    continue;
                }
                *searching = false;
                *crc = 0xffff;
            }
            *crc = mfm::crc(*crc, b as u8);
            if *count == 2 {
                if *error == 0 {
                    *error = ERR_UNDERRUN;
                }
                continue;
            }
            fifo[*count] = b | if *crc == 0 { 0x8000 } else { 0 };
            *count += 1;
        }
    }
    fn next_out(&mut self) -> Option<u16> {
        if let Some(b) = self.crc_low.take() {
            return Some(b as u16);
        }
        if self.count == 0 {
            return None;
        }
        let v = self.fifo[0];
        self.fifo[0] = self.fifo[1];
        self.count -= 1;
        if v == CRC_TOKEN {
            self.crc_low = Some(self.crc as u8);
            return Some(self.crc >> 8);
        }
        // The CRC starts with the first of the three marks.
        let mark = v & mfm::MARK != 0;
        if mark && !self.was_mark {
            self.crc = 0xffff;
        }
        self.was_mark = mark;
        self.crc = mfm::crc(self.crc, v as u8);
        Some(v)
    }
}

state!(Swim {
    iwm,
    knock,
    ism,
    mode,
    setup,
    phase_dir,
    error,
    param,
    param_at,
    fifo,
    count,
    crc,
    last_good,
    searching,
    crc_low,
    was_mark,
    cell
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::floppy::Floppy;

    const BYTE: u64 = 126;

    fn start(disk: Vec<u8>) -> (Swim, u64) {
        let mut s = Swim::new();
        s.iwm.drives[0].disk = Some(Floppy::from_file(disk).unwrap());
        let mut now = 1000;
        s.read(13, false, now); // Q6 high
        for v in [0x57, 0x17, 0x57, 0x57] {
            s.write(15, false, now, v);
        }
        assert!(s.ism);
        s.write(4, false, now, 0xf5);
        assert_eq!(s.read(12, false, now), 0xf5);
        s.write(7, false, now, MOTOR | 2);
        // Motor on, then MFM mode: CA lines, SEL from the VIA here.
        for (ca, sel) in [(2, false), (1, true)] {
            for v in [ca, ca | 8, ca] {
                s.write(4, sel, now, 0xf0 | v);
            }
        }
        s.write(4, false, now, 0xf4);
        now += 8_000_000;
        s.write(5, false, now, 1);
        (s, now)
    }
    fn next(s: &mut Swim, now: &mut u64) -> u8 {
        for _ in 0..2_000_000 {
            let h = s.read(15, false, *now);
            if h & 0x80 != 0 {
                return s.read(if h & 1 != 0 { 9 } else { 8 }, false, *now);
            }
            *now += 20;
        }
        panic!("no data")
    }
    fn field(s: &mut Swim, now: &mut u64, n: usize) -> Vec<u8> {
        s.write(6, false, *now, ACTION | WRITE);
        s.write(7, false, *now, CLEAR_FIFO);
        s.write(6, false, *now, CLEAR_FIFO);
        s.write(7, false, *now, ACTION);
        let v = (0..n).map(|_| next(s, now)).collect();
        assert_eq!(s.read(15, false, *now) & 2, 0, "CRC");
        assert_eq!(s.read(10, false, *now), 0, "error register");
        v
    }

    #[test]
    fn read_and_write_sectors() {
        let image: Vec<u8> = (0..1_474_560u32).map(|i| (i ^ i >> 9) as u8).collect();
        let (mut s, mut now) = start(image.clone());
        let mut wrote = false;
        for _ in 0..36 {
            let id = field(&mut s, &mut now, 10);
            assert_eq!(id[..6], [0xa1, 0xa1, 0xa1, 0xfe, 0, 0]);
            let n = id[6] as usize - 1;
            if n == 5 && !wrote {
                // Write sector 6 anew, after half of the gap.
                now += 11 * BYTE;
                s.write(6, false, now, ACTION);
                s.write(7, false, now, WRITE | CLEAR_FIFO);
                s.write(6, false, now, CLEAR_FIFO);
                let mut out: Vec<(u8, u8)> = vec![(0, 0); 12];
                out.extend([(1, 0xa1); 3]);
                out.push((0, 0xfb));
                out.extend((0..512).map(|i| (0, i as u8 ^ 0x5a)));
                out.extend([(2, 0), (0, 0x4e)]);
                for (i, (reg, v)) in out.into_iter().enumerate() {
                    if i == 1 {
                        s.write(7, false, now, ACTION);
                    }
                    while s.read(15, false, now) & 0x80 == 0 {
                        now += 20;
                    }
                    s.write(reg, false, now, v);
                }
                now += 3 * BYTE;
                s.write(6, false, now, ACTION | WRITE);
                wrote = true;
                s.read(10, false, now);
                continue;
            }
            let d = field(&mut s, &mut now, 518);
            assert_eq!(d[3], 0xfb);
            if n != 5 {
                assert_eq!(d[4..516], image[n * 512..][..512], "sector {n}");
            } else {
                assert!(d[4..516].iter().enumerate().all(|(i, &b)| b == i as u8 ^ 0x5a));
            }
        }
        let back = s.iwm.drives[0].disk.as_mut().unwrap().to_file();
        assert!((0..512).all(|i| back[5 * 512 + i] == i as u8 ^ 0x5a));
        assert_eq!(back[6 * 512..], image[6 * 512..]);
    }
}
