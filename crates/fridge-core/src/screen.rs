//! A picture that is drawn line by line while the last one is on show.

use crate::machine::Picture;

pub const MAX_WIDTH: usize = 1152;
pub const MAX_HEIGHT: usize = 870;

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
        } else if depth <= 8 {
            p.palette.extend(palette);
        }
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
