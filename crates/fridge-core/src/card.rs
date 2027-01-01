//! Fridge68's own graphics card for a NuBus slot. No such card was ever made:
//! it exists to give a Mac modern screen sizes in all depths, with memory as
//! quick as the Mac's own. The Mac finds a declaration ROM and a driver on it
//! like on any other card (tools/videocard).
//!
//! In the 16 MB of its slot: the picture from the start, registers at $F00000,
//! and the ROM at the end.

use crate::machine::Picture;
use crate::se30::{get, put};
use fridge_cpu::state;

const ROM: &[u8] = include_bytes!("card.bin");
const VRAM: usize = 0xf0_0000;

/// In the order of the driver's list.
const SIZES: [(usize, usize); 15] = [
    (640, 480),
    (800, 600),
    (832, 624),
    (1024, 768),
    (1152, 870),
    (1280, 720),
    (1280, 800),
    (1280, 1024),
    (1440, 900),
    (1600, 900),
    (1600, 1200),
    (1680, 1050),
    (1920, 1080),
    (1920, 1200),
    (2560, 1440),
];
pub const MAX_WIDTH: usize = 2560;
pub const MAX_HEIGHT: usize = 1440;
/// Pictures in a second.
const RATE: u64 = 60;

pub struct Card {
    slot: u32,
    clock_hz: u64,
    vram: Vec<u8>,

    width: usize,
    height: usize,
    depth: usize,
    /// Colours as the Mac wrote them.
    colors: [[u8; 3]; 256],
    /// How bright each value of red, green and blue becomes.
    gamma: [[u8; 3]; 256],
    index: usize,
    /// Only brightness, for grays.
    grays: bool,
    /// Of the last picture.
    palette: Vec<[u8; 3]>,

    enabled: bool,
    pending: bool,
    /// Something was written since the picture was last asked for.
    dirty: bool,
    pub frames: u64,
    pub due: u64,

    /// For a Macintosh II, whose QuickDraw uses 24-bit addresses: the screen's
    /// memory is also at $s00000 in the slot, so that $Fss00000 finds it either
    /// way. Nowhere in other Macs.
    window: usize,
    /// There it is also at the end of the first megabyte, as the first version of the
    /// Macintosh II's ROM looks for it with 24-bit addresses only.
    rom: &'static [u8],
}

impl Card {
    pub fn new(slot: u32, clock_hz: u64) -> Self {
        let mut c = Self {
            slot,
            clock_hz,
            vram: vec![0; VRAM],
            width: 0,
            height: 0,
            depth: 0,
            colors: [[0; 3]; 256],
            gamma: [[0; 3]; 256],
            index: 0,
            grays: false,
            palette: vec![],
            enabled: false,
            pending: false,
            dirty: true,
            frames: 0,
            due: clock_hz / RATE,
            window: VRAM,
            rom: ROM,
        };
        c.reset();
        c
    }
    pub fn with_window(slot: u32, clock_hz: u64) -> Self {
        Self { window: (slot as usize) << 20, rom: include_bytes!("card2.bin"), ..Self::new(slot, clock_hz) }
    }
    /// A place in the slot.
    #[inline]
    fn place(&self, addr: u32) -> usize {
        let a = addr as usize & 0xff_ffff;
        if (self.window..VRAM).contains(&a) {
            a - self.window
        } else {
            a
        }
    }
    /// The screen stays black until the Mac has chosen a size.
    pub fn reset(&mut self) {
        (self.width, self.height, self.depth) = (640, 480, 1);
        self.colors = [[0; 3]; 256];
        self.gamma = std::array::from_fn(|i| [i as u8; 3]);
        (self.grays, self.enabled, self.pending) = (false, false, false);
        self.palette = vec![[0; 3]; 256];
        self.dirty = true;
    }
    pub fn frame_clocks(&self) -> u64 {
        self.clock_hz / RATE
    }
    /// Vertical blanking.
    pub fn event(&mut self) {
        self.frames += 1;
        self.due = (self.frames + 1) * self.clock_hz / RATE;
        self.pending = true;
        if self.depth > 8 {
            self.palette.copy_from_slice(&self.gamma);
            return;
        }
        let shown = self.colors.map(|c| {
            let [r, g, b] = c.map(|v| v as u32);
            let c = if self.grays { [((30 * r + 59 * g + 11 * b) / 100) as u8; 3] } else { c };
            [0, 1, 2].map(|i| self.gamma[c[i] as usize][i])
        });
        self.palette.copy_from_slice(&shown);
    }
    /// The interrupt line of its slot, as a bit counted from slot 9.
    pub fn slot_bit(&self) -> u8 {
        ((self.pending && self.enabled) as u8) << (self.slot - 9)
    }
    #[inline]
    pub fn here(&self, addr: u32) -> bool {
        addr >> 24 == 0xf0 | self.slot
    }

