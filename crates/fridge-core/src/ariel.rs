//! The built-in video of the first Power Macs: AMIC reads the picture from main
//! memory, and the Ariel II has the colours.

use crate::machine::Picture;
use crate::screen::{Monitor, Screen};
use fridge_cpu::state;

/// Lines that are copied at once.
const STRIP: usize = 8;

/// The mode without a monitor: nothing counts lines.
const NO_TIMING: u8 = 0x1f;

struct Timing {
    dot_hz: u64,
    width: usize,
    height: usize,
    /// Pixels in a line, and lines, with blanking.
    total: [u64; 2],
}

pub struct Ariel {
    hz: u64,
    pub monitor: Monitor,
    mode: u8,
    depth: u8,
    sense: u8,
    config: u8,
    colors: [[u8; 3]; 256],
    index: u8,
    part: usize,
    /// Of the picture that is being drawn.
    now: (u8, u8),
    line: usize,
    started: u64,
    pub due: u64,
    /// The vertical blanking has come.
    pub blanking: bool,
    pub screen: Screen,
}

impl Ariel {
    pub fn new(hz: u64) -> Self {
        let mut a = Self {
            hz,
            monitor: Monitor::default(),
            mode: 0x9f,
            depth: 0,
            sense: 7,
            config: 8,
            colors: [[0; 3]; 256],
            index: 0,
            part: 0,
            now: (0x9f, 0),
            line: 0,
            started: 0,
            due: 0,
            blanking: false,
            screen: Screen::new(),
        };
        a.due = a.line_end(STRIP);
        a
    }
    pub fn reset(&mut self) {
        (self.mode, self.depth, self.sense, self.blanking) = (0x9f, 0, 7, false);
    }
    fn timing(&self) -> Timing {
        let t = |dot_hz, width, height, a, b| Timing { dot_hz, width, height, total: [a, b] };
        match self.now.0 & 0x1f {
            1 => t(57_283_200, 640, 870, 832, 918),
            2 => t(15_667_200, 512, 384, 640, 407),
            9 => t(57_283_200, 832, 624, 1152, 667),
            0xb => t(25_175_000, 640, 480, 800, 525),
            _ => t(31_334_400, 640, 480, 896, 525),
        }
    }
    fn line_end(&self, line: usize) -> u64 {
        let t = self.timing();
        self.started + line as u64 * t.total[0] * self.hz / t.dot_hz
    }
    pub fn frame_clocks(&self) -> u64 {
        self.line_end(self.timing().total[1] as usize) - self.started
    }
    /// So many lines are over. `vram` is where the picture is in memory.
    pub fn event(&mut self, vram: &[u8]) {
        let t = self.timing();
        if self.line == t.height {
            // The blanking is over.
            self.started = self.due;
            self.line = 0;
            self.now = (self.mode, self.depth);
            self.due = self.line_end(STRIP);
            return;
        }
        let on = self.now.0 & 0x80 == 0;
        let depth = 1usize << self.now.1.min(4);
        let row = t.width * depth / 8;
        let end = (self.line + STRIP).min(t.height);
        if on {
            (self.line..end).for_each(|y| self.screen.line(y, row, vram, y * row));
        }
        self.line = end;
        if end < t.height {
            self.due = self.line_end((end + STRIP).min(t.height));
            return;
        }
        // The colours of few bits are spread over the table.
        let n = 1usize << depth.min(8);
        // A monitor with grays only is connected to the blue signal.
        let grays = self.monitor == Monitor::Portrait;
        let color = |i: usize| if grays { [self.colors[i][2]; 3] } else { self.colors[i] };
        let colors = (0..n).map(|i| color((i + 1) * 256 / n - 1));
        let width = if on { t.width } else { 0 };
        if depth == 16 {
            // 32 of them, for the 5 bits of each part.
            self.screen.finish(width, t.height, 16, row, (0..256).map(|i| color(i >> 3)));
        } else {
            self.screen.finish(width, t.height, if on { depth } else { 1 }, if on { row } else { 80 }, colors);
        }
        // A dark screen still has it, and a driver waits for it.
        self.blanking |= self.mode & NO_TIMING != NO_TIMING;
        self.due = self.line_end(t.total[1] as usize);
    }
    pub fn picture(&self) -> Picture<'_> {
        self.screen.picture()
    }
    pub fn describe(&self) -> String {
        format!("video mode {:02x} depth {} sense {:02x} config {:02x}", self.mode, self.depth, self.sense, self.config)
    }

    // ---- registers ------------------------------------------------------------------

    pub fn color(&mut self, reg: u32, write: Option<u8>) -> u8 {
        let c = &mut self.colors[self.index as usize][self.part];
        let old = match reg {
            0 => self.index,
            1 => *c,
            _ => self.config,
        };
        match (reg, write) {
            (0, Some(v)) => (self.index, self.part) = (v, 0),
            (1, _) => {
                *c = write.unwrap_or(*c);
                self.part += 1;
                if self.part == 3 {
                    (self.part, self.index) = (0, self.index.wrapping_add(1));
                }
            }
            (2, Some(v)) => self.config = v,
            _ => {}
        }
        old
    }
    pub fn video(&mut self, reg: u32, write: Option<u8>) -> u8 {
        match (reg, write) {
            (0, Some(v)) => {
                self.mode = v;
                self.blanking &= v & NO_TIMING != NO_TIMING;
            }
            (1, Some(v)) => self.depth = v & 7,
            (2, Some(v)) => self.sense = v & 15,
            (0, None) => return self.mode,
            (1, None) => return self.depth,
            (2, None) => {
                // A bit that is 0 drives its line, all of them to the same level.
                let pulled = if self.sense & 8 == 0 { !self.sense & 7 } else { 0 };
                return self.sense | self.monitor.sense(pulled) << 4;
            }
            _ => {}
        }
        0
    }
}

state!(Ariel {
    hz,
    monitor,
    mode,
    depth,
    sense,
    config,
    colors,
    index,
    part,
    now,
    line,
    started,
    due,
    blanking,
    screen
});
