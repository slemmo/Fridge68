//! DAFB, the picture maker of the Quadras, with its colour table and clock
//! generator. In the Quadra 800 it is part of the memory controller, and the
//! clock generator is another one.
//!
//! It has its own memory and starts lines at the times that its registers give.

use crate::machine::Picture;

const MAX_WIDTH: usize = 1152;
const MAX_HEIGHT: usize = 870;

// Offsets of registers in long words.
const BASE_HI: usize = 0;
const BASE_LO: usize = 1;
const STRIDE: usize = 2;
const TIMING: usize = 3;
const SENSE: usize = 7;
const SCSI: usize = 9;
const VERSION: usize = 11;

const MODE: usize = 0;
const ENABLE: usize = 1;
const STATUS: usize = 2;
const CLEAR_CURSOR: usize = 3;
const CLEAR_BLANKING: usize = 5;
const CURSOR_LINE: usize = 6;
const LINE_START: usize = 16;
const LINE_END: usize = 17;
const LINE_TOTAL: usize = 18;
const FIRST: usize = 23;
const END: usize = 24;
const TOTAL: usize = 25;

const BLANKING: u32 = 1;
const CURSOR: u32 = 4;

/// Where the dot clock comes from. In the later Quadras the rest of the DAFB
/// is part of the memory controller.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Clock {
    /// Quadra 700: a National Semiconductor DP8531 with sixteen 4-bit registers.
    Dp8531,
    /// Beside a MEMC: 46 bits, one at a time.
    Memc,
    /// Beside a MEMCjr: 20 bits, one at a time.
    MemcJr,
}

pub struct Dafb {
    pub vram: Vec<u8>,
    clock_hz: u64,
    /// What the monitor puts on the three sense lines.
    monitor: u8,
    clock: Clock,
    core: [u32; 16],
    swatch: [u32; 64],
    colors: [[u8; 3]; 256],
    index: u8,
    part: usize,
    control: [u8; 2],
    synth: u64,
    synth_lines: u32,
    /// The clock generator of the separate chip has sixteen 4-bit registers.
    nibbles: [u32; 16],
    dot_hz: f64,

    /// Has a picture, even if it is black.
    running: bool,
    /// Processor clocks per line, times 65536.
    line_clocks: u64,
    lines: usize,
    first: usize,
    height: usize,
    width: usize,
    /// Bits per pixel of this frame, and bytes per line.
    bits: usize,
    row: usize,
    frame_start: u64,
    line: usize,
    pub due: u64,

    screen: Shown,
    building: Shown,
    pub frames: u64,
}

struct Shown {
    pixels: Vec<u8>,
    width: usize,
    height: usize,
    depth: usize,
    row: usize,
    palette: Vec<[u8; 3]>,
}
impl Shown {
    fn new() -> Self {
        Self {
            pixels: vec![0; MAX_WIDTH * 4 * MAX_HEIGHT],
            width: 640,
            height: 480,
            depth: 1,
            row: 80,
            palette: vec![[0; 3]; 2],
        }
    }
}

impl Dafb {
    pub fn new(clock_hz: u64, monitor: u8, clock: Clock) -> Self {
        let mut d = Self {
            vram: vec![0; if clock == Clock::Dp8531 { 2 } else { 1 } << 20],
            clock_hz,
            monitor,
            clock,
            running: false,
            core: [0; 16],
            swatch: [0; 64],
            colors: [[0; 3]; 256],
            index: 0,
            part: 0,
            control: [0; 2],
            synth: 0,
            synth_lines: 0,
            nibbles: [0; 16],
            dot_hz: 0.0,
            line_clocks: 0,
            lines: 0,
            first: 0,
            height: 0,
            width: 0,
            bits: 1,
            row: 80,
            frame_start: 0,
            line: 0,
            due: 0,
            screen: Shown::new(),
            building: Shown::new(),
            frames: 0,
        };
        d.core[SENSE] = 7;
        d.swatch[MODE] = 1;
        d.retime();
        d.due = d.line_clocks >> 16;
        d
    }

    // ---- timing -------------------------------------------------------------------