    fn row(&self) -> usize {
        (self.width * self.depth / 8).next_multiple_of(16)
    }
    pub fn picture(&self) -> Picture<'_> {
        Picture {
            width: self.width,
            height: self.height,
            depth: self.depth,
            row_bytes: self.row(),
            pixels: &self.vram[..self.row() * self.height],
            palette: &self.palette[..1 << self.depth.min(8)],
        }
    }
    pub fn changed(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }
    pub fn describe(&self) -> String {
        format!(
            "card in slot {:x}: {}x{} at {} bits, interrupts {}",
            self.slot, self.width, self.height, self.depth, self.enabled
        )
    }

    #[inline]
    pub fn read(&self, addr: u32, size: u32) -> u32 {
        let a = self.place(addr);
        if a + size as usize <= VRAM {
            let early = 0x10_0000 - self.rom.len();
            if self.window < VRAM && (early..0x10_0000).contains(&(addr as usize & 0xff_ffff)) {
                return self.rom_read(a - early, size);
            }
            return get(&self.vram, a, size);
        }
        if let Some(a) = a.checked_sub(0x100_0000 - self.rom.len()) {
            return self.rom_read(a, size);
        }
        let v = match a.wrapping_sub(VRAM) & !3 {
            0 => u32::from_be_bytes(*b"FR68"),
            8 => self.enabled as u32,
            12 => self.pending as u32,
            20 => {
                let [r, g, b] = self.colors[self.index];
                u32::from_be_bytes([0, r, g, b])
            }
            28 => self.grays as u32,
            _ => 0,
        };
        v << (8 * (addr & 3)) >> (32 - 8 * size)
    }
    fn rom_read(&self, a: usize, size: u32) -> u32 {
        if a + size as usize <= self.rom.len() {
            get(self.rom, a, size)
        } else {
            0
        }
    }
    /// Registers take long words. True if one was written, which may have
    /// changed the interrupt line.
    #[inline]
    pub fn write(&mut self, addr: u32, size: u32, v: u32) -> bool {
        let a = self.place(addr);
        if a + size as usize <= VRAM {
            put(&mut self.vram, a, size, v);
            self.dirty = true;
            return false;
        }
        self.register(a.wrapping_sub(VRAM), v);
        true
    }
    fn register(&mut self, r: usize, v: u32) {
        self.dirty |= r >= 20 || r == 4;
        let [i, color @ ..] = v.to_be_bytes();
        match r {
            4 => {
                (self.width, self.height) = SIZES[(v as usize >> 8).min(SIZES.len() - 1)];
                self.depth = 1 << (v & 7).min(5);
            }
            8 => self.enabled = v != 0,
            12 => self.pending = false,
            16 => self.index = v as usize & 255,
            20 => self.colors[i as usize] = color,
            24 => self.gamma[i as usize] = color,
            28 => self.grays = v != 0,
            32 => self.fill(),
            _ => {}
        }
    }
    /// Black and white pixels by turns.
    fn fill(&mut self) {
        let row = self.row();
        // Each depth's black pixel followed by a white one.
        let pair: &[u8] = match self.depth {
            1 => &[0xaa],
            2 => &[0xcc],
            4 => &[0xf0],
            8 => &[0xff, 0],
            16 => &[0, 0, 0x7f, 0xff],
            _ => &[0, 0, 0, 0, 0, 0xff, 0xff, 0xff],
        };
        for (y, line) in self.vram.chunks_exact_mut(row).take(self.height).enumerate() {
            // Shallow pixels share a byte: turn the bits instead.
            let turn = if y % 2 == 1 { self.depth.min(8) % 8 } else { 0 } as u32;
            let skip = if y % 2 == 1 && self.depth >= 8 { pair.len() / 2 } else { 0 };
            for (p, v) in line.iter_mut().zip(pair.iter().cycle().skip(skip)) {
                *p = v.rotate_right(turn);
            }
        }
    }
}

