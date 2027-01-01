//! Zilog 8530 SCC: enough of the asynchronous side for the Mac's drivers, and
//! the DCD interrupts that carry mouse movement. Nothing is plugged into the
//! ports; transmitted bytes are collected in `Channel::sent`.
use fridge_cpu::state;

const RTXC: u64 = 3_672_000;
const CPU_HZ: u64 = 7_833_600;

const RR0_RX: u8 = 0x01;
const RR0_TX_EMPTY: u8 = 0x04;
const RR0_DCD: u8 = 0x08;
const RR0_HUNT: u8 = 0x10;
const RR0_CTS: u8 = 0x20;
const RR0_UNDERRUN: u8 = 0x40;

#[derive(Clone, Debug, Default)]
pub struct Channel {
    wr: [u8; 16],
    dcd: bool,
    cts: bool,
    underrun: bool,
    tx_empty: bool,
    tx_done_at: Option<u64>,
    tx_pending: bool,
    ext_pending: bool,
    /// RR0's external bits, frozen while an external interrupt is pending.
    latched: Option<u8>,
    rx: std::collections::VecDeque<u8>,
    pub sent: Vec<u8>,
}

impl Channel {
    fn reset(&mut self) {
        let (dcd, cts, sent) = (self.dcd, self.cts, std::mem::take(&mut self.sent));
        *self = Channel { dcd, cts, sent, tx_empty: true, underrun: true, ..Default::default() };
        self.wr[4] = 0x04;
        self.wr[15] = 0xf8;
    }
    fn external(&self) -> u8 {
        (self.dcd as u8 * RR0_DCD) | RR0_HUNT | (self.cts as u8 * RR0_CTS) | (self.underrun as u8 * RR0_UNDERRUN)
    }
    fn rr0(&self) -> u8 {
        self.latched.unwrap_or_else(|| self.external())
            | (!self.rx.is_empty() as u8 * RR0_RX)
            | (self.tx_empty as u8 * RR0_TX_EMPTY)
    }
    fn external_changed(&mut self, before: u8) {
        let watched = self.wr[15] & (RR0_DCD | RR0_HUNT | RR0_CTS | RR0_UNDERRUN);
        if self.latched.is_none() && (self.external() ^ before) & watched != 0 {
            self.latched = Some(self.external());
            self.ext_pending = true;
        }
    }
    fn set_dcd(&mut self, v: bool) {
        let before = self.external();
        self.dcd = v;
        self.external_changed(before);
    }
    /// Pending bits in RR3 order: ext/status, transmit, receive.
    fn pending(&self) -> u8 {
        self.ext_pending as u8 | (self.tx_pending as u8) << 1 | (!self.rx.is_empty() as u8) << 2
    }
    fn requesting(&self) -> u8 {
        let e = self.wr[1];
        self.pending() & (e & 1 | e & 2 | ((e & 0x18 != 0) as u8) << 2)
    }
    fn char_clocks(&self) -> u64 {
        let tc = (self.wr[13] as u64) << 8 | self.wr[12] as u64;
        let mult = [1, 16, 32, 64][self.wr[4] as usize >> 6];
        let per_bit = if self.wr[14] & 1 != 0 { 2 * (tc + 2) * mult } else { mult };
        (10 * per_bit * CPU_HZ / RTXC).max(16)
    }
}

#[derive(Clone, Debug)]
pub struct Scc {
    /// Channel B is 0 and channel A is 1, as on the address bus.
    pub ch: [Channel; 2],
    pointer: usize,
    vector: u8,
    master: u8,
}

impl Default for Scc {
    fn default() -> Self {
        let mut s = Scc { ch: Default::default(), pointer: 0, vector: 0, master: 0 };
        s.reset();
        s
    }
}

impl Scc {
    pub fn reset(&mut self) {
        self.ch.iter_mut().for_each(Channel::reset);
        self.pointer = 0;
        self.master = 0;
    }
    pub fn irq(&self) -> bool {
        self.irqs() != [false; 2]
    }
    /// The interrupt requests of each channel.
    pub fn irqs(&self) -> [bool; 2] {
        [0, 1].map(|c| self.master & 8 != 0 && self.ch[c].requesting() != 0)
    }
    /// The mouse X1 (channel A) and Y1 (channel B) lines.
    pub fn set_dcd(&mut self, ch: usize, v: bool) {
        self.ch[ch].set_dcd(v);
    }
    pub fn dcd(&self, ch: usize) -> bool {
        self.ch[ch].dcd
    }
    /// The last DCD change has not been handled yet.
    pub fn dcd_busy(&self, ch: usize) -> bool {
        self.ch[ch].ext_pending && self.ch[ch].wr[1] & 1 != 0
    }

    pub fn next_event(&self) -> u64 {
        self.ch.iter().filter_map(|c| c.tx_done_at).min().unwrap_or(u64::MAX)
    }
    pub fn event(&mut self, now: u64) {
        for c in &mut self.ch {
            if c.tx_done_at.is_some_and(|t| t <= now) {
                c.tx_done_at = None;
                c.tx_empty = true;
                c.tx_pending = true;
            }
        }
    }

