//! AWACS, the sound chip of the first Power Macs, and the part of AMIC that
//! brings it samples: two buffers in memory that are played in turn, and two
//! more that are filled from the sound input.

use crate::io;
use crate::sound_in::SoundIn;
use fridge_cpu::state;

/// Where the buffers are from the base of AMIC's memory.
const BUFFERS: [u32; 2] = [0x1_0000, 0x1_2000];
const INPUT_BUFFERS: [u32; 2] = [0xc000, 0xe000];
/// Revision 2, made by Crystal.
const STATUS: u32 = 0x2100;
const RATES: [u32; 4] = [22_050, 29_400, 44_100, 44_100];
/// Length of a sample from the Mac; `RATES` is that of one for the host.
const PART: u32 = (io::HZ / io::SAMPLE) as u32;

/// Steps of 1.5 dB down, times 65536.
const GAIN: [i32; 16] =
    [65536, 55142, 46396, 39037, 32846, 27636, 23253, 19565, 16462, 13851, 11654, 9806, 8250, 6942, 5841, 4915];

#[derive(Default)]
pub struct Awacs {
    /// What the codec was told. Registers 2 and 4 are the volumes of the
    /// headphones and the speaker, 1 can mute them.
    codec: [u16; 8],
    command: [u8; 3],
    /// Size of a buffer in samples.
    size: u16,
    control: u8,
    input: u8,
    input_dma: u8,
    dma: u8,
    playing: bool,
    buffer: usize,
    at: u32,
    now: [i16; 2],
    left: u32,

    /// What is plugged into the sound input.
    pub plug: SoundIn,
    input_buffer: usize,
    input_at: u32,
    input_left: u32,
}

impl Awacs {
    /// What is plugged in stays.
    pub fn reset(&mut self) {
        *self = Self { plug: std::mem::take(&mut self.plug), ..Self::default() };
    }
    /// Bit 0: a buffer of the input is full. Bit 1: one was played.
    pub fn irq(&self) -> u8 {
        let wants = |r: u8| (r >> 4 & r & 0xe != 0) as u8;
        wants(self.input_dma) | wants(self.dma) << 1
    }
    pub fn read(&self, reg: u32) -> u8 {
        let phase = self.at << 8 >> 2;
        match reg {
            0..=2 => self.command[reg as usize],
            4..=6 => (STATUS >> (8 * (reg - 4))) as u8,
            8 => (self.size >> 8) as u8,
            9 => self.size as u8,
            0xc..=0xe => (phase >> (8 * (0xe - reg))) as u8,
            0x10 => self.control,
            0x11 => self.input,
            0x14 => self.input_dma,
            0x18 => self.dma,
            _ => 0,
        }
    }
    pub fn write(&mut self, reg: u32, v: u8) {
        match reg {
            0..=2 => {
                self.command[reg as usize] = v;
                let [a, b, c] = self.command;
                if a & 0xc0 == 0xc0 {
                    let r = (a as usize & 0x3f) << 4 | b as usize >> 4;
                    self.codec[r & 7] = (b as u16 & 15) << 8 | c as u16;
                }
            }
            8 => self.size = self.size & 0xff | (v as u16) << 8,
            9 => self.size = self.size & 0xff00 | v as u16,
            0x10 => {
                if v & !self.control & 1 != 0 {
                    (self.playing, self.buffer, self.at, self.left) = (true, 0, 0, 0);
                }
                self.control = v;
            }
            0x11 => {
                if v & !self.input & 0x80 != 0 {
                    (self.input_buffer, self.input_at, self.input_left) = (0, 0, 0);
                }
                self.input = v;
            }
            0x14 => self.input_dma = self.input_dma & 0xf0 & !v | v & 0xf,
            0x18 => self.dma = self.dma & 0xf1 & !(v & 0xf0) | v & 0xe,
            _ => {}
        }
    }
    fn gain(&self, channel: usize) -> i32 {
        let steps = |r: usize| GAIN[(self.codec[r] >> (6 * (1 - channel)) & 15) as usize];
        match self.codec[1] {
            m if m & 0x80 == 0 => steps(4),
            m if m & 0x200 == 0 => steps(2),
            _ => 0,
        }
    }
    /// What the host hears for the next 1/22255 second. `word` is memory from
    /// the base.
    pub fn sample(&mut self, word: impl Fn(u32) -> i16) -> i16 {
        if !self.playing {
            return 0;
        }
        let whole = RATES[(self.control >> 1 & 3) as usize];
        let mut need = whole;
        let mut sum = [0i64; 2];
        while need > 0 {
            if self.left == 0 {
                self.fetch(&word);
            }
            let n = need.min(self.left);
            (0..2).for_each(|c| sum[c] += self.now[c] as i64 * n as i64);
            (need, self.left) = (need - n, self.left - n);
        }
        let v: i64 = (0..2).map(|c| sum[c] / whole as i64 * self.gain(c) as i64 >> 17).sum();
        v as i16
    }
    /// The sound input, for as long as `sample` plays.
    pub fn record(&mut self, mut put: impl FnMut(u32, i16)) {
        if self.input & 0x80 == 0 || self.size == 0 {
            return;
        }
        let rate = RATES[(self.control >> 1 & 3) as usize];
        self.input_left += rate;
        while self.input_left >= PART {
            self.input_left -= PART;
            // A CD player would be the other source.
            let heard = self.codec[0] & 0xc00 != 0;
            let v = self.plug.next(rate);
            let at = INPUT_BUFFERS[self.input_buffer] + self.input_at * 4;
            (0..2).for_each(|c| put(at + 2 * c, if heard { v } else { 0 }));
            self.input_at += 1;
            if self.input_at >= self.size as u32 {
                self.input_dma |= [0x40, 0x80][self.input_buffer];
                self.input_at = 0;
                self.input_buffer ^= 1;
            }
        }
    }
    fn fetch(&mut self, word: &impl Fn(u32) -> i16) {
        self.left = PART;
        if self.at >= self.size as u32 {
            self.dma |= [0x40, 0x80][self.buffer];
            self.at = 0;
            if self.buffer == 1 && self.control & 1 == 0 {
                self.playing = false;
            }
            self.buffer ^= 1;
        }
        self.now = [0; 2];
        if self.playing && self.size != 0 {
            let at = BUFFERS[self.buffer] + self.at * 4;
            self.now = [word(at), word(at + 2)];
            self.at += 1;
        }
    }
}

state!(Awacs { codec, command, size, control, input, input_dma, dma, playing, buffer, at, now, left, plug, input_buffer, input_at, input_left });
