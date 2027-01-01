//! What every emulated Mac offers to the program around it.

use crate::ethernet::Cable;
use crate::iwm::Drive;
use crate::rtc::Rtc;
use crate::screen::Monitor;
use crate::scsi::Scsi;
use crate::sound_in::SoundIn;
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

/// Its `State` has all it remembers but the ROM and the contents of hard disks and CDs.
pub trait Machine: Send + fridge_cpu::state::State {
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
    /// With or without a floating-point unit, before the start. False if this
    /// Mac was never sold like that.
    fn set_fpu(&mut self, _present: bool) -> bool {
        false
    }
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
        if !self.has_mac_os() {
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
    /// Type text in Mac OS Roman, by putting key presses in the event queue of
    /// Mac OS, so that no keyboard layout matters. Returns how many characters
    /// it took: none while it has not dealt with the last ones.
    fn type_text(&mut self, text: &[u8]) -> usize {
        if !self.undisturbed() || !self.has_mac_os() {
            return 0;
        }
        let low = self.ram_at(0x100)[..0x74].to_vec();
        let long = |a: usize| u32::from_be_bytes(low[a - 0x100..][..4].try_into().unwrap());
        let (buffer, count) = (long(0x146), (long(0x152) & 0xffff) as usize + 1);
        let listens = low[0x45] & 8 != 0; // SysEvtMask, key presses
        if long(0x14c) != 0 || !listens || !(16..=256).contains(&count) {
            return 0;
        }
        let place = self.ram_at(0x830)[..4].to_vec();
        // Elements of 22 bytes: link, queue type, and an event, which is free
        // if its kind is -1. The Mac needs some for itself.
        let Some(events) = self.ram_at_mut(buffer).get_mut(..count * 22) else { return 0 };
        let mut last = None;
        let mut first = 0;
        let mut taken = 0;
        for i in 0..count {
            if taken == text.len().min(8) {
                break;
            }
            let e = &mut events[i * 22..][..22];
            if e[6..8] != [0xff; 2] {
                continue;
            }
            let c = text[taken];
            let key = match c {
                8 => 0x33,
                9 => 0x30,
                13 => 0x24,
                b' ' => 0x31,
                _ => 0,
            };
            e[..6].copy_from_slice(&[0, 0, 0, 0, 0, 4]);
            e[6..12].copy_from_slice(&[0, 3, 0, 0, key, c]);
            e[12..16].copy_from_slice(&low[0x6a..0x6e]); // Ticks
            e[16..20].copy_from_slice(&place);
            e[20..].copy_from_slice(&[0, 0x80]); // the mouse button is up
            let at = buffer + i as u32 * 22;
            match last.replace(i) {
                Some(l) => events[l * 22..][..4].copy_from_slice(&at.to_be_bytes()),
                None => first = at,
            }
            taken += 1;
        }
        if let Some(l) = last {
            let queue = &mut self.ram_at_mut(0x14c)[..8];
            queue[..4].copy_from_slice(&first.to_be_bytes());
            queue[4..].copy_from_slice(&(buffer + l as u32 * 22).to_be_bytes());
        }
        taken
    }
    /// The clipboard of Mac OS: a number that changes when something is copied,
    /// and the text on it, if any, in Mac OS Roman. None if it can't be seen now.
    fn clipboard(&mut self) -> Option<(u16, Option<Vec<u8>>)> {
        if !self.undisturbed() || !self.has_mac_os() {
            return None;
        }
        let info = self.read_ram(0x960, 12)?;
        let word = |i: usize| u16::from_be_bytes([info[i], info[i + 1]]);
        let (count, state) = (word(8), word(10));
        let size = u32::from_be_bytes(info[..4].try_into().unwrap()) as usize;
        let handle = u32::from_be_bytes(info[4..8].try_into().unwrap());
        // The state is negative before there is one, and 0 while it is on disk.
        match state {
            0x8000.. => None,
            1.. if (8..=0x10_0000).contains(&size) => Some((count, self.clipboard_text(handle, size))),
            _ => Some((count, None)),
        }
    }
    fn clipboard_text(&mut self, handle: u32, size: usize) -> Option<Vec<u8>> {
        let long = |b: &[u8]| u32::from_be_bytes(b[..4].try_into().unwrap());
        // Old Macs keep flags in the three top bits of a master pointer.
        let master = long(&self.read_ram(handle, 4)?) & 0x1fff_ffff;
        let all = self.read_ram(master, size)?;
        // Each entry has a type, a length and its data, up to an even address.
        let mut rest = &all[..];
        while rest.len() >= 8 {
            let n = long(&rest[4..]) as usize;
            let data = rest[8..].get(..n)?;
            if rest[..4] == *b"TEXT" {
                return Some(data.to_vec());
            }
            rest = rest[8..].get(n + n % 2..).unwrap_or(&[]);
        }
        None
    }
    /// Copy memory as Mac OS sees it, which need not be in one piece.
    fn read_ram(&mut self, addr: u32, len: usize) -> Option<Vec<u8>> {
        let zero = self.ram_at(0).as_ptr();
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let a = addr.checked_add(out.len() as u32)?;
            let n = (len - out.len()).min(0x100 - a as usize % 0x100);
            let m = self.ram_at(a);
            if m.as_ptr() == zero {
                return None; // not in memory
            }
            out.extend_from_slice(m.get(..n)?);
        }
        Some(out)
    }
    /// ROMBase is there once the ROM has tested the memory and set it up.
    fn has_mac_os(&mut self) -> bool {
        matches!(self.ram_at(0x2ae)[..4], [0, 0x40, 0, 0] | [0x40, _, 0, 0])
    }
    /// Set the clock while the Mac runs: seconds since 1904 in local time. Mac OS
    /// reads the chip only when it starts, and counts by itself after that.
    fn set_clock(&mut self, seconds: u32) {
        self.rtc().seconds = seconds;
        if self.has_mac_os() {
            self.ram_at_mut(0x20c)[..4].copy_from_slice(&seconds.to_be_bytes());
        }
    }
    /// No interrupt is being handled, and nothing keeps them off.
    fn undisturbed(&self) -> bool;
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

    /// Its sound input, if this one has one.
    fn sound_in(&mut self) -> Option<&mut SoundIn> {
        None
    }

    fn drives(&mut self) -> &mut [Drive; 2];
    fn scsi(&mut self) -> &mut Scsi;
    fn rtc(&mut self) -> &mut Rtc;

    // For debugging.
    fn ram(&self) -> &[u8];
    /// Memory from an address that the running program would use.
    fn ram_at(&mut self, addr: u32) -> &[u8] {
        let ram = self.ram();
        &ram[(addr as usize).min(ram.len())..]
    }
    /// The same, to change it.
    fn ram_at_mut(&mut self, addr: u32) -> &mut [u8];
    fn pc(&self) -> u32;
    /// The instruction word at the program counter, if it can be read without
    /// side effects.
    fn opcode(&mut self) -> Option<u16>;
    fn describe(&self) -> String;
}
