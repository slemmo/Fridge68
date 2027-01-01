//! Enhanced Apple Sound Chip of the Quadras: two FIFOs with their own sample
//! rates, played at 44.1 kHz. There are no wavetable voices, and interrupts
//! follow the fill of the FIFOs instead of being held.

use fridge_cpu::state;
use std::collections::VecDeque;

const HALF: usize = 512;
const FULL: usize = 1024;
const HZ: u32 = 44_100;

#[derive(Clone, Debug, Default)]
struct Channel {
    data: VecDeque<u8>,
    /// Write and read pointers, sample step, left and right scale, control,
    /// interrupt mask; then coefficients for compressed CD sound.
    regs: [u8; 32],
    level: i32,
    before: i32,
    phase: u32,
}

impl Channel {
    fn step(&self) -> u32 {
        if self.regs[8] & 0x80 != 0 {
            (self.regs[4] as u32) << 8 | self.regs[5] as u32
        } else {
            0x1_0000
        }
    }
    fn sample(&mut self) -> i32 {
        self.phase += self.step();
        while self.phase >= 0x1_0000 {
            let Some(v) = self.data.pop_front() else {
                self.phase = 0xffff;
                self.before = self.level;
                break;
            };
            self.before = std::mem::replace(&mut self.level, (v as i32 - 128) << 8);
            self.phase -= 0x1_0000;
        }
        self.before + (((self.level - self.before) as i64 * self.phase as i64) >> 16) as i32
    }
}

#[derive(Clone, Debug)]
pub struct Easc {
    version: u8,
    channels: [Channel; 2],
    running: bool,
    /// The plain registers from $802 on.
    regs: [u8; 32],
    clock: u32,
}

impl Easc {
    pub fn new(version: u8) -> Self {
        let mut c = Channel::default();
        (c.regs[6], c.regs[7]) = (0x80, 0x80);
        Self { version, channels: [c.clone(), c], running: false, regs: [0; 32], clock: 0 }
    }
    pub fn reset(&mut self) {
        *self = Self::new(self.version);
    }
    pub fn irq(&self) -> bool {
        self.running && self.channels.iter().any(|c| c.regs[9] & 1 == 0 && c.data.len() < HALF)
    }

    pub fn read(&mut self, addr: u32) -> u8 {
        let a = addr as usize & 0xfff;
        match a {
            0x800 => self.version,
            0x801 => self.running as u8,
            0x804 => self.channels.iter().rev().fold(0, |s, c| {
                let n = c.data.len();
                s << 2 | ((n == 0 || n == FULL) as u8) << 1 | (n < HALF) as u8
            }),
            0x807 => 3,
            0x800..=0x81f => self.regs[a & 31],
            0xf00..=0xf3f => self.channels[a >> 5 & 1].regs[a & 31],
            _ => 0,
        }
    }
    pub fn write(&mut self, addr: u32, v: u8) {
        let a = addr as usize & 0xfff;
        match a {
            0..=0x7ff => {
                let f = &mut self.channels[a >> 10].data;
                if f.len() < FULL {
                    f.push_back(v);
                }
            }
            0x801 => {
                self.running = v & 3 != 0;
                if !self.running {
                    self.clear();
                }
            }
            0x803 => {
                if v & 0x80 != 0 {
                    self.clear();
                }
                self.regs[3] = v;
            }
            0x806 => self.regs[6] = v & 0xe0,
            0x802..=0x81f => self.regs[a & 31] = v,
            0xf00..=0xf3f => self.channels[a >> 5 & 1].regs[a & 31] = v,
            _ => {}
        }
    }
    /// Without the last sample, or it would come back as a loud click when the
    /// next sound starts.
    fn clear(&mut self) {
        for c in &mut self.channels {
            c.data.clear();
            (c.level, c.before) = (0, 0);
        }
    }

    /// The next sample for a listener at `rate`, as the built-in speaker plays it.
    pub fn sample(&mut self, rate: u32) -> i16 {
        if !self.running {
            return 0;
        }
        self.clock += HZ;
        let (mut sum, mut n) = (0, 0);
        while self.clock >= rate {
            self.clock -= rate;
            for c in &mut self.channels {
                let v = c.sample();
                sum += v * (c.regs[6] as i32 + c.regs[7] as i32) / 256;
            }
            n += 1;
        }
        let volume = (self.regs[6] >> 5) as i32;
        (sum / n.max(1) * volume / 7).clamp(-32768, 32767) as i16
    }
}

state!(Channel { data, regs, level, before, phase });
state!(Easc { version, channels, running, regs, clock });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_click_from_the_last_sound() {
        let mut e = Easc::new(0xb0);
        e.write(0x801, 1);
        e.write(0x806, 0xe0);
        e.write(0, 0);
        assert!((0..10).map(|_| e.sample(22_255)).last().unwrap() < -1000);
        e.write(0x801, 0);
        e.write(0x801, 1);
        assert_eq!(e.sample(22_255), 0);
    }

    #[test]
    fn plays_at_its_own_rate() {
        let mut a = Easc::new(0xb0);
        a.write(0x801, 1);
        a.write(0x806, 0xe0);
        assert!(a.irq());
        for ch in [0, 0x20] {
            a.write(0xf04 + ch, 0x80); // half of 44.1 kHz
            a.write(0xf08 + ch, 0x80);
        }
        (0..1024).for_each(|_| a.write(0, 0xff));
        a.write(0xf29, 1);
        assert_eq!((a.read(0x804), a.irq()), (0b1110, false));
        (0..520).for_each(|_| _ = a.sample(22_050));
        assert_eq!((a.read(0x804), a.irq()), (0b1101, true));
        assert!(a.sample(22_050) > 0);
    }
}
