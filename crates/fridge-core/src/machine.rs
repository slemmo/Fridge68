//! What every emulated Mac offers to the program around it.

use crate::iwm::Drive;
use crate::rtc::Rtc;
use crate::scsi::Scsi;

/// A finished picture. Pixels are packed from the top bit down.
pub struct Picture<'a> {
    pub width: usize,
    pub height: usize,
    /// Bits per pixel: 1, 2, 4 or 8.
    pub depth: usize,
    pub row_bytes: usize,
    pub pixels: &'a [u8],
    /// Red, green and blue of each pixel value.
    pub palette: &'a [[u8; 3]],
}

pub const BLACK_ON_WHITE: [[u8; 3]; 2] = [[255; 3], [0; 3]];

impl Picture<'_> {
    pub fn rgb(&self, x: usize, y: usize) -> [u8; 3] {
        let b = self.pixels[y * self.row_bytes + x * self.depth / 8];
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
    /// Run one processor instruction.
    fn step(&mut self);
    /// Run until the next vertical blanking.
    fn run_frame(&mut self);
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
    /// Signed samples at 22,255 Hz since last taken.
    fn audio(&mut self) -> &mut Vec<i16>;

    /// `code` is a Mac virtual key code.
    fn key(&mut self, code: u8, down: bool);
    /// Relative movement in mouse counts.
    fn move_mouse(&mut self, dx: i32, dy: i32);
    /// Mouse movement that has not reached the Mac yet.
    fn mouse_pending(&self) -> bool;
    fn set_button(&mut self, down: bool);
    /// Let go of every key and the mouse button.
    fn release_input(&mut self);

    fn drives(&mut self) -> &mut [Drive; 2];
    fn scsi(&mut self) -> &mut Scsi;
    fn rtc(&mut self) -> &mut Rtc;

    // For debugging.
    fn ram(&self) -> &[u8];
    /// Memory from an address that the running program would use.
    fn ram_at(&mut self, addr: u32) -> &[u8] {
        &self.ram()[addr as usize..]
    }
    fn pc(&self) -> u32;
    /// The instruction word at the program counter, if it can be read without
    /// side effects.
    fn opcode(&self) -> Option<u16>;
    fn describe(&self) -> String;
}
