//! MACE, the Ethernet controller of the 840AV and the first Power Macs (AMD's
//! Am79C940 inside Curio). The PSC or AMIC moves whole packets between it and memory.
//!
//! Left out: the FIFO registers, which nobody reads directly, and everything
//! about collisions, because the cable never has any.

use crate::ethernet::{airtime, checksum, Cable};
use fridge_cpu::state;
use std::collections::VecDeque;

// Registers.
const XMTFC: usize = 2;
const XMTFS: usize = 3;
const RCVFC: usize = 5;
const FIFOFC: usize = 7;
const IR: usize = 8;
const IMR: usize = 9;
const PR: usize = 10;
const BIUCC: usize = 11;
const FIFOCC: usize = 12;
const MACCC: usize = 13;
const PLSCC: usize = 14;
const PHYCC: usize = 15;
const CHIPID: usize = 16;
const IAC: usize = 18;
const LADRF: usize = 20;
const PADR: usize = 21;
const UTR: usize = 29;

const TRANSMITTED: u8 = 1;
const RECEIVED: u8 = 2;
const STATUS_VALID: u8 = 0x80;
const RECEIVER: u8 = 1;
const TRANSMITTER: u8 = 2;
const LOGICAL: u8 = 2;
const PHYSICAL: u8 = 4;

/// Packets that wait for the PSC.
const MOST_WAITING: usize = 4;

pub struct Mace {
    hz: u64,
    regs: [u8; 32],
    physical: [u8; 6],
    logical: [u8; 8],
    /// The next byte of an address to load.
    index: usize,
    /// On the cable, and until when.
    sending: Option<(Vec<u8>, u64)>,
    /// Received, with checksum.
    waiting: VecDeque<Vec<u8>>,
    pub cable: Cable,
    /// When the last packet came from the cable.
    arrived: u64,
}

impl Mace {
    pub fn new(hz: u64) -> Self {
        let mut m = Self {
            hz,
            regs: [0; 32],
            physical: [0; 6],
            logical: [0; 8],
            index: 0,
            sending: None,
            waiting: VecDeque::new(),
            cable: Cable::default(),
            arrived: 0,
        };
        m.reset();
        m
    }
    /// The addresses and the network stay.
    pub fn reset(&mut self) {
        self.regs = [0; 32];
        for (r, v) in [(XMTFC, 1), (RCVFC, 1), (BIUCC, 0x20), (FIFOCC, 0x20), (PHYCC, 0x80), (CHIPID, 0x40)] {
            self.regs[r] = v;
        }
        self.regs[CHIPID + 1] = 9;
        self.sending = None;
        self.waiting.clear();
    }
    pub fn irq(&self) -> bool {
        self.regs[IR] & !self.regs[IMR] != 0
    }

    pub fn read(&mut self, reg: usize) -> u8 {
        let v = self.regs[reg];
        match reg {
            FIFOFC => (self.waiting.len() as u8) << 4 | self.sending.is_some() as u8,
            // Reading clears it. The status makes way for the next packet.
            IR | XMTFS => std::mem::take(&mut self.regs[reg]),
            PR => {
                self.regs[XMTFS] & STATUS_VALID | (self.can_send() as u8) << 6 | (!self.waiting.is_empty() as u8) << 5
            }
            LADRF | PADR => self.address(reg, None),
            _ => v,
        }
    }
    pub fn write(&mut self, reg: usize, v: u8) {
        match reg {
            BIUCC if v & 1 != 0 => self.reset(),
            FIFOCC => {
                if v & 4 != 0 {
                    self.waiting.clear();
                }
                self.regs[reg] = v & 0xf3;
            }
            IAC => {
                self.index = 0;
                if v & 0x80 != 0 {
                    self.regs[MACCC] &= !RECEIVER;
                }
                // Nothing is ever in the way, so the change is granted at once.
                self.regs[reg] = if v & LOGICAL != 0 { LOGICAL } else { v & PHYSICAL };
            }
            LADRF | PADR => {
                self.address(reg, Some(v));
            }
            XMTFC | RCVFC | IMR | BIUCC | MACCC | PLSCC | PHYCC => self.regs[reg] = v,
            UTR => self.regs[reg] = v & 0x7f | self.regs[reg] & 0x40,
            _ => {}
        }
    }
    /// The addresses go through one register each, byte by byte.
    fn address(&mut self, reg: usize, write: Option<u8>) -> u8 {
        let (bytes, enable) =
            if reg == PADR { (&mut self.physical[..], PHYSICAL) } else { (&mut self.logical[..], LOGICAL) };
        if self.regs[IAC] & enable == 0 {
            return 0;
        }
        let b = &mut bytes[self.index];
        *b = write.unwrap_or(*b);
        let v = *b;
        self.index += 1;
        if self.index == bytes.len() {
            (self.index, self.regs[IAC]) = (0, 0);
        }
        v
    }