    fn on(&self) -> bool {
        self.swatch[MODE] & 1 == 0 && self.core[TIMING] | self.core[4] != 0
    }
    fn divide(&self) -> usize {
        1 << (self.control[0] >> 5 & 3)
    }
    fn retime(&mut self) {
        // Horizontal counts are in units of the divided clock, except in the
        // modes that leave the timing register empty.
        let unit = if self.core[TIMING] & 0x600 != 0 { self.divide() } else { 1 };
        let s = &self.swatch;
        let total = (s[LINE_TOTAL] as usize + 2) * unit;
        let lines = s[TOTAL] as usize / 2;
        let (first, end) = (s[FIRST] as usize / 2, s[END] as usize / 2);
        let width = (s[LINE_END] as usize).saturating_sub(s[LINE_START] as usize) * unit;
        let frame = total as f64 * lines as f64 / self.dot_hz;
        self.running = self.on() && end > first && end <= lines && (0.005..0.05).contains(&frame);
        if self.running {
            self.line_clocks = (total as f64 / self.dot_hz * self.clock_hz as f64 * 65536.0) as u64;
            (self.lines, self.first) = (lines, first);
            (self.width, self.height) =
                (if width < 8 { 0 } else { width.min(MAX_WIDTH) }, (end - first).min(MAX_HEIGHT));
        } else {
            // Nothing to show, but the world outside still counts pictures.
            self.line_clocks = self.clock_hz * 65536 / 35_000;
            (self.lines, self.first, self.width, self.height) = (525, 45, 0, 480);
        }
        self.bits = if self.width == 0 { 1 } else { self.depth() };
        self.row = if self.width == 0 { 640 } else { self.width }.div_ceil(8) * self.bits;
    }
    pub fn frame_clocks(&self) -> u64 {
        self.line_clocks * self.lines as u64 >> 16
    }
    /// The DP8531 clock generator of the older Quadras.
    fn synthesize_dp8531(&mut self) {
        let r = &self.nibbles;
        let reference = r[6] << 8 | r[5] << 4 | r[4];
        let modulus = r[3] << 12 | r[2] << 8 | r[1] << 4 | r[0];
        let b = (modulus >> 5 & 0x7ff).max(2);
        let a = (!modulus & 31).min(b);
        let n = 32 * (b - a) + 31 * (1 + a);
        self.dot_hz = if reference == 0 { 0.0 } else { 20e6 * n as f64 / ((reference as u64) << r[9]) as f64 };
    }
    /// Found like the other one: with 4 times 7.8336 MHz as the reference, the
    /// clocks of all monitors come out right.
    fn synthesize_jr(&mut self) {
        let field = |at: u32, n: u32| (self.synth >> at & ((1 << n) - 1)) as f64;
        let (n, m) = (field(6, 7), field(13, 7));
        self.dot_hz = if m == 0.0 { 0.0 } else { 31_334_400.0 * n / m / (1 << (self.synth >> 4 & 3)) as f64 };
    }
    /// The clock generator takes 46 bits, one at a time, then a strobe. The
    /// fields were worked out from what the ROM sends for each monitor and the
    /// known dot clocks of those: 20 MHz * n / m / divider.
    fn synthesize(&mut self) {
        // The first bit sent is the top one here; fields come lowest bit first.
        let field = |at: u32, n: u32| (0..n).fold(0, |v, i| v | (self.synth >> (45 - at - i) & 1) << i);
        let (divider, m, n) = (field(15, 3) + 1, field(23, 8), field(33, 9));
        self.dot_hz = if m == 0 { 0.0 } else { 20e6 * n as f64 / (m * divider) as f64 };
    }

