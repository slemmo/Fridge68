//! 6522 VIA. Time is in E clocks (783.36 kHz, one per 10 CPU clocks).
use fridge_cpu::state;

pub const IRQ_CA2: u8 = 1 << 0;
pub const IRQ_CA1: u8 = 1 << 1;
pub const IRQ_SR: u8 = 1 << 2;
pub const IRQ_CB2: u8 = 1 << 3;
pub const IRQ_CB1: u8 = 1 << 4;
pub const IRQ_T2: u8 = 1 << 5;
pub const IRQ_T1: u8 = 1 << 6;

/// What a register write means to the rest of the machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    None,
    PortA,
    PortB,
    /// The shift register was loaded for sending on the external clock.
    ShiftOut,
}

#[derive(Clone, Debug)]
struct Timer {
    /// The counter held `value` at tick `start` and counts down from there.
    start: u64,
    value: u16,
    /// Tick at which the next interrupt fires, or MAX.
    fires: u64,
}
impl Timer {
    fn new() -> Self {
        Self { start: 0, value: 0xffff, fires: u64::MAX }
    }
    fn load(&mut self, tick: u64, value: u16) {
        self.start = tick;
        self.value = value;
        self.fires = tick + value as u64 + 1;
    }
    fn read(&self, tick: u64) -> u16 {
        if tick < self.start {
            return 0xffff; // between passing zero and the reload
        }
        self.value.wrapping_sub((tick - self.start) as u16)
    }
}

#[derive(Clone, Debug)]
pub struct Via {
    ora: u8,
    orb: u8,
    ddra: u8,
    ddrb: u8,
    t1: Timer,
    t1_latch: u16,
    t1_pb7: bool,
    t2: Timer,
    t2_latch_lo: u8,
    /// T2 counting PB6 pulses instead of time.
    t2_pulses: u16,
    t2_pulse_armed: bool,
    pub sr: u8,
    acr: u8,
    pcr: u8,
    ifr: u8,
    ier: u8,
}

impl Default for Via {
    fn default() -> Self {
        Self::new()
    }
}

impl Via {
    pub fn new() -> Self {
        Self {
            ora: 0,
            orb: 0,
            ddra: 0,
            ddrb: 0,
            t1: Timer::new(),
            t1_latch: 0xffff,
            t1_pb7: true,
            t2: Timer::new(),
            t2_latch_lo: 0xff,
            t2_pulses: 0xffff,
            t2_pulse_armed: false,
            sr: 0,
            acr: 0,
            pcr: 0,
            ifr: 0,
            ier: 0,
        }
    }
    /// The RESET line leaves the timers and shift register alone.
    pub fn reset(&mut self) {
        (self.ora, self.orb, self.ddra, self.ddrb) = (0, 0, 0, 0);
        (self.acr, self.pcr, self.ifr, self.ier) = (0, 0, 0, 0);
        self.t1.fires = u64::MAX;
        self.t2.fires = u64::MAX;
    }

    pub fn irq(&self) -> bool {
        self.ifr & self.ier & 0x7f != 0
    }
    pub fn raise(&mut self, flag: u8) {
        self.ifr |= flag;
    }
    /// Port A pins; undriven pins read as `pins`.
    pub fn port_a(&self, pins: u8) -> u8 {
        self.ora & self.ddra | pins & !self.ddra
    }
    pub fn port_b(&self, pins: u8) -> u8 {
        let v = self.orb & self.ddrb | pins & !self.ddrb;
        if self.acr & 0x80 != 0 {
            v & 0x7f | (self.t1_pb7 as u8) << 7
        } else {
            v
        }
    }
    /// ACR bits 4..2.
    pub fn shift_mode(&self) -> u8 {
        self.acr >> 2 & 7
    }
    pub fn ca1_rising(&self) -> bool {
        self.pcr & 1 != 0
    }

    /// Tick of the next timer interrupt.
    pub fn next_tick(&self) -> u64 {
        self.t1.fires.min(self.t2.fires)
    }

    pub fn advance(&mut self, tick: u64) {
        while tick >= self.t1.fires {
            self.ifr |= IRQ_T1;
            if self.acr & 0x40 != 0 {
                self.t1_pb7 = !self.t1_pb7;
                let reload = self.t1.fires + 1;
                self.t1.load(reload, self.t1_latch);
            } else {
                self.t1_pb7 = true;
                self.t1.fires = u64::MAX;
            }
        }
        if tick >= self.t2.fires {
            self.ifr |= IRQ_T2;
            self.t2.fires = u64::MAX;
        }
    }
    /// A falling edge on PB6.
    pub fn pb6_pulse(&mut self) {
        if self.acr & 0x20 != 0 {
            self.t2_pulses = self.t2_pulses.wrapping_sub(1);
            if self.t2_pulses == 0 && self.t2_pulse_armed {
                self.t2_pulse_armed = false;
                self.ifr |= IRQ_T2;
            }
        }
    }
    fn t2_count(&self, tick: u64) -> u16 {
        if self.acr & 0x20 != 0 {
            self.t2_pulses
        } else {
            self.t2.read(tick)
        }
    }