    // ---- packets --------------------------------------------------------------------

    /// The one in Curio holds the status of one packet only, and waits until
    /// that is read.
    pub fn can_send(&self) -> bool {
        self.regs[MACCC] & TRANSMITTER != 0 && self.sending.is_none() && self.regs[XMTFS] == 0
    }
    pub fn send(&mut self, mut packet: Vec<u8>, now: u64) {
        let looped = self.regs[UTR] >> 1 & 3 != 0;
        if self.regs[XMTFC] & 1 != 0 {
            packet.resize(packet.len().max(60), 0);
        }
        if self.regs[XMTFC] & 8 == 0 && !(looped && self.regs[UTR] & 8 != 0) {
            packet.extend(checksum(&packet).to_le_bytes());
        }
        let end = now + airtime(packet.len(), self.hz);
        self.sending = Some((packet, end));
    }
    pub fn has_packet(&self) -> bool {
        !self.waiting.is_empty()
    }
    /// Most bytes that the next one can have.
    pub fn next_length(&self) -> Option<usize> {
        self.waiting.front().map(Vec::len)
    }
    /// The PSC or AMIC takes a packet: its four bytes of status, and the data.
    pub fn take(&mut self) -> Option<([u8; 4], Vec<u8>)> {
        let mut p = self.waiting.pop_front()?;
        let whole = p.len() >= 64 && p[p.len() - 4..] == checksum(&p[..p.len() - 4]).to_le_bytes();
        let length = u16::from_be_bytes([p[12], p[13]]) as usize;
        if self.regs[RCVFC] & 1 != 0 && length < 46 {
            p.truncate(14 + length); // padding and checksum
        }
        self.regs[IR] |= RECEIVED;
        let n = p.len() as u16;
        Some(([n as u8, (n >> 8) as u8 | (!whole as u8) << 4, 0, 0], p))
    }

    /// Whether a packet is for this Mac.
    fn wants(&self, p: &[u8]) -> bool {
        let (to, config) = (&p[..6], self.regs[MACCC]);
        if config & RECEIVER == 0 || p.len() < 18 {
            return false;
        }
        let bit = !checksum(to) >> 26;
        config & 0x80 != 0
            || match to {
                [0xff, 0xff, 0xff, 0xff, 0xff, 0xff] => config & 4 == 0,
                _ if to[0] & 1 != 0 => self.logical[bit as usize / 8] >> (bit & 7) & 1 != 0,
                _ => to == self.physical && config & 8 == 0,
            }
    }
    fn arrival(&self) -> u64 {
        match self.cable.arriving.front() {
            Some(p) if self.waiting.len() < MOST_WAITING => self.arrived + airtime(p.len() + 4, self.hz),
            _ => u64::MAX,
        }
    }
    pub fn due(&self) -> u64 {
        self.arrival().min(self.sending.as_ref().map_or(u64::MAX, |s| s.1))
    }
    pub fn event(&mut self, now: u64) {
        let mode = self.regs[UTR] >> 1 & 3;
        if self.sending.as_ref().is_some_and(|s| s.1 <= now) {
            let (mut p, _) = self.sending.take().unwrap();
            if mode != 0 && self.wants(&p) {
                self.waiting.push_back(p.clone());
            }
            if mode < 2 {
                p.truncate(p.len().saturating_sub(4));
                self.cable.send(p);
            }
            self.regs[XMTFS] = STATUS_VALID;
            self.regs[IR] |= TRANSMITTED;
        }
        if self.arrival() <= now {
            self.arrived = now;
            if let Some(p) = self.cable.take().filter(|p| mode < 2 && self.wants(p)) {
                self.waiting.push_back(p);
            }
        }
    }
}

