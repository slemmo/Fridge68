//! CIVIC, the picture maker of the 840AV, with the Sebastian colour table and
//! the Endeavor clock generator beside it.
//!
//! Every bit of a CIVIC register is bit 0 of a long word of its own, the lowest
//! one first. Offsets here are those of the first bit.

use crate::machine::{rgb555, Picture};
use crate::screen::{Monitor, Screen, MAX_HEIGHT, MAX_WIDTH};
use crate::video_in::{rgb, Format, VideoIn};
use fridge_cpu::state;

const PENDING: usize = 0x000;
const ENABLE: usize = 0x004;
const CAPTURED: usize = 0x008;
/// Forgets the field when it goes to 0.
const CAPTURE_SEEN: usize = 0x00c;
const CAPTURE_INTERRUPT: usize = 0x010;
/// Lines of outside video are 1536 bytes apart, not 1024.
const CAPTURE_WIDE: usize = 0x014;
/// The video memory keeps the field that it has.
const CAPTURE_STOP: usize = 0x018;
const INTERLACED: usize = 0x01c;
const DIVIDE: usize = 0x020;
const WIDE_BUS: usize = 0x04c;
const CONVOLVE: usize = 0x054;
const SYNC_OFF: usize = 0x06c;
/// These pull line 0, 1 or 2 low. The bit for line 0 is the other way round.
const PULL: usize = 0x05c;
const SENSE: usize = 0x080;
const STRIDE: usize = 0x08c;
const BASE: usize = 0x0c0;
const INTERRUPT: usize = 0x110;
const ACKNOWLEDGE: usize = 0x120;
const LEFT: usize = 0x380;
const RIGHT: usize = 0x3c0;
const LINE_TOTAL: usize = 0x400;
const TOTAL: usize = 0x480;
/// Where the outside video is on the screen, counted like the four around the
/// picture itself.
const LAYER_LEFT: usize = 0x1c0;
const LAYER_RIGHT: usize = 0x240;
const LAYER_TOP: usize = 0x5c0;
const LAYER_BOTTOM: usize = 0x600;
const TOP: usize = 0x580;
const BOTTOM: usize = 0x640;
const LINE: usize = 0x6c0;

/// Video from outside begins here in the video memory.
const LAYER: usize = 0x10_0800;

struct Window {
    left: i32,
    right: i32,
    top: i32,
    bottom: i32,
    format: Format,
    signed: bool,
}

pub struct Civic {
    pub vram: Vec<u8>,
    clock_hz: u64,
    pub monitor: Monitor,
    bits: [bool; 0x200],
    /// The memory controller picks the reference for the dot clock.
    pub ntsc: bool,
    synth: [u8; 2],
    /// Colour tables for the picture and for video from outside.
    colors: [[[u8; 4]; 256]; 2],
    index: u8,
    part: usize,
    control: u8,

    /// Processor clocks per line, times 65536.
    line_clocks: u64,
    lines: usize,
    first: usize,
    /// Lines that the beam draws, and lines of the picture.
    drawn: usize,
    height: usize,
    width: usize,
    depth: usize,
    /// Pixels per step of the horizontal counters.
    unit: f64,
    row: usize,
    frame_start: u64,
    line: usize,
    pub due: u64,
    pub screen: Screen,
    /// A field from outside has come in.
    captured: bool,
    /// How the video in the memory is written: None if there is none.
    layer: Option<(Format, bool)>,
}

impl Civic {
    pub fn new(clock_hz: u64, vram: usize) -> Self {
        let mut c = Self {
            vram: vec![0; vram],
            clock_hz,
            monitor: Monitor::default(),
            bits: [false; 0x200],
            ntsc: false,
            synth: [0; 2],
            colors: [[[0; 4]; 256]; 2],
            index: 0,
            part: 0,
            control: 0,
            line_clocks: 0,
            lines: 0,
            first: 0,
            drawn: 0,
            height: 0,
            width: 0,
            depth: 1,
            unit: 0.0,
            row: 80,
            frame_start: 0,
            line: 0,
            due: 0,
            screen: Screen::new(),
            captured: false,
            layer: None,
        };
        c.retime();
        c.due = c.line_clocks >> 16;
        c
    }
    pub fn reset(&mut self) {
        self.bits = [false; 0x200];
        self.captured = false;
    }