state!(Card { slot, clock_hz, width, height, depth, colors, gamma, index, grays, palette, enabled, pending, dirty, frames, due; part vram; skip window, rom });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declaration_rom() {
        let c = Card::new(14, 25_000_000);
        // The format block ends the slot.
        assert_eq!(c.read(0xfeff_fffa, 4), 0x5a93_2bc7);
        assert_eq!(c.read(0xfeff_ffff, 1), 0x0f);
        // The driver's list of sizes is the same as ours.
        let list: Vec<u8> = SIZES[..2].iter().flat_map(|s| [s.0 as u8, s.1 as u8]).collect();
        assert_eq!(list.len(), 4);
        let find = |from: usize| {
            (0..SIZES.len()).all(|i| {
                let e = &ROM[from + 8 * i..];
                (u16::from_be_bytes([e[0], e[1]]) as usize, u16::from_be_bytes([e[2], e[3]]) as usize) == SIZES[i]
            })
        };
        assert_eq!((0..ROM.len() - 120).step_by(2).filter(|&i| find(i)).count(), 1);
    }
    #[test]
    fn in_a_macintosh_ii() {
        let mut c = Card::with_window(9, 15_667_200);
        // The format block, for 32-bit and for 24-bit addresses.
        assert_eq!((c.read(0xf9ff_fffa, 4), c.read(0xf90f_fffa, 4)), (0x5a93_2bc7, 0x5a93_2bc7));
        // The last pixels of the largest screen that reaches that far.
        let last = 1920 * 1080 / 2 - 4;
        c.write(0xf900_0000 + last, 4, 0x0123_4567);
        assert_eq!((c.read(0xf900_0000 + last, 4), c.read(0xf990_0000 + last, 4)), (0x0123_4567, 0x0123_4567));
        // And behind the ROM, there is still memory.
        c.write(0xf99f_fffc, 4, 5);
        assert_eq!(c.read(0xf99f_fffc, 4), 5);
    }
    #[test]
    fn registers() {
        let mut c = Card::new(14, 60_000);
        assert!(!c.write(0xfeef_fffc, 4, 0x0102_0304));
        assert_eq!(c.read(0xfeef_fffe, 1), 3);
        assert!(c.write(0xfef0_0004, 4, 12 << 8 | 3));
        let p = c.picture();
        assert_eq!((p.width, p.height, p.depth, p.row_bytes), (1920, 1080, 8, 1920));
        c.write(0xfef0_0014, 4, 0x0512_3456);
        c.write(0xfef0_0010, 4, 5);
        assert_eq!(c.read(0xfef0_0014, 4), 0x12_3456);
        assert!(c.slot_bit() == 0);
        c.event();
        c.write(0xfef0_0008, 4, 1);
        assert_eq!((c.slot_bit(), c.due), (0x20, 2000));
        c.write(0xfef0_000c, 4, 0);
        assert!(c.slot_bit() == 0);
        // Gray: neighbours differ, to the side and below.
        for d in 0..6 {
            c.write(0xfef0_0004, 4, d);
            for (i, v) in [(0, 0xff_ffff), (255, 0u32), (1, 0), (3, 0), (15, 0)] {
                c.write(0xfef0_0014, 4, i << 24 | v);
            }
            c.write(0xfef0_0020, 4, 0);
            c.event();
            let p = c.picture();
            assert_ne!(p.rgb(0, 0), p.rgb(1, 0), "depth {d}");
            assert_ne!(p.rgb(0, 0), p.rgb(0, 1), "depth {d}");
            assert_eq!(p.rgb(0, 0), p.rgb(1, 1), "depth {d}");
        }
    }
}
