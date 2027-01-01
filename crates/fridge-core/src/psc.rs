//! PSC, the Peripheral Subsystem Controller of the 840AV: interrupts of the
//! levels 3 to 6, memory transfers for the other chips, and the sound engine.
//!
//! In most of its registers the top bit of a write says if the other bits that
//! are 1 get set or cleared.

use crate::sound_in::SoundIn;
use fridge_cpu::state;

/// Sources on level 3.
const ETHERNET: u8 = 1;
/// Sources on level 5, both from the signal processor.
const MESSAGE: u8 = 1;
const LATE: u8 = 2;
/// Sources on level 4.
const SCC_A: u8 = 2;
const SCC_B: u8 = 4;
const TRANSFER: u8 = 8;

// Channel control.
const PAUSE: u16 = 0x400;
const RESET: u16 = 0x800;
const INTERRUPT: u16 = 0x1000;
const FROZEN: u16 = 0x4000;
const SET: u16 = 0x8000;

// Command and status of a register set.
const FLAG: u16 = 0x100;
/// From the device to memory.
const TO_MEMORY: u16 = 0x200;
const COMPLETE: u16 = 0x400;
const ARMED: u16 = 0x800;
const SET_INTERRUPT: u16 = 0x1000;

pub const SCSI: usize = 0;
pub const ETHERNET_IN: usize = 1;
pub const ETHERNET_OUT: usize = 2;
pub const FLOPPY: usize = 3;

/// A received packet has a buffer of this size.
pub const PACKET_BUFFER: u32 = 2048;

/// Interrupt lines of the SCC's channels A and B, and of the Ethernet chip.
pub type Lines = [bool; 3];

#[derive(Clone, Copy, Default)]
struct Set {
    addr: u32,
    count: u32,
    status: u16,
}

#[derive(Clone, Copy, Default)]
struct Channel {
    control: u16,
    /// The set in use.
    active: usize,
    sets: [Set; 2],
}
impl Channel {
    fn flagged(&self) -> bool {
        self.sets.iter().any(|s| s.status & FLAG != 0)
    }
    fn read(&self) -> u16 {
        let frozen = if self.control & PAUSE != 0 { FROZEN } else { 0 };
        self.active as u16 | (self.flagged() as u16) << 8 | self.control | frozen
    }
    fn write(&mut self, v: u16) {
        change(&mut self.control, v, PAUSE | INTERRUPT);
        if v & (SET | RESET) == SET | RESET {
            self.sets.iter_mut().for_each(|s| s.status &= !ARMED);
            self.control |= PAUSE;
        }
    }
}
fn change(old: &mut u16, v: u16, mask: u16) {
    if v & SET != 0 {
        *old |= v & mask;
    } else {
        *old &= !(v & mask);
    }
}

/// The sound engine plays the two halves of a buffer in turn, over and over, and
/// fills another one the same way. The addresses are those of input and output.
#[derive(Default)]
struct Sound {
    control: u16,
    codec: u32,
    base: [u32; 2],
    size: u16,
    /// The addresses in use for this pass.
    playing: [u32; 2],
    offset: u32,
    /// When it was started, and how many samples ago.
    since: u64,
    count: u64,
    /// The last two samples.
    out: [i32; 2],
    at: u64,
}

pub struct Psc {
    clock_hz: u64,
    enabled: [u8; 4],
    channels: [Channel; 7],
    sound: Sound,
    pub microphone: SoundIn,
    /// A sound frame is over: interrupt for the second VIA.
    pub sound_frame: bool,
    /// The signal processor: reset, permission for the next bit to reset it,
    /// and that two frames went by without an answer.
    dsp: u8,
    message: bool,
    /// Frames in a row that it did not answer.
    missed: u32,
    /// A frame begins for the signal processor.
    pub tick: bool,
    pub due: u64,
}

impl Psc {
    pub fn new(clock_hz: u64) -> Self {
        Self {
            clock_hz,
            enabled: [0; 4],
            channels: Default::default(),
            sound: Sound::default(),
            microphone: SoundIn::default(),
            sound_frame: false,
            dsp: 3,
            message: false,
            missed: 0,
            tick: false,
            due: u64::MAX,
        }
    }

    // ---- interrupts -------------------------------------------------------------------

    fn transfers(&self) -> u8 {
        let wanted = FLAG | SET_INTERRUPT;
        let done = |c: &Channel| c.control & INTERRUPT != 0 && c.sets.iter().any(|s| s.status & wanted == wanted);
        self.channels.iter().enumerate().fold(0, |v, (i, c)| v | (done(c) as u8) << (7 - i))
    }
    /// Requests of a level from 3 to 6.
    fn requests(&self, level: usize, lines: Lines) -> u8 {
        let serial = lines[0] as u8 * SCC_A | lines[1] as u8 * SCC_B;
        let r = match level {
            3 => lines[2] as u8 * ETHERNET,
            4 => serial | (self.transfers() != 0) as u8 * TRANSFER,
            5 => self.message as u8 * MESSAGE | (self.dsp & 4 != 0) as u8 * LATE,
            6 => serial,
            _ => 0,
        };
        r | (r != 0) as u8 * 0x80
    }
    /// The highest level with a request, or 0.
    pub fn level(&self, lines: Lines) -> u8 {
        (3..7).rev().find(|&l| self.requests(l, lines) & self.enabled[l - 3] & 0x7f != 0).unwrap_or(0) as u8
    }