    fn bit(&self, at: usize) -> bool {
        self.bits[at >> 2]
    }
    fn field(&self, at: usize, width: usize) -> usize {
        (0..width).fold(0, |v, i| v | (self.bits[(at >> 2) + i] as usize) << i)
    }

    // ---- timing -------------------------------------------------------------------

    /// The generator multiplies one of the two television clocks by 8 M / N.
    /// Worked out from the numbers in the ROM and the known clocks of monitors.
    fn dot_hz(&self) -> f64 {
        let reference = if self.ntsc { 14_318_180.0 } else { 17_734_475.0 };
        8.0 * reference * self.synth[0] as f64 / self.synth[1].max(1) as f64
    }
    fn retime(&mut self) {
        let depth = 1 << (self.control & 7).min(5);
        // Horizontal counts are in halves of what one access to the video
        // memory brings, after a divider.
        let access = if self.bit(WIDE_BUS) { 64 } else { 32 };
        let unit = (access / depth >> self.field(DIVIDE, 3)) as f64 / 2.0;
        let total = (self.field(LINE_TOTAL, 12) + 2) as f64 * unit;
        let half_lines = self.field(TOTAL, 12);
        let (top, bottom) = (self.field(TOP, 12), self.field(BOTTOM, 12));
        let width = self.field(RIGHT, 12).saturating_sub(self.field(LEFT, 12)) as f64 * unit;
        let line = total / self.dot_hz();
        let frame = line * half_lines as f64 / 2.0;
        if self.bit(ENABLE) && bottom > top && bottom <= half_lines && (0.005..0.05).contains(&frame) {
            self.line_clocks = (line * self.clock_hz as f64 * 65536.0) as u64;
            (self.lines, self.first) = (half_lines / 2, top / 2);
            self.drawn = ((bottom - top) / 2).min(MAX_HEIGHT);
            // Both halves of an interlaced picture are taken at once.
            self.height = if self.bit(INTERLACED) { (2 * self.drawn).min(MAX_HEIGHT) } else { self.drawn };
            self.unit = unit;
            self.width = if self.bit(SYNC_OFF) { 0 } else { (width as usize).min(MAX_WIDTH) };
            if self.bit(CONVOLVE) {
                self.width /= 2;
            }
        } else {
            // Nothing to show, but the world outside still counts pictures.
            self.line_clocks = self.clock_hz * 65536 / 35_000;
            (self.lines, self.first, self.drawn, self.height, self.width) = (525, 40, 480, 480, 0);
        }
        self.depth = if self.width == 0 { 1 } else { depth };
        self.row = if self.width == 0 { 640 } else { self.width }.div_ceil(8) * self.depth;
    }
    /// The part of the screen that shows video from outside.
    fn window(&self) -> Option<Window> {
        let (format, signed) = self.layer?;
        let unit = |v: usize| (v as f64 * self.unit) as i32;
        let left = unit(self.field(LAYER_LEFT, 12)) - unit(self.field(LEFT, 12)) + 1;
        let right = unit(self.field(LAYER_RIGHT, 12)) - unit(self.field(LEFT, 12)) + 1;
        let line =
            |at| (self.field(at, 12) as i32 - self.field(TOP, 12) as i32) * self.height as i32 / self.drawn as i32 / 2;
        let w = Window { left, right, top: line(LAYER_TOP), bottom: line(LAYER_BOTTOM), format, signed };
        // Millions of colours need the whole video memory.
        let seen = self.width != 0
            && !self.bit(WIDE_BUS)
            && (w.left.max(0)..w.right.min(self.width as i32)).len() != 0
            && (w.top.max(0)..w.bottom.min(self.height as i32)).len() != 0;
        seen.then_some(w)
    }
    /// The graphics say for every pixel how much of the video shows through.
    fn mix(&mut self, w: Window, palette: &[[u8; 4]]) {
        let (vram, depth, width) = (&self.vram[LAYER..], self.depth, self.width);
        let row = if self.bit(CAPTURE_WIDE) { 1536 } else { 1024 };
        // 32 steps for each colour.
        let table = &self.colors[1];
        let correct = |c: [u8; 3]| {
            [0, 1, 2].map(|i| {
                let at = |n: usize| table[n.min(31)][i] as usize;
                let (n, part) = (c[i] as usize >> 3, c[i] as usize & 7);
                ((at(n) * (8 - part) + at(n + 1) * part) / 8) as u8
            })
        };
        let bright = |c: [u8; 3]| [0, 1, 2].map(|i| palette[c[i] as usize][i]);
        let turn = if w.signed { 0x80 } else { 0 };
        self.screen.finish_mixed(width, self.height, self.row, |y, line, out| {
            let from = (y as i32 - w.top) as usize;
            let inside = (w.top..w.bottom).contains(&(y as i32));
            let video = vram.get(from.wrapping_mul(row)..).filter(|_| inside).unwrap_or(&[]);
            for (x, out) in out.chunks_exact_mut(4).enumerate() {
                let (color, through) = match depth {
                    32 => (bright([line[4 * x + 1], line[4 * x + 2], line[4 * x + 3]]), line[4 * x]),
                    16 => (bright(rgb555(line[2 * x], line[2 * x + 1])), if line[2 * x] & 0x80 != 0 { 255 } else { 0 }),
                    d => {
                        let [r, g, b, a] = palette[(line[x * d / 8] << (x * d & 7) >> (8 - d)) as usize];
                        ([r, g, b], a)
                    }
                };
                out[1..].copy_from_slice(&color);
                if through == 0 || !(w.left..w.right).contains(&(x as i32)) {
                    continue;
                }
                let i = (x as i32 - w.left) as usize;
                let seen = match w.format {
                    Format::Rgb => video.get(2 * i..2 * i + 2).map(|v| rgb555(v[0], v[1])),
                    Format::Yuv => {
                        video.get(i / 2 * 4..i / 2 * 4 + 4).map(|v| rgb(v[i % 2 * 2], v[1] ^ turn, v[3] ^ turn))
                    }
                    Format::Grey => video.get(i).map(|&v| [v; 3]),
                };
                let Some(seen) = seen.map(correct) else { continue };
                let t = through as u32;
                for (o, s) in out[1..].iter_mut().zip(seen) {
                    *o = ((*o as u32 * (255 - t) + s as u32 * t) / 255) as u8;
                }
            }
        });
    }
    pub fn frame_clocks(&self) -> u64 {
        self.line_clocks * self.lines as u64 >> 16
    }
    /// The end of a line.
    pub fn event(&mut self) {
        if self.width != 0 && (self.first..self.first + self.drawn).contains(&self.line) {
            let y = self.line - self.first;
            let (base, stride) = (self.field(BASE, 9) * 32, self.field(STRIDE, 8) * 32);
            if self.height > self.drawn {
                for y in (2 * y..2 * y + 2).take_while(|&y| y < self.height) {
                    self.screen.line(y, self.row, &self.vram, base + y * stride / 2);
                }
            } else {
                self.screen.line(y, self.row, &self.vram, base + y * stride);
            }
        }
        self.line += 1;
        if self.line == self.first + self.drawn {
            // The colours of few bits are spread over the whole table.
            // Thousands of colours have a table of 32 steps, at its beginning.
            let n = 1usize << self.depth.min(8);
            let entry = |i| if self.depth == 16 { i >> 3 } else { (i + 1) * 256 / n - 1 };
            let palette: Vec<_> = (0..n).map(|i| self.colors[0][entry(i)]).collect();
            match self.window() {
                Some(w) => self.mix(w, &palette),
                None => {
                    let palette = palette.iter().map(|c| [c[0], c[1], c[2]]);
                    self.screen.finish(self.width, self.height, self.depth, self.row, palette);
                }
            }
            self.bits[PENDING >> 2] = true;
        }
        if self.line >= self.lines {
            self.frame_start += self.line_clocks * self.lines as u64 >> 16;
            self.line = 0;
            self.retime();
        }
        self.due = self.frame_start + (self.line_clocks * (self.line as u64 + 1) >> 16);
    }
    /// A field of video from outside is over.
    pub fn field_over(&mut self, video: &mut VideoIn) {
        let row = if self.bit(CAPTURE_WIDE) { 1536 } else { 1024 };
        let stopped = self.bit(CAPTURE_STOP);
        self.captured |= video.field(&mut self.vram[LAYER..], row, stopped);
        self.layer = Some((video.format, video.signed));
    }
    pub fn irq(&self) -> bool {
        self.bit(PENDING) && self.bit(INTERRUPT) || self.captured && self.bit(CAPTURE_INTERRUPT)
    }
    pub fn picture(&self) -> Picture<'_> {
        self.screen.picture()
    }
    pub fn describe(&self) -> String {
        format!(
            "video {}x{} at {} bits, {:.3} MHz, {} lines from {}, base {:x}, stride {:x}, control {:02x}",
            self.width,
            self.height,
            self.depth,
            self.dot_hz() / 1e6,
            self.lines,
            self.first,
            self.field(BASE, 9) * 32,
            self.field(STRIDE, 8) * 32,
            self.control
        )
    }

    // ---- registers ------------------------------------------------------------------

    pub fn read(&self, addr: u32) -> u32 {
        let a = addr as usize & 0x7fc;
        (match a {
            // Low when a picture from outside has arrived.
            CAPTURED => !self.captured,
            SYNC_OFF => !self.bit(a),
            SENSE..=0x88 => self.monitor.sense(self.field(PULL, 3) as u8 ^ 1) >> ((a - SENSE) >> 2) & 1 != 0,
            LINE..=0x6ec => self.line >> ((a - LINE) >> 2) & 1 != 0,
            _ => self.bit(a),
        }) as u32
    }
    pub fn write(&mut self, addr: u32, v: u32) {
        let a = addr as usize & 0x7fc;
        match a {
            PENDING | CAPTURED => {}
            _ => self.bits[a >> 2] = v & 1 != 0,
        }
        if a == CAPTURE_SEEN && v & 1 == 0 {
            self.captured = false;
        }
        if a == ACKNOWLEDGE && v & 1 == 0 {
            self.bits[PENDING >> 2] = false;
        }
    }
    /// The dot clock generator.
    pub fn synth(&mut self, addr: u32, v: u8) {
        if let r @ 0..=1 = addr as usize >> 4 & 3 {
            self.synth[r] = v;
        }
    }
    /// Sebastian.
    pub fn color_read(&mut self, addr: u32) -> u8 {
        match addr >> 4 & 3 {
            0 => self.index,
            1 => {
                let v = self.colors[self.table()][self.index as usize][self.part];
                self.next_part();
                v
            }
            2 => self.control,
            _ => 0,
        }
    }
    pub fn color_write(&mut self, addr: u32, v: u8) {
        match addr >> 4 & 3 {
            0 => (self.index, self.part) = (v, 0),
            1 => {
                self.colors[self.table()][self.index as usize][self.part] = v;
                self.next_part();
            }
            2 => self.control = v,
            _ => {}
        }
    }
    fn table(&self) -> usize {
        (self.control >> 6 & 1) as usize
    }
    fn next_part(&mut self) {
        // Only the graphics have a fourth part, how much video shows through.
        self.part = (self.part + 1) % if self.table() == 0 { 4 } else { 3 };
        if self.part == 0 {
            self.index = self.index.wrapping_add(1);
        }
    }
}

state!(Window { left, right, top, bottom, format, signed });
state!(Civic { clock_hz, monitor, bits, ntsc, synth, colors, index, part, control, line_clocks, lines, first, drawn, height, width, depth, unit, row, frame_start, line, due, screen, captured, layer; part vram });
