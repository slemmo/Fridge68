//! A picture that is drawn line by line while the last one is on show.

use crate::machine::Picture;
use fridge_cpu::state;

pub const MAX_WIDTH: usize = 1280;
pub const MAX_HEIGHT: usize = 1024;

/// What the Mac can find on its monitor port.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Monitor {
    /// Changes its size when the Mac asks for it.
    #[default]
    MultipleScan = 0,
    Rgb13 = 1,
    Rgb12 = 2,
    Rgb16 = 3,
    Rgb19 = 4,
    Rgb21 = 5,
    Portrait = 6,
    /// Nothing is connected.
    None = 7,
}
impl Monitor {
    /// What can be connected.
    pub const ALL: [Self; 7] =
        [Self::MultipleScan, Self::Rgb13, Self::Rgb12, Self::Rgb16, Self::Rgb19, Self::Rgb21, Self::Portrait];

    /// The three sense lines while the Mac pulls some of them low. Newer
    /// monitors join lines, so that each one pulled gives another pattern.
    pub fn sense(self, pulled: u8) -> u8 {
        // At rest, and the two other lines while line 2, 1 or 0 is low.
        let (rest, codes) = match self {
            // Apple's 20-inch model, which has the most sizes.
            Self::MultipleScan => (6, [0b10, 0b00, 0b11]),
            Self::Rgb13 => (6, [0b10, 0b10, 0b11]),
            Self::Rgb12 => (2, [0b10, 0b00, 0b01]),
            Self::Rgb16 => (7, [0b10, 0b11, 0b01]),
            Self::Rgb19 => (7, [0b11, 0b10, 0b10]),
            Self::Rgb21 => (0, [0, 0, 0]),
            Self::Portrait => (1, [0b01, 0b01, 0b00]),
            Self::None => (7, [0b11, 0b11, 0b11]),
        };
        let spread = [codes[0], (codes[1] & 2) << 1 | codes[1] & 1, codes[2] << 1];
        (0..3).filter(|i| pulled & 4 >> i != 0).fold(rest & !pulled, |v, i| v & spread[i])
    }
}

struct Page {
    pixels: Vec<u8>,
    width: usize,
    height: usize,
    depth: usize,
    row: usize,
    palette: Vec<[u8; 3]>,
}
impl Page {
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

pub struct Screen {
    shown: Page,
    building: Page,
    /// Pictures finished.
    pub frames: u64,
}

impl Screen {
    pub fn new() -> Self {
        Self { shown: Page::new(), building: Page::new(), frames: 0 }
    }
    /// `row` bytes per line, from this place in video memory.
    pub fn line(&mut self, y: usize, row: usize, vram: &[u8], from: usize) {
        let from = from & (vram.len() - 1);
        let n = row.min(vram.len() - from);
        self.building.pixels[y * row..][..n].copy_from_slice(&vram[from..][..n]);
    }
    /// The picture is complete. Without a width it is black.
    pub fn finish(
        &mut self,
        width: usize,
        height: usize,
        depth: usize,
        row: usize,
        palette: impl Iterator<Item = [u8; 3]>,
    ) {
        let p = &mut self.building;
        p.width = if width == 0 { 640 } else { width };
        (p.height, p.depth, p.row) = (height, depth, row);
        p.palette.clear();
        if width == 0 {
            p.pixels.fill(0);
            p.palette.extend([[0; 3]; 2]);
        } else {
            p.palette.extend(palette);
        }
        std::mem::swap(&mut self.building, &mut self.shown);
        self.frames += 1;
    }
    /// The same for a picture of `row` bytes per line that something is laid
    /// over: `mix` makes one line of it into red, green and blue, with an
    /// unused byte before them.
    pub fn finish_mixed(
        &mut self,
        width: usize,
        height: usize,
        row: usize,
        mut mix: impl FnMut(usize, &[u8], &mut [u8]),
    ) {
        let p = &mut self.building;
        let mut line = vec![0; width * 4];
        // From the bottom, as lines only get longer.
        for y in (0..height).rev() {
            mix(y, &p.pixels[y * row..][..row], &mut line);
            p.pixels[y * width * 4..][..width * 4].copy_from_slice(&line);
        }
        (p.width, p.height, p.depth, p.row) = (width, height, 32, width * 4);
        p.palette.clear();
        std::mem::swap(&mut self.building, &mut self.shown);
        self.frames += 1;
    }
    pub fn picture(&self) -> Picture<'_> {
        let s = &self.shown;
        Picture {
            width: s.width,
            height: s.height,
            depth: s.depth,
            row_bytes: s.row,
            pixels: &s.pixels[..s.row * s.height],
            palette: &s.palette,
        }
    }
}

state!(
    enum Monitor {
        MultipleScan,
        Rgb13,
        Rgb12,
        Rgb16,
        Rgb19,
        Rgb21,
        Portrait,
        None,
    }
);
state!(Page { pixels, width, height, depth, row, palette });
state!(Screen { shown, building, frames });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sense_lines() {
        // Apple's extended codes: the other two lines with 2, 1 and 0 pulled.
        let code = |m: Monitor| {
            let (a, b, c) = (m.sense(4), m.sense(2), m.sense(1));
            (m.sense(0), (a & 3) << 4 | (b >> 1 & 2 | b & 1) << 2 | c >> 1)
        };
        let all = [(6, 0x23), (6, 0x2b), (2, 0x21), (7, 0x2d), (7, 0x3a), (0, 0), (1, 0x14)];
        assert_eq!(Monitor::ALL.map(code), all);
        assert!(Monitor::ALL.iter().enumerate().all(|(i, &m)| m as usize == i));
    }
}