    // ---- signal processor ---------------------------------------------------------------

    pub fn dsp_stopped(&self) -> bool {
        self.dsp & 1 != 0
    }
    /// It changed its output pin.
    pub fn message(&mut self) {
        self.message = true;
    }
    /// It got the next frame; did it answer the last one?
    pub fn frame_answered(&mut self, yes: bool) {
        self.missed = if yes { 0 } else { self.missed + 1 };
        if self.missed == 2 {
            self.dsp |= 4;
        }
    }

    // ---- registers --------------------------------------------------------------------

    pub fn read(&self, a: u32, size: u32, lines: Lines) -> u32 {
        (0..size).fold(0, |v, i| v << 8 | self.byte(a + i, lines) as u32)
    }
    fn byte(&self, a: u32, lines: Lines) -> u8 {
        let a = a as usize & 0xfff | a as usize & 0x1000;
        let of_long = |v: u32| (v >> (8 * (3 - (a & 3)))) as u8;
        let of_word = |v: u16| if a & 3 < 2 { (v >> (8 * (1 - (a & 1)))) as u8 } else { 0 };
        match a {
            0x130..=0x167 if a & 11 == 0 => self.requests(a >> 4 & 15, lines),
            0x134..=0x167 if a & 11 == 0 => 0,
            0x130..=0x167 if a & 15 == 4 => self.enabled[(a >> 4 & 15) - 3],
            0x200..=0x203 => of_word(self.sound.control),
            0x208..=0x20b => of_long(CODEC_VALID | if self.microphone.connected { MICROPHONE } else { 0 }),
            0x204..=0x207 => of_long(self.sound.codec),
            0x20c..=0x20f => of_long(self.sound.offset << 6),
            0x210..=0x217 => of_long(self.sound.base[a >> 2 & 1]),
            0x218..=0x21b => of_word(self.sound.size),
            0x21c => self.dsp,
            0x804 => self.transfers(),
            0xc00..=0xc6f if a & 12 == 0 => of_word(self.channels[a >> 4 & 7].read()),
            0x1000..=0x10df => {
                let s = &self.channels[a >> 5 & 7].sets[a >> 4 & 1];
                match a >> 2 & 3 {
                    0 => of_long(s.addr),
                    1 => of_long(s.count),
                    2 => of_word(s.status),
                    _ => 0,
                }
            }
            _ => 0,
        }
    }
    pub fn write(&mut self, a: u32, size: u32, v: u32, now: u64) {
        let a = a as usize & 0x1fff;
        // Where the bytes land in a long word.
        let shift = 8 * (4 - (a & 3) as u32).saturating_sub(size);
        let mask = (u32::MAX >> (32 - 8 * size)) << shift;
        let v = v << shift;
        let merge = |old: &mut u32| *old = *old & !mask | v & mask;
        let high = (v >> 16) as u16;
        let first = (v >> 24) as u8;
        match a {
            0x134..=0x167 if a & 15 == 4 => {
                let e = &mut self.enabled[(a >> 4 & 15) - 3];
                *e = if first & 0x80 != 0 { *e | first & 0x7f } else { *e & !first };
            }
            0x150 => self.message &= first & 1 == 0,
            0x200..=0x201 => {
                let s = &mut self.sound;
                let was = std::mem::replace(&mut s.control, high);
                if (was ^ high) & 0x780 != 0 || was & 0x1c0 == 0 {
                    // It goes on at the same place in the buffer: the signal
                    // processor counts the halves even when it was stopped.
                    (s.since, s.count, s.at, s.out) = (now, 0, now, [0; 2]);
                    s.playing = s.base;
                }
                self.schedule();
            }
            0x204..=0x207 => merge(&mut self.sound.codec),
            0x210..=0x217 => merge(&mut self.sound.base[a >> 2 & 1]),
            0x218..=0x219 => self.sound.size = high,
            0x21c => self.dsp = if first & 0x80 != 0 { self.dsp | first & 7 } else { self.dsp & !(first & 7) },
            0xc00..=0xc6f if a & 12 == 0 => self.channels[a >> 4 & 7].write(high),
            0x1000..=0x10df => {
                let s = &mut self.channels[a >> 5 & 7].sets[a >> 4 & 1];
                match a >> 2 & 3 {
                    0 => merge(&mut s.addr),
                    1 => {
                        merge(&mut s.count);
                        s.count &= 0x1_ffff;
                    }
                    2 => {
                        change(&mut s.status, high, 0x1f00);
                        if high & (SET | ARMED) == SET | ARMED {
                            s.status &= !COMPLETE;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    // ---- transfers --------------------------------------------------------------------

    /// If a channel can move bytes now: is it to memory, where, and how many?
    pub fn ready(&self, channel: usize) -> Option<(bool, u32, u32)> {
        let c = &self.channels[channel];
        let s = &c.sets[c.active];
        (c.control & PAUSE == 0 && s.status & ARMED != 0 && s.count != 0).then_some((
            s.status & TO_MEMORY != 0,
            s.addr,
            s.count,
        ))
    }
    /// So many bytes were moved.
    pub fn moved(&mut self, channel: usize, bytes: u32) {
        let c = &mut self.channels[channel];
        let s = &mut c.sets[c.active];
        s.addr = s.addr.wrapping_add(bytes);
        s.count -= bytes;
        if s.count == 0 {
            s.status = s.status & !ARMED | COMPLETE | FLAG;
            c.active ^= 1;
        }
    }

    /// The next buffer for received packets is full. They follow each other in
    /// memory, and the count is that of the buffers.
    pub fn received(&mut self) {
        let c = &mut self.channels[ETHERNET_IN];
        let s = &mut c.sets[c.active];
        s.addr = s.addr.wrapping_add(PACKET_BUFFER);
        s.status |= FLAG;
        s.count -= 1;
        if s.count == 0 {
            s.status = s.status & !ARMED | COMPLETE;
            c.active ^= 1;
        }
    }

    // ---- sound ------------------------------------------------------------------------

    fn rate(&self) -> u64 {
        [24_000, 32_000, 48_000, 16_000][(self.sound.control >> 9 & 3) as usize]
    }
    fn schedule(&mut self) {
        let s = &self.sound;
        // Input, output or the interrupt.
        self.due = if s.control & 0x1c0 == 0 || s.size == 0 {
            u64::MAX
        } else {
            s.since + (s.count + 1) * self.clock_hz / self.rate()
        };
    }
    /// One sample is due. `memory` reads left and right from an address, or
    /// writes them there.
    pub fn event(&mut self, mut memory: impl FnMut(u32, Option<u32>) -> u32) {
        let rate = self.rate() as u32;
        let s = &mut self.sound;
        if s.control & 0x80 != 0 {
            let v = self.microphone.next(rate) as i32;
            let side = |up: u32| (v as i64 * AMPLIFIED[(up & 15) as usize] >> 16).clamp(-0x8000, 0x7fff) as u16 as u32;
            // A converter is never quite silent, and Apple's speech recognition
            // is said to divide by the level.
            let noise = (s.count as u32).wrapping_mul(0x9e37_79b9) >> 15 & 0x1_0001;
            let word = (side(s.codec >> 16) << 16 | side(s.codec >> 12)) ^ noise;
            memory(s.playing[0].wrapping_add(4 * s.offset), Some(word));
        }
        let mut v = 0;
        if s.control & 0x100 != 0 {
            let word = memory(s.playing[1].wrapping_add(4 * s.offset), None);
            if s.codec & 0x40_0000 == 0 {
                let side = |half: u32, down: u32| (half as u16 as i16 as i32 * GAIN[(down & 15) as usize]) >> 16;
                v = (side(word >> 16, s.codec >> 8) + side(word, s.codec >> 4)) / 2;
            }
        }
        s.out = [s.out[1], v];
        s.at = self.due;
        s.count += 1;
        // Without data to move, only the frames go on.
        let moving = s.control & 0x180 != 0;
        s.offset += moving as u32;
        if (if moving { s.offset as u64 } else { s.count }).is_multiple_of(s.size as u64) {
            self.sound_frame |= s.control & 0x40 != 0;
            self.tick = s.control & 0x40 != 0;
        }
        if s.offset >= 2 * s.size as u32 {
            s.offset = 0;
            s.playing = s.base;
        }
        self.schedule();
    }
    /// The sound at some moment, between the last two samples.
    pub fn sample(&self, now: u64) -> i16 {
        let s = &self.sound;
        if self.due == u64::MAX {
            return 0;
        }
        let (part, whole) = ((now.saturating_sub(s.at)) as i64, (self.clock_hz / self.rate()) as i64);
        (s.out[0] as i64 + (s.out[1] - s.out[0]) as i64 * part.min(whole) / whole) as i16
    }
}

/// Status of the codec: its input works.
const CODEC_VALID: u32 = 0x40_0000;
/// The pins that tell of a microphone.
const MICROPHONE: u32 = 5;

/// Steps of 1.5 dB up, times 65536, for a microphone that needs the 7.5 dB that
/// Mac OS sets to be as loud as the host's.
const AMPLIFIED: [i64; 16] = [
    27636, 32846, 39037, 46396, 55142, 65536, 77890, 92572, 110022, 130761, 155410, 184705, 219523, 260904, 310085,
    368536,
];

/// Steps of 1.5 dB down, times 65536.
const GAIN: [i32; 16] =
    [65536, 55142, 46396, 39037, 32846, 27636, 23253, 19565, 16462, 13851, 11654, 9806, 8250, 6942, 5841, 4915];

state!(Set { addr, count, status });
state!(Channel { control, active, sets });
state!(Sound { control, codec, base, size, playing, offset, since, count, out, at });
state!(Psc { clock_hz, enabled, channels, sound, microphone, sound_frame, dsp, message, missed, tick, due });