state!(Mace { hz, regs, physical, logical, index, sending, waiting, cable, arrived });

#[cfg(test)]
mod tests {
    use super::*;

    const ME: [u8; 6] = [8, 0, 7, 9, 7, 2];

    /// Set up like the ROM's driver does it.
    fn ready() -> Mace {
        let mut m = Mace::new(40_000_000);
        for (r, v) in [(UTR, 0x40), (IMR, 0x77), (BIUCC, 0x20), (XMTFC, 1), (RCVFC, 0), (FIFOCC, 0x2c)] {
            m.write(r, v);
        }
        m.write(IAC, PHYSICAL);
        ME.iter().for_each(|&b| m.write(PADR, b));
        m.write(IAC, LOGICAL);
        (0..8).for_each(|_| m.write(LADRF, 0));
        assert_eq!((m.read(IAC), m.physical), (0, ME));
        m.write(MACCC, 3);
        m.write(IMR, 2);
        m
    }
    fn packet(to: [u8; 6], len: usize) -> Vec<u8> {
        let mut p = [to, ME].concat();
        p.extend([0x80, 0x9b]);
        p.resize(len, 0x55);
        p
    }

    #[test]
    fn test_of_the_driver_in_each_loop() {
        for mode in 1..4 {
            let mut m = ready();
            m.write(UTR, mode << 1);
            assert_eq!(m.read(UTR), 0x40 | mode << 1, "the lock stays");
            m.cable.connected = true;
            let p = packet(ME, 79);
            m.send(p.clone(), 0);
            assert!(!m.can_send() && !m.irq());
            m.event(m.due());
            assert!(m.irq());
            let (status, d) = m.take().unwrap();
            assert_eq!((status, &d[..79]), ([83, 0, 0, 0], &p[..]));
            assert_eq!(m.cable.sent.len(), (mode == 1) as usize);
            assert_eq!((m.read(IR), m.irq(), m.can_send()), (3, false, false));
            assert_eq!((m.read(XMTFS), m.can_send()), (0x80, true));
        }
    }

    #[test]
    fn only_what_is_for_this_mac() {
        let mut m = ready();
        let group = [9, 0, 7, 0xff, 0xff, 0xff];
        let hear = |m: &mut Mace, to| {
            m.cable.arriving.push_back(packet(to, 20));
            m.event(m.due());
            m.take().map(|(s, d)| (s, d.len()))
        };
        let short = Some(([64, 0, 0, 0], 64));
        assert_eq!(hear(&mut m, ME), short);
        assert_eq!(hear(&mut m, [0xff; 6]), short);
        assert_eq!(hear(&mut m, [8, 0, 7, 1, 2, 3]), None);
        assert_eq!(hear(&mut m, group), None);
        // The same sum as the bit by bit recipe in AMD's manual.
        let mut c = !0u32;
        for b in group {
            for i in 0..8 {
                let top = c >> 31 ^ (b >> i & 1) as u32;
                c = c << 1 ^ if top != 0 { 0x04c1_1db7 } else { 0 };
            }
        }
        let bit = c.reverse_bits() >> 26;
        m.write(IAC, 0x80);
        assert_eq!(m.read(MACCC), 2, "the receiver stops");
        m.write(IAC, LOGICAL);
        (0..8).for_each(|i| m.write(LADRF, if bit / 8 == i { 1 << (bit & 7) } else { 0 }));
        m.write(MACCC, 3);
        assert_eq!(hear(&mut m, group), short);
        m.write(MACCC, 0);
        assert_eq!(hear(&mut m, ME), None);
    }
}