    fn modified_vector(&self) -> u8 {
        let status = if self.ch[1].requesting() != 0 {
            4 + Self::source(self.ch[1].requesting())
        } else if self.ch[0].requesting() != 0 {
            Self::source(self.ch[0].requesting())
        } else {
            3
        };
        if self.master & 0x10 != 0 {
            let rev = (status & 1) << 2 | status & 2 | status >> 2;
            self.vector & 0x8f | rev << 4
        } else {
            self.vector & 0xf1 | status << 1
        }
    }
    fn source(p: u8) -> u8 {
        if p & 4 != 0 {
            2
        } else if p & 2 != 0 {
            0
        } else {
            1
        }
    }

    pub fn read(&mut self, ch: usize, data: bool) -> u8 {
        if data {
            return self.ch[ch].rx.pop_front().unwrap_or(0);
        }
        let reg = std::mem::take(&mut self.pointer);
        let c = &self.ch[ch];
        match reg {
            0 | 4 => c.rr0(),
            1 | 5 => 0x06 | c.tx_empty as u8,
            2 | 6 => {
                if ch == 1 {
                    self.vector
                } else {
                    self.modified_vector()
                }
            }
            3 | 7 => {
                if ch == 1 {
                    self.ch[0].pending() | self.ch[1].pending() << 3
                } else {
                    0
                }
            }
            8 => self.ch[ch].rx.pop_front().unwrap_or(0),
            10 | 14 => 0,
            12 => c.wr[12],
            13 | 9 => c.wr[13],
            _ => c.wr[15],
        }
    }

    pub fn write(&mut self, ch: usize, data: bool, v: u8, now: u64) {
        if data {
            return self.transmit(ch, v, now);
        }
        let reg = std::mem::take(&mut self.pointer);
        let c = &mut self.ch[ch];
        match reg {
            0 => {
                self.pointer = (v & 7) as usize;
                match v >> 3 & 7 {
                    1 => self.pointer |= 8,
                    2 => {
                        // Reset external/status: unfreeze, and report anything
                        // that changed in the meantime.
                        c.ext_pending = false;
                        if let Some(old) = c.latched.take() {
                            c.external_changed(old);
                        }
                    }
                    3 => c.reset(), // send abort: nothing is listening
                    5 => c.tx_pending = false,
                    _ => {}
                }
                if v >> 6 == 3 {
                    let before = c.external();
                    c.underrun = false;
                    c.external_changed(before);
                    // With no frame in progress the latch sets again at once.
                    let before = c.external();
                    c.underrun = true;
                    c.external_changed(before);
                }
            }
            2 => self.vector = v,
            8 => self.transmit(ch, v, now),
            9 => {
                match v >> 6 {
                    1 => self.ch[0].reset(),
                    2 => self.ch[1].reset(),
                    3 => self.reset(),
                    _ => {}
                }
                self.master = v & 0x3f;
            }
            _ => c.wr[reg] = v,
        }
    }
    fn transmit(&mut self, ch: usize, v: u8, now: u64) {
        let c = &mut self.ch[ch];
        c.tx_pending = false;
        c.tx_empty = false;
        if c.wr[5] & 8 != 0 {
            c.sent.push(v);
        }
        c.tx_done_at = Some(now + c.char_clocks());
    }
}

state!(Channel { wr, dcd, cts, underrun, tx_empty, tx_done_at, tx_pending, ext_pending, latched, rx, sent });
state!(Scc { ch, pointer, vector, master });

#[cfg(test)]
mod tests {
    use super::*;

    fn wr(s: &mut Scc, ch: usize, r: u8, v: u8) {
        s.write(ch, false, r, 0);
        s.write(ch, false, v, 0);
    }

    #[test]
    fn mouse_interrupt() {
        let mut s = Scc::default();
        wr(&mut s, 1, 15, 0); // via pointer 7: high registers need "point high"
        s.write(1, false, 0x08 | 7, 0);
        s.write(1, false, 0x08, 0); // WR15: DCD only
        wr(&mut s, 1, 1, 1);
        s.write(1, false, 0x08 | 1, 0);
        s.write(1, false, 0x0a, 0); // WR9: master enable, vector includes status
        assert!(!s.irq());
        s.set_dcd(1, true);
        assert!(s.irq());
        s.write(0, false, 2, 0);
        assert_eq!(s.read(0, false) & 0x0e, 0x0a, "channel A external/status");
        s.set_dcd(1, false);
        assert_eq!(s.read(1, false) & RR0_DCD, RR0_DCD, "frozen until reset");
        s.write(1, false, 0x10, 0);
        assert!(s.irq(), "the second edge is reported next");
        s.write(1, false, 0x10, 0);
        assert!(!s.irq());
    }
}