    pub fn read(&mut self, reg: u8, tick: u64, pins_a: u8, pins_b: u8) -> u8 {
        self.advance(tick);
        match reg & 15 {
            0 => {
                self.ifr &= !(IRQ_CB1 | self.handshake_cb2());
                self.port_b(pins_b)
            }
            1 => {
                self.ifr &= !(IRQ_CA1 | self.handshake_ca2());
                self.port_a(pins_a)
            }
            2 => self.ddrb,
            3 => self.ddra,
            4 => {
                self.ifr &= !IRQ_T1;
                self.t1.read(tick) as u8
            }
            5 => (self.t1.read(tick) >> 8) as u8,
            6 => self.t1_latch as u8,
            7 => (self.t1_latch >> 8) as u8,
            8 => {
                self.ifr &= !IRQ_T2;
                self.t2_count(tick) as u8
            }
            9 => (self.t2_count(tick) >> 8) as u8,
            10 => {
                self.ifr &= !IRQ_SR;
                self.sr
            }
            11 => self.acr,
            12 => self.pcr,
            13 => self.ifr | (self.irq() as u8) << 7,
            14 => self.ier | 0x80,
            _ => self.port_a(pins_a),
        }
    }

    pub fn write(&mut self, reg: u8, tick: u64, v: u8) -> Effect {
        self.advance(tick);
        match reg & 15 {
            0 => {
                self.ifr &= !(IRQ_CB1 | self.handshake_cb2());
                self.orb = v;
                return Effect::PortB;
            }
            r @ (1 | 15) => {
                if r == 1 {
                    self.ifr &= !(IRQ_CA1 | self.handshake_ca2());
                }
                self.ora = v;
                return Effect::PortA;
            }
            2 => {
                self.ddrb = v;
                return Effect::PortB;
            }
            3 => {
                self.ddra = v;
                return Effect::PortA;
            }
            4 | 6 => self.t1_latch = self.t1_latch & 0xff00 | v as u16,
            5 => {
                self.t1_latch = self.t1_latch & 0xff | (v as u16) << 8;
                self.ifr &= !IRQ_T1;
                self.t1.load(tick + 1, self.t1_latch);
                self.t1_pb7 = false;
            }
            7 => {
                self.t1_latch = self.t1_latch & 0xff | (v as u16) << 8;
                self.ifr &= !IRQ_T1;
            }
            8 => self.t2_latch_lo = v,
            9 => {
                self.ifr &= !IRQ_T2;
                let n = (v as u16) << 8 | self.t2_latch_lo as u16;
                self.t2_pulses = n;
                self.t2_pulse_armed = true;
                self.t2.load(tick + 1, n);
                if self.acr & 0x20 != 0 {
                    self.t2.fires = u64::MAX;
                }
            }
            10 => {
                self.ifr &= !IRQ_SR;
                self.sr = v;
                if self.shift_mode() == 7 {
                    return Effect::ShiftOut;
                }
            }
            11 => self.acr = v,
            12 => self.pcr = v,
            13 => self.ifr &= !v,
            _ => {
                if v & 0x80 != 0 {
                    self.ier |= v & 0x7f
                } else {
                    self.ier &= !v
                }
            }
        }
        Effect::None
    }
    /// CA2/CB2 flags survive a port access in the "independent" input modes.
    fn handshake_ca2(&self) -> u8 {
        if self.pcr >> 1 & 5 == 1 {
            0
        } else {
            IRQ_CA2
        }
    }
    fn handshake_cb2(&self) -> u8 {
        if self.pcr >> 5 & 5 == 1 {
            0
        } else {
            IRQ_CB2
        }
    }
}

state!(Timer { start, value, fires });
state!(Via {
    ora,
    orb,
    ddra,
    ddrb,
    t1,
    t1_latch,
    t1_pb7,
    t2,
    t2_latch_lo,
    t2_pulses,
    t2_pulse_armed,
    sr,
    acr,
    pcr,
    ifr,
    ier
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t1_one_shot_and_free_run() {
        let mut v = Via::new();
        v.write(14, 0, 0xc0);
        v.write(4, 0, 100);
        v.write(5, 0, 0); // counter = 100 at tick 1
        v.advance(101);
        assert!(!v.irq());
        v.advance(102);
        assert!(v.irq());
        v.read(4, 103, 0, 0);
        v.advance(10_000);
        assert!(!v.irq(), "one-shot fires once");

        v.write(11, 10_000, 0x40);
        v.write(5, 10_000, 0);
        let first = v.next_tick();
        v.advance(first);
        assert_eq!(v.next_tick() - first, 102, "period is N + 2");
    }

    #[test]
    fn ifr_summary_follows_ier() {
        let mut v = Via::new();
        v.raise(IRQ_CA1);
        assert_eq!(v.read(13, 0, 0, 0), 0x02);
        v.write(14, 0, 0x82);
        assert_eq!(v.read(13, 0, 0, 0), 0x82);
        v.write(13, 0, 0x02);
        assert_eq!(v.read(13, 0, 0, 0), 0);
    }
}