    /// The end of a line.
    pub fn event(&mut self) {
        if self.width != 0 && (self.first..self.first + self.height).contains(&self.line) {
            self.copy_line(self.line - self.first);
        }
        self.line += 1;
        if self.line == self.first + self.height {
            self.building.width = if self.width == 0 { 640 } else { self.width };
            self.building.height = self.height;
            self.building.depth = self.bits;
            self.building.row = self.row;
            self.building.palette.clear();
            if self.width == 0 {
                self.building.pixels.fill(0);
                self.building.palette.extend([[0; 3]; 2]);
            } else if self.bits <= 8 {
                self.building.palette.extend(&self.colors[..1 << self.bits]);
            }
            std::mem::swap(&mut self.building, &mut self.screen);
            self.frames += 1;
            if self.running {
                self.swatch[STATUS] |= BLANKING;
            }
        }
        if self.running && self.line == self.swatch[CURSOR_LINE] as usize {
            self.swatch[STATUS] |= CURSOR;
        }
        if self.line >= self.lines {
            self.frame_start += self.line_clocks * self.lines as u64 >> 16;
            self.line = 0;
            self.retime();
        }
        self.due = self.frame_start + (self.line_clocks * (self.line as u64 + 1) >> 16);
    }
    fn copy_line(&mut self, y: usize) {
        let base = (self.core[BASE_HI] as usize & 0xfff) << 9 | (self.core[BASE_LO] as usize & 15) << 5;
        let from = (base + y * (self.core[STRIDE] as usize) * 4) & (self.vram.len() - 1);
        let n = self.row.min(self.vram.len() - from);
        self.building.pixels[y * self.row..][..n].copy_from_slice(&self.vram[from..][..n]);
    }
    fn depth(&self) -> usize {
        match self.control[0] >> 2 & 7 {
            0 => 1,
            2 => 2,
            4 => 4,
            7 if self.control[1] & 0xc0 == 0xc0 => 16,
            7 => 32,
            _ => 8,
        }
    }
    pub fn describe(&self) -> String {
        format!(
            "video {}x{} at {} bits, {:.3} MHz, {} lines from {}, core {:x?}, swatch {:x?}, control {:x?}",
            self.width,
            self.height,
            self.bits,
            self.dot_hz / 1e6,
            self.lines,
            self.first,
            self.core,
            &self.swatch[..27],
            self.control
        )
    }
    pub fn irq(&self) -> bool {
        self.swatch[STATUS] & self.swatch[ENABLE] & (BLANKING | CURSOR) != 0
    }
    pub fn picture(&self) -> Picture<'_> {
        let s = &self.screen;
        Picture {
            width: s.width,
            height: s.height,
            depth: s.depth,
            row_bytes: s.row,
            pixels: &s.pixels[..s.row * s.height],
            palette: &s.palette,
        }
    }

    // ---- registers ------------------------------------------------------------------

    /// `scsi`: the data request line of the SCSI chip, which shows up here.
    pub fn read(&mut self, addr: u32, scsi: bool) -> u32 {
        let r = (addr >> 2 & 63) as usize;
        match addr >> 8 & 3 {
            0 => match r {
                // A line is low if the Mac or the monitor pulls it down. The
                // register shows the lines inverted.
                SENSE => !(self.core[SENSE] & self.monitor as u32) & 7,
                SCSI => self.core[SCSI] & !0x200 | (scsi as u32) << 9,
                VERSION => ((self.clock != Clock::Dp8531) as u32 * 3) << 9,
                0..=15 => self.core[r],
                _ => 0,
            },
            1 => self.swatch[r],
            2 => match addr >> 4 & 15 {
                0 => self.index as u32,
                1 => {
                    let v = self.colors[self.index as usize][self.part];
                    self.next_part();
                    v as u32
                }
                2 if self.index == 1 && (self.clock != Clock::Dp8531) => self.control[1] as u32 & 0xf0 | 1,
                2 => self.control[0] as u32,
                _ => 0,
            },
            _ => 0,
        }
    }
    fn next_part(&mut self) {
        self.part += 1;
        if self.part == 3 {
            (self.index, self.part) = (self.index.wrapping_add(1), 0);
        }
    }
    pub fn write(&mut self, addr: u32, v: u32) {
        let r = (addr >> 2 & 63) as usize;
        match addr >> 8 & 3 {
            0 if r < 16 => self.core[r] = v & 0xfff,
            0 => {}
            1 => match r {
                STATUS => {}
                CLEAR_CURSOR => self.swatch[STATUS] &= !CURSOR,
                CLEAR_BLANKING => self.swatch[STATUS] &= !BLANKING,
                _ => self.swatch[r] = v & 0xfff,
            },
            2 => match addr >> 4 & 15 {
                0 => (self.index, self.part) = (v as u8, 0),
                1 => {
                    self.colors[self.index as usize][self.part] = v as u8;
                    self.next_part();
                }
                2 => self.control[(self.index == 1 && (self.clock != Clock::Dp8531)) as usize] = v as u8,
                _ => {}
            },
            _ if self.clock == Clock::Dp8531 => {
                let r = addr as usize >> 4 & 15;
                self.nibbles[r] = v & 15;
                if r == 15 {
                    self.synthesize_dp8531();
                }
            }
            _ if self.clock == Clock::MemcJr => {
                // Bit 0 is data, bit 1 a clock for it, bit 3 selects the chip.
                let was = std::mem::replace(&mut self.synth_lines, v & 15);
                if v & 8 == 0 && was & 8 != 0 {
                    self.synthesize_jr();
                } else if v & !was & 2 != 0 {
                    self.synth = self.synth >> 1 | (v as u64 & 1) << 19;
                }
            }
            _ => match addr >> 4 & 15 {
                0 => self.synth = self.synth << 1 | v as u64 & 1,
                1 => self.synthesize(),
                _ => {}
            },
        }
    }
}
