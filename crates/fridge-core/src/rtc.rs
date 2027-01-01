//! Apple 343-0042 real-time clock with 256 bytes of parameter RAM, on a
//! three-wire serial bus driven by the VIA.
use fridge_cpu::state;

#[derive(Clone, Debug)]
pub struct Rtc {
    /// Since midnight, 1 January 1904, local time.
    pub seconds: u32,
    pub pram: [u8; 256],
    write_protect: bool,
    enabled: bool,
    clock: bool,
    /// Level the chip drives onto the data line.
    pub data_out: bool,
    shift: u8,
    bits: u8,
    state: State,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Command,
    /// Second byte of an extended command; holds the first.
    Extended(u8),
    Write(Target),
    Read,
    Done,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Target {
    Seconds(u8),
    #[default]
    Test,
    Protect,
    Pram(u8),
}

impl Default for Rtc {
    fn default() -> Self {
        Self {
            seconds: 0,
            pram: [0; 256],
            write_protect: false,
            enabled: false,
            clock: false,
            data_out: true,
            shift: 0,
            bits: 0,
            state: State::Command,
        }
    }
}

impl Rtc {
    /// New levels on the three lines: chip enable is active low.
    pub fn lines(&mut self, data: bool, clock: bool, enable_n: bool) {
        if enable_n {
            self.enabled = false;
            self.clock = clock;
            self.data_out = true;
            return;
        }
        if !self.enabled {
            self.enabled = true;
            self.clock = clock;
            self.state = State::Command;
            self.bits = 0;
            return;
        }
        let was = std::mem::replace(&mut self.clock, clock);
        if self.state == State::Read {
            if was && !clock && self.bits > 0 {
                self.bits -= 1;
                self.data_out = self.shift >> self.bits & 1 != 0;
            }
        } else if !was && clock && self.state != State::Done {
            self.shift = self.shift << 1 | data as u8;
            self.bits += 1;
            if self.bits == 8 {
                self.bits = 0;
                self.byte(self.shift);
            }
        }
    }

    fn byte(&mut self, b: u8) {
        self.state = match self.state {
            State::Command => self.command(b),
            State::Extended(first) => {
                let addr = (first & 7) << 5 | b >> 2 & 0x1f;
                if first & 0x80 != 0 {
                    self.reply(self.pram[addr as usize])
                } else {
                    State::Write(Target::Pram(addr))
                }
            }
            State::Write(t) => {
                self.store(t, b);
                State::Done
            }
            s => s,
        };
    }
    fn command(&mut self, b: u8) -> State {
        if b & 0x78 == 0x38 {
            return State::Extended(b);
        }
        let reg = b >> 2 & 0x1f;
        let target = match reg {
            0..=7 => Target::Seconds(reg & 3),
            8..=11 => Target::Pram(reg),
            12 => Target::Test,
            13 => Target::Protect,
            _ => Target::Pram(reg),
        };
        if b & 0x80 == 0 {
            return State::Write(target);
        }
        let v = match target {
            Target::Seconds(n) => (self.seconds >> (n * 8)) as u8,
            Target::Pram(a) => self.pram[a as usize],
            _ => 0xff,
        };
        self.reply(v)
    }
    fn reply(&mut self, v: u8) -> State {
        self.shift = v;
        self.bits = 8;
        State::Read
    }
    fn store(&mut self, t: Target, v: u8) {
        match t {
            Target::Protect => self.write_protect = v & 0x80 != 0,
            _ if self.write_protect => {}
            Target::Seconds(n) => {
                let sh = n * 8;
                self.seconds = self.seconds & !(0xff << sh) | (v as u32) << sh;
            }
            Target::Pram(a) => self.pram[a as usize] = v,
            Target::Test => {}
        }
    }
}

state!(Rtc { seconds, pram, write_protect, enabled, clock, data_out, shift, bits, state });
state!(
    enum State {
        Command,
        Extended(x),
        Write(x),
        Read,
        Done,
    }
);
state!(
    enum Target {
        Seconds(x),
        Test,
        Protect,
        Pram(x),
    }
);

#[cfg(test)]
mod tests {
    use super::*;

    fn send(r: &mut Rtc, b: u8) {
        for i in (0..8).rev() {
            let d = b >> i & 1 != 0;
            r.lines(d, false, false);
            r.lines(d, true, false);
        }
    }
    fn receive(r: &mut Rtc) -> u8 {
        (0..8).fold(0, |v, _| {
            r.lines(true, true, false);
            r.lines(true, false, false);
            v << 1 | r.data_out as u8
        })
    }
    fn transact(r: &mut Rtc, bytes: &[u8], read: bool) -> u8 {
        r.lines(true, false, true);
        r.lines(true, false, false);
        bytes.iter().for_each(|&b| send(r, b));
        let v = if read { receive(r) } else { 0 };
        r.lines(true, false, true);
        v
    }

    #[test]
    fn clock_pram_and_protection() {
        let mut r = Rtc { seconds: 0x1234_5678, ..Default::default() };
        assert_eq!(transact(&mut r, &[0x81], true), 0x78);
        assert_eq!(transact(&mut r, &[0x9d], true), 0x12);
        transact(&mut r, &[0x41, 0xa8], false); // logical byte 0
        assert_eq!(r.pram[0x10], 0xa8);
        assert_eq!(transact(&mut r, &[0xc1], true), 0xa8);
        assert_eq!(transact(&mut r, &[0xb8, 0x40], true), 0xa8, "same byte, extended");
        transact(&mut r, &[0x35, 0xd5], false);
        transact(&mut r, &[0x41, 0x00], false);
        assert_eq!(r.pram[0x10], 0xa8, "write protected");
    }
}
