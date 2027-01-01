//! Apple Sound Chip: two FIFOs or four wavetable voices, 8 bits each.
use fridge_cpu::state;

const HALF: usize = 512;
const FULL: usize = 1024;

#[derive(Clone, Debug)]
struct Fifo {
    data: std::collections::VecDeque<u8>,
    level: u8,
}

#[derive(Clone, Debug)]
pub struct Asc {
    ram: Vec<u8>,
    fifo: [Fifo; 2],
    mode: u8,
    control: u8,
    fifo_control: u8,
    status: u8,
    volume: u8,
    rate: u8,
    /// Phase and increment of each voice, 9.15 fixed point.
    voices: [[u32; 2]; 4],
    /// Went from nothing pending to something pending.
    irq: bool,
}

impl Default for Asc {
    fn default() -> Self {
        let f = Fifo { data: Default::default(), level: 0x80 };
        Self {
            ram: vec![0; 0x800],
            fifo: [f.clone(), f],
            mode: 0,
            control: 0,
            fifo_control: 0,
            status: 0,
            volume: 0,
            rate: 0,
            voices: [[0; 2]; 4],
            irq: false,
        }
    }
}

impl Asc {
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    /// The interrupt line has been asserted since the last call.
    pub fn take_irq(&mut self) -> bool {
        std::mem::take(&mut self.irq)
    }
    fn flag(&mut self, bits: u8) {
        self.status |= bits;
        self.irq = true;
    }

    pub fn read(&mut self, addr: u32) -> u8 {
        let a = addr as usize & 0xfff;
        match a {
            0..=0x7ff => self.ram[a],
            0x801 => self.mode,
            0x802 => self.control,
            0x803 => self.fifo_control,
            0x804 => std::mem::take(&mut self.status),
            0x806 => self.volume,
            0x807 => self.rate,
            0x810..=0x82f => {
                let v = self.voices[(a - 0x810) >> 3][a >> 2 & 1];
                (v >> (8 * (3 - (a & 3)))) as u8
            }
            _ => 0, // version 0
        }
    }

    pub fn write(&mut self, addr: u32, v: u8) {
        let a = addr as usize & 0xfff;
        match a {
            0..=0x7ff if self.mode == 1 => {
                let side = a >> 10;
                let f = &mut self.fifo[side];
                if f.data.len() < FULL {
                    f.data.push_back(v);
                    if f.data.len() == FULL {
                        self.flag(2 << (2 * side));
                    }
                }
            }
            0..=0x7ff => self.ram[a] = v,
            0x801 => {
                self.mode = v & 3;
                for f in &mut self.fifo {
                    f.data.clear();
                    f.level = 0x80; // the last sample must not return with the next sound
                }
            }
            0x802 => self.control = v,
            0x803 => {
                if v & !self.fifo_control & 0x80 != 0 {
                    self.fifo.iter_mut().for_each(|f| f.data.clear());
                    self.status = 0;
                }
                self.fifo_control = v;
            }
            0x804 => {
                self.status = v;
                self.irq |= v != 0;
            }
            0x806 => self.volume = v & 0xe0,
            0x807 => self.rate = v & 3,
            0x810..=0x82f => {
                let sh = 8 * (3 - (a & 3));
                let w = &mut self.voices[(a - 0x810) >> 3][a >> 2 & 1];
                *w = (*w & !(0xff << sh) | (v as u32) << sh) & 0xff_ffff;
            }
            _ => {}
        }
    }

    /// The next sample, left and right mixed as the built-in speaker hears it.
    pub fn sample(&mut self) -> i16 {
        let mut level = [0i32; 2];
        match self.mode {
            1 => {
                for side in 0..2 {
                    let f = &mut self.fifo[side];
                    if let Some(v) = f.data.pop_front() {
                        f.level = v;
                        if f.data.len() == HALF - 1 {
                            self.flag(1 << (2 * side));
                        }
                    }
                    level[side] = (self.fifo[side].level as i32 - 128) * 2;
                }
                if self.control & 2 == 0 {
                    level[1] = level[0];
                }
            }
            2 => {
                for (i, [phase, step]) in self.voices.iter_mut().enumerate() {
                    level[i / 2] += self.ram[i * 512 + (*phase >> 15) as usize] as i32 - 128;
                    *phase = (*phase + *step) & 0xff_ffff;
                }
            }
            _ => {}
        }
        ((level[0] + level[1]) * (self.volume >> 5) as i32 * 64 / 7) as i16
    }
}

state!(Fifo { data, level });
state!(Asc { fifo, mode, control, fifo_control, status, volume, rate, voices, irq; part ram });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_empty_interrupt() {
        let mut a = Asc::default();
        a.write(0x801, 1);
        a.write(0x806, 0xe0);
        (0..600).for_each(|_| a.write(0, 0x90));
        (0..88).for_each(|_| assert!(a.sample() > 0));
        assert!(!a.take_irq());
        a.sample();
        assert!(a.take_irq());
        assert_eq!(a.read(0x804), 1);
        assert_eq!(a.read(0x804), 0);
    }

    #[test]
    fn wavetable_pitch() {
        let mut a = Asc::default();
        (0..512).for_each(|i| a.write(i, if i < 256 { 0xff } else { 0 }));
        a.write(0x801, 2);
        a.write(0x806, 0xe0);
        // 512 steps in 64 samples
        for (i, b) in (8u32 << 15).to_be_bytes().into_iter().enumerate() {
            a.write(0x814 + i as u32, b);
        }
        let s: Vec<i16> = (0..256).map(|_| a.sample()).collect();
        assert_eq!(s.windows(2).filter(|w| w[0] < w[1]).count(), 3);
        assert_eq!(s[0..64], s[64..128]);
    }
}
