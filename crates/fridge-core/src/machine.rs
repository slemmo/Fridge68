//! What every emulated Mac offers to the program around it.

use crate::ethernet::Cable;
use crate::iwm::Drive;
use crate::rtc::Rtc;
use crate::screen::Monitor;
use crate::scsi::Scsi;
use crate::video_in::Frame;

/// A finished picture. Pixels are packed from the top bit down.
pub struct Picture<'a> {
    pub width: usize,
    pub height: usize,
    /// Bits per pixel: 1, 2, 4 or 8 with a palette; 16 (five bits a colour) or
    /// 32 (the last three bytes) without.
    pub depth: usize,
    pub row_bytes: usize,
    pub pixels: &'a [u8],
    /// Red, green and blue of each pixel value. With 16 or 32 bits it can be
    /// empty, or say how bright each of the 256 values of a colour is.
    pub palette: &'a [[u8; 3]],
}

pub fn rgb555(hi: u8, lo: u8) -> [u8; 3] {
    let v = (hi as u16) << 8 | lo as u16;
    [10, 5, 0].map(|s| {
        let c = (v >> s & 31) as u8;
        c << 3 | c >> 2
    })
}

pub const BLACK_ON_WHITE: [[u8; 3]; 2] = [[255; 3], [0; 3]];

impl Picture<'_> {
    /// A pixel of 16 or 32 bits.
    #[inline(always)]
    fn direct(&self, v: &[u8]) -> [u8; 3] {
        let c = if self.depth == 16 { rgb555(v[0], v[1]) } else { [v[1], v[2], v[3]] };
        if self.palette.len() < 256 {
            return c;
        }
        [0, 1, 2].map(|i| self.palette[c[i] as usize][i])
    }
    /// One line as red, green, blue and 255.
    pub fn rgba_line(&self, y: usize, out: &mut [[u8; 4]]) {
        let row = &self.pixels[y * self.row_bytes..];
        let out = &mut out[..self.width];
        let rgba = |[r, g, b]: [u8; 3]| [r, g, b, 255];
        match self.depth {
            16 | 32 => {
                for (p, v) in out.iter_mut().zip(row.chunks_exact(self.depth / 8)) {
                    *p = rgba(self.direct(v));
                }
            }
            d => {
                for (group, &b) in out.chunks_mut(8 / d).zip(row) {
                    for (i, p) in group.iter_mut().enumerate() {
                        *p = rgba(self.palette[(b << (i * d) >> (8 - d)) as usize]);
                    }
                }
            }
        }
    }
    pub fn rgb(&self, x: usize, y: usize) -> [u8; 3] {
        let i = y * self.row_bytes + x * self.depth / 8;
        if self.depth > 8 {
            return self.direct(&self.pixels[i..]);
        }
        let b = self.pixels[i];
        let v = b << (x * self.depth & 7) >> (8 - self.depth);
        self.palette[v as usize]
    }
}

pub trait Machine: Send {
    fn clock_hz(&self) -> u64;
    /// Clocks since power-on.
    fn now(&self) -> u64;
    /// Pictures finished since power-on.
    fn frames(&self) -> u64;
    /// Clocks from one picture to the next.
    fn frame_clocks(&self) -> u64;
    fn instructions(&self) -> u64;
    /// Accelerate the processor: see `pace`.
    fn set_pace(&mut self, step: u32);
    /// Run one processor instruction.
    fn step(&mut self);
    /// Run until the next vertical blanking.
    fn run_frame(&mut self);
    /// Run some instructions, but stop as soon as `frames` is not `frame` any
    /// more. True if that happened.
    fn run_part(&mut self, frame: u64, steps: u32) -> bool {
        for _ in 0..steps {
            if self.frames() != frame {
                return true;
            }
            self.step();
        }
        self.frames() != frame
    }
    /// The programmer's switch reset button.
    fn reset(&mut self);
    /// The programmer's interrupt button.
    fn interrupt(&mut self, down: bool);
    /// The processor has given up after a fault inside a fault.
    fn halted(&self) -> bool;
    /// The Mac has switched itself off.
    fn powered_off(&self) -> bool {
        false
    }

    fn picture(&self) -> Picture<'_>;
    /// Whether the picture may be another one than at the last call.
    fn picture_changed(&mut self) -> bool {
        true
    }
    /// Signed samples at 22,255 Hz since last taken.
    fn audio(&mut self) -> &mut Vec<i16>;

    /// `code` is a Mac virtual key code.
    fn key(&mut self, code: u8, down: bool);
    /// Relative movement in mouse counts.
    fn move_mouse(&mut self, dx: i32, dy: i32);
    /// Put the pointer at a place on the main screen, the way the mouse driver
    /// of Mac OS does it: in its low memory. False if Mac OS does not run yet,
    /// or keeps the pointer for itself.
    fn point(&mut self, x: i16, y: i16) -> bool {
        // ROMBase is there once the ROM has tested the memory and set it up.
        if !matches!(self.ram_at(0x2ae)[..4], [0, 0x40, 0, 0] | [0x40, _, 0, 0]) {
            return false;
        }
        let m = &mut self.ram_at_mut(0x800)[..0x100];
        // The pointer follows the mouse if CrsrCouple is not 0.
        let couple = m[0xcf];
        if couple == 0 {
            return false;
        }
        let at = [y.to_be_bytes(), x.to_be_bytes()].concat();
        if m[0x28..0x2c] != at[..] {
            m[0x28..0x2c].copy_from_slice(&at); // MTemp
            m[0x2c..0x30].copy_from_slice(&at); // RawMouse
            m[0xce] = couple; // CrsrNew
        }
        true
    }
    /// Mouse movement that has not reached the Mac yet.
    fn mouse_pending(&self) -> bool;
    fn set_button(&mut self, down: bool);
    /// Let go of every key and the mouse button.
    fn release_input(&mut self);

    /// Plug in another monitor. Only while it is off, and only some Macs.
    fn set_monitor(&mut self, _: Monitor) {}
    /// Put our own graphics card in a slot, in place of the built-in video.
    /// Only before it starts. False if this Mac has no slot for it.
    fn install_card(&mut self) -> bool {
        false
    }
    /// Its Ethernet port, if it has one.
    fn ethernet(&mut self) -> Option<&mut Cable> {
        None
    }

    /// What comes in at the video socket, if this Mac has one: false if not.
    /// None pulls the plug.
    fn set_video(&mut self, _: Option<Frame>) -> bool {
        false
    }

    fn drives(&mut self) -> &mut [Drive; 2];
    fn scsi(&mut self) -> &mut Scsi;
    fn rtc(&mut self) -> &mut Rtc;

    // For debugging.
    fn ram(&self) -> &[u8];
    /// Memory from an address that the running program would use.
    fn ram_at(&mut self, addr: u32) -> &[u8] {
        &self.ram()[addr as usize..]
    }
    /// The same, to change it.
    fn ram_at_mut(&mut self, addr: u32) -> &mut [u8];
    fn pc(&self) -> u32;
    /// The instruction word at the program counter, if it can be read without
    /// side effects.
    fn opcode(&self) -> Option<u16>;
    fn describe(&self) -> String;
}
