//! DP83932 SONIC: the Ethernet controller of the Quadra 700 and 800.
//!
//! It works through lists in memory by itself.

use crate::ethernet::{airtime, checksum, Cable};
use fridge_cpu::state;

/// Main memory as the chip sees it.
pub trait Memory {
    fn get(&mut self, addr: u32) -> u8;
    fn put(&mut self, addr: u32, v: u8);
}

// Registers
const CR: usize = 0x00;
const DCR: usize = 0x01;
const RCR: usize = 0x02;
const TCR: usize = 0x03;
const IMR: usize = 0x04;
pub const ISR: usize = 0x05;
const UTDA: usize = 0x06;
const CTDA: usize = 0x07;
const TPS: usize = 0x08;
const TFS: usize = 0x0c;
const URDA: usize = 0x0d;
const CRDA: usize = 0x0e;
const CRBA0: usize = 0x0f;
const CRBA1: usize = 0x10;
const RBWC0: usize = 0x11;
const RBWC1: usize = 0x12;
const EOBC: usize = 0x13;
const URRA: usize = 0x14;
const RSA: usize = 0x15;
const REA: usize = 0x16;
const RRP: usize = 0x17;
const RWP: usize = 0x18;
const LLFA: usize = 0x1f;
const CEP: usize = 0x21;
const CAP2: usize = 0x22;
const CAP0: usize = 0x24;
const CE: usize = 0x25;
const CDP: usize = 0x26;
const CDC: usize = 0x27;
const SR: usize = 0x28;
const WT0: usize = 0x29;
const WT1: usize = 0x2a;
const RSC: usize = 0x2b;
const CRCT: usize = 0x2c;
const MPT: usize = 0x2e;
const DCR2: usize = 0x3f;

// Command register
const HTX: u16 = 1;
const TXP: u16 = 2;
const RXDIS: u16 = 4;
const RXEN: u16 = 8;
const STP: u16 = 0x10;
const ST: u16 = 0x20;
const RST: u16 = 0x80;
const RRRA: u16 = 0x100;
const LCAM: u16 = 0x200;

// Interrupt status
const RBAE: u16 = 0x10;
const RBE: u16 = 0x20;
const RDE: u16 = 0x40;
const TC: u16 = 0x80;
const TXER: u16 = 0x100;
const TXDN: u16 = 0x200;
const PKTRX: u16 = 0x400;
const PINT: u16 = 0x800;
const LCD: u16 = 0x1000;

const PINTR: u16 = 0x8000;
const LAST_IN_BUFFER: u16 = 0x40;
/// Steps a second.
const TIMER_RATE: u64 = 5_000_000;

pub struct Sonic {
    pub cable: Cable,
    regs: [u16; 64],
    /// Addresses it listens to, each as CAP0 to CAP2.
    cam: [[u16; 3]; 16],
    hz: u64,
    /// When the packet being sent is out, and when the timer runs over.
    sent: u64,
    timeout: u64,
    /// When the last packet had arrived.
    arrived: u64,
    /// Where the last packet description says what comes next.
    sent_link: Option<u32>,
    /// There is no buffer to receive into.
    starved: bool,
}

impl Sonic {
    pub fn new(hz: u64) -> Self {
        let mut regs = [0; 64];
        (regs[CR], regs[TCR], regs[EOBC], regs[SR]) = (RST | STP | RXDIS, 0x0101, 0x02f8, 4);
        Self {
            cable: Cable::default(),
            regs,
            cam: [[0; 3]; 16],
            hz,
            sent: u64::MAX,
            timeout: u64::MAX,
            arrived: 0,
            sent_link: None,
            starved: false,
        }
    }
    pub fn irq(&self) -> bool {
        self.regs[ISR] & self.regs[IMR] != 0
    }
    pub fn due(&self) -> u64 {
        let next = self.cable.arriving.front().map_or(u64::MAX, |p| self.arrived + airtime(p.len() + 4, self.hz));
        self.sent.min(self.timeout).min(next)
    }

    // ---- registers ----------------------------------------------------------------

    pub fn read(&self, r: usize, now: u64) -> u16 {
        match r {
            CAP2..=CAP0 => self.cam[self.regs[CEP] as usize & 15][CAP0 - r],
            WT0 => self.timer(now) as u16,
            WT1 => (self.timer(now) >> 16) as u16,
            _ => self.regs[r],
        }
    }
    pub fn write(&mut self, r: usize, v: u16, now: u64, mem: &mut dyn Memory) {
        let reset = self.regs[CR] & RST != 0;
        match r {
            CR => self.command(v, now, mem),
            DCR | DCR2 | CE if !reset => {}
            CAP2..=CAP0 | SR => {}
            ISR => {
                self.regs[ISR] &= !v;
                if v & RBE != 0 && self.regs[RRP] == self.regs[RWP] && self.starved {
                    self.regs[ISR] |= RBE;
                } else if v & RBE != 0 && self.starved {
                    self.next_buffer(mem);
                }
            }
            TCR => self.set_tcr(v),
            CTDA => {
                self.regs[CTDA] = v;
                self.sent_link = None;
            }
            TPS | CRCT..=MPT => self.regs[r] = !v,
            TFS => self.regs[r] = v << if self.wide() { 2 } else { 1 },
            RSA..=RWP => self.regs[r] = v & !1,
            WT0 | WT1 => {
                let t = self.timer(now);
                let t = if r == WT0 { t & 0xffff_0000 | v as u32 } else { t & 0xffff | (v as u32) << 16 };
                self.set_timer(t, now);
            }
            _ => self.regs[r] = v,
        }
    }
    fn set_tcr(&mut self, v: u16) {
        if v & !self.regs[TCR] & PINTR != 0 {
            self.regs[ISR] |= PINT;
        }
        self.regs[TCR] = v & 0xf000 | self.regs[TCR] & 0x0fff;
    }
    fn command(&mut self, v: u16, now: u64, mem: &mut dyn Memory) {
        let t = self.timer(now);
        if v & RST != 0 {
            let c = &mut self.regs[CR];
            *c = *c & (ST | STP) | RST | RXDIS;
            self.sent = u64::MAX;
            self.set_timer(t, now);
            return;
        }
        let mut c = self.regs[CR] & !RST;
        // Each of these switches the other one off.
        for (on, off) in [(ST, STP), (STP, ST), (RXEN, RXDIS), (RXDIS, RXEN)] {
            if v & on != 0 {
                c = c & !off | on;
            }
        }
        c |= v & HTX;
        if v & TXP != 0 && c & TXP == 0 {
            c = c & !HTX | TXP;
            if let (Some(link), 1) = (self.sent_link, self.regs[CTDA] & 1) {
                self.regs[CTDA] = self.field(link, 0, mem);
            }
            self.sent = now + self.airtime(mem);
        }
        self.regs[CR] = c;
        self.set_timer(t, now);
        if v & LCAM != 0 {
            self.load_cam(mem);
        }
        if v & RRRA != 0 {
            self.next_buffer(mem);
        }
    }
    /// The timer only runs outside a reset.
    fn running(&self) -> bool {
        self.regs[CR] & (RST | ST) == ST
    }
    fn timer(&self, now: u64) -> u32 {
        if self.timeout == u64::MAX {
            return (self.regs[WT1] as u32) << 16 | self.regs[WT0] as u32;
        }
        ((self.timeout.saturating_sub(now) as u128 * TIMER_RATE as u128 / self.hz as u128) as u32).wrapping_sub(1)
    }
    fn set_timer(&mut self, t: u32, now: u64) {
        (self.regs[WT0], self.regs[WT1]) = (t as u16, (t >> 16) as u16);
        self.timeout = match self.running() {
            true => now + ((t as u128 + 1) * self.hz as u128).div_ceil(TIMER_RATE as u128) as u64,
            false => u64::MAX,
        };
    }
    pub fn event(&mut self, now: u64, mem: &mut dyn Memory) {
        if now >= self.timeout {
            self.regs[ISR] |= TC;
            self.set_timer(u32::MAX, now);
        }
        if now >= self.sent {
            self.sent = u64::MAX;
            self.transmit(mem);
            if self.regs[CR] & TXP != 0 {
                self.sent = now + self.airtime(mem);
            }
        }
        if now >= self.due() {
            self.arrived = now;
            if let Some(p) = self.cable.take() {
                if self.regs[CR] & (RXEN | RST) == RXEN && self.regs[RCR] >> 9 & 3 == 0 && self.wants(&p[..6]) {
                    self.receive(&p, 1, mem);
                }
            }
        }
    }

    // ---- lists in memory --------------------------------------------------------------

    fn wide(&self) -> bool {
        self.regs[DCR] & 0x20 != 0
    }
    /// Bytes that a field of a list takes. Its value is in the last two.
    fn step(&self) -> u32 {
        if self.wide() {
            4
        } else {
            2
        }
    }
    fn place(&self, upper: usize, lower: u16) -> u32 {
        (self.regs[upper] as u32) << 16 | (lower & !1) as u32
    }
    fn field(&self, base: u32, n: u32, mem: &mut dyn Memory) -> u16 {
        let a = base.wrapping_add((n + 1) * self.step() - 2);
        (mem.get(a) as u16) << 8 | mem.get(a.wrapping_add(1)) as u16
    }
    fn set_field(&self, base: u32, n: u32, v: u16, mem: &mut dyn Memory) {
        let a = base.wrapping_add(n * self.step());
        let bytes = (v as u32).to_be_bytes();
        for (i, b) in bytes[4 - self.step() as usize..].iter().enumerate() {
            mem.put(a.wrapping_add(i as u32), *b);
        }
    }
    fn load_cam(&mut self, mem: &mut dyn Memory) {
        let n = self.regs[CDC] as u32 & 31;
        let at = self.place(URRA, self.regs[CDP]);
        for i in 0..n {
            let entry = self.field(at, 4 * i, mem) as usize & 15;
            self.cam[entry] = [1, 2, 3].map(|k| self.field(at, 4 * i + k, mem));
        }
        self.regs[CE] = self.field(at, 4 * n, mem);
        self.regs[CDP] = self.regs[CDP].wrapping_add(((4 * n + 1) * self.step()) as u16);
        self.regs[CDC] = 0;
        self.regs[ISR] |= LCD;
    }

    // ---- sending ------------------------------------------------------------------------

    /// How long the next packet takes.
    fn airtime(&self, mem: &mut dyn Memory) -> u64 {
        let size = self.field(self.place(UTDA, self.regs[CTDA]), 2, mem);
        airtime(size as usize + 4, self.hz)
    }
    fn transmit(&mut self, mem: &mut dyn Memory) {
        if self.regs[CTDA] & 1 != 0 && self.sent_link.is_some() {
            return self.finish_sending(0); // nothing was added to the list
        }
        let at = self.place(UTDA, self.regs[CTDA]);
        let [config, size, count] = [1, 2, 3].map(|n| self.field(at, n, mem));
        self.set_tcr(config);
        self.regs[TPS] = size;
        let mut packet = vec![];
        for i in 0..count as u32 {
            let [low, high, n] = [4, 5, 6].map(|k| self.field(at, k + 3 * i, mem));
            let from = (high as u32) << 16 | low as u32;
            packet.extend((0..n as u32).map(|b| mem.get(from.wrapping_add(b))));
            if packet.len() > 0xffff {
                break;
            }
        }
        let good = packet.len() == size as usize;
        // The byte count did not match, or the packet is out.
        let mut status = if good { 1 } else { 2 };
        let loopback = self.regs[RCR] >> 9 & 3;
        if loopback == 1 {
            status |= 0x180; // no carrier inside the chip
        }
        self.regs[TCR] = config & 0xf000 | status;
        self.set_field(at, 0, status, mem);
        if good && loopback != 0 && self.regs[CR] & RXEN != 0 {
            if config & 0x2000 == 0 {
                packet.extend(checksum(&packet).to_le_bytes());
            }
            self.receive(&packet, 3, mem);
        } else if good && loopback == 0 {
            self.cable.send(packet);
        }
        if !good {
            return self.finish_sending(TXER);
        }
        if self.regs[CR] & HTX != 0 {
            return self.finish_sending(0);
        }
        let link = 4 + 3 * count as u32;
        self.regs[CTDA] = self.field(at, link, mem);
        // As a base for `field`, whose field 0 is the link.
        self.sent_link = Some(at.wrapping_add(link * self.step()));
        if self.regs[CTDA] & 1 != 0 {
            self.finish_sending(0);
        }
    }
    fn finish_sending(&mut self, error: u16) {
        self.regs[CR] &= !TXP;
        self.regs[ISR] |= TXDN | error;
    }

    // ---- receiving ----------------------------------------------------------------------

    fn next_buffer(&mut self, mem: &mut dyn Memory) {
        let at = self.place(URRA, self.regs[RRP]);
        for (n, r) in [CRBA0, CRBA1, RBWC0, RBWC1].into_iter().enumerate() {
            self.regs[r] = self.field(at, n as u32, mem);
        }
        self.starved = false;
        self.regs[RRP] = self.regs[RRP].wrapping_add(4 * self.step() as u16);
        if self.regs[RRP] == self.regs[REA] {
            self.regs[RRP] = self.regs[RSA];
        }
        if self.regs[RRP] == self.regs[RWP] {
            self.regs[ISR] |= RBE;
        }
    }
    fn buffer_used_up(&mut self, mem: &mut dyn Memory) {
        self.regs[RSC] = (self.regs[RSC] & 0xff00).wrapping_add(0x100);
        if self.regs[ISR] & RBE != 0 {
            self.starved = true;
        } else {
            self.next_buffer(mem);
        }
    }
    /// Whether it listens to packets for this address.
    fn wants(&self, to: &[u8]) -> bool {
        let filter = self.regs[RCR];
        let own = |c: &[u16; 3]| c.iter().flat_map(|w| w.to_le_bytes()).eq(to.iter().copied());
        to == [0xff; 6] && filter & 0x2800 != 0
            || to[0] & 1 != 0 && filter & 0x0800 != 0
            || to[0] & 1 == 0 && filter & 0x1000 != 0
            || self.cam.iter().enumerate().any(|(i, c)| self.regs[CE] >> i & 1 != 0 && own(c))
    }
    /// Put a packet, with its checksum, in the buffer and describe it.
    fn receive(&mut self, packet: &[u8], status: u16, mem: &mut dyn Memory) {
        if self.regs[CRDA] & 1 != 0 {
            // The last description was the end of the list. Is it still?
            let link = self.place(URDA, self.regs[LLFA]);
            let next = self.field(link, 0, mem);
            if next & 1 != 0 {
                self.regs[ISR] |= RDE;
                self.regs[MPT] = self.regs[MPT].wrapping_add(1);
                return;
            }
            self.set_field(link, 1, 0, mem);
            self.regs[CRDA] = next;
        }
        if self.starved {
            self.regs[MPT] = self.regs[MPT].wrapping_add(1);
            return;
        }
        let long = |low: u16, high: u16| (high as u32) << 16 | low as u32;
        let room = long(self.regs[RBWC0], self.regs[RBWC1]);
        let words = (packet.len() as u32).div_ceil(self.step()) * (self.step() / 2);
        if words > room {
            self.regs[ISR] |= RBAE;
            return self.buffer_used_up(mem);
        }
        let start = long(self.regs[CRBA0], self.regs[CRBA1]);
        for i in 0..words * 2 {
            mem.put(start.wrapping_add(i), packet.get(i as usize).copied().unwrap_or(0xff));
        }
        let (end, room) = (start.wrapping_add(words * 2), room - words);
        (self.regs[RBWC0], self.regs[RBWC1]) = (room as u16, (room >> 16) as u16);

        let mut status = self.regs[RCR] & 0xfe00 | status;
        status |= match packet {
            [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, ..] => 0x80,
            [first, ..] if first & 1 != 0 => 0x100,
            _ => 0,
        };
        let full = room < self.regs[EOBC] as u32;
        if full {
            status |= LAST_IN_BUFFER;
        }
        self.regs[RCR] = status;
        let at = self.place(URDA, self.regs[CRDA]);
        let values = [status, packet.len() as u16, self.regs[CRBA0], self.regs[CRBA1], self.regs[RSC]];
        for (n, v) in values.into_iter().enumerate() {
            self.set_field(at, n as u32, v, mem);
        }
        (self.regs[CRBA0], self.regs[CRBA1]) = (end as u16, (end >> 16) as u16);
        let link = self.field(at, 5, mem);
        self.regs[LLFA] = self.regs[CRDA].wrapping_add(5 * self.step() as u16);
        if link & 1 != 0 {
            // It keeps this description until the list goes on.
            self.regs[CRDA] |= 1;
            self.regs[ISR] |= RDE;
        } else {
            self.set_field(at, 6, 0, mem);
            self.regs[CRDA] = link;
        }
        self.regs[ISR] |= PKTRX;
        if full {
            self.buffer_used_up(mem);
        } else {
            self.regs[RSC] = self.regs[RSC] & 0xff00 | self.regs[RSC].wrapping_add(1) & 0xff;
        }
    }
}

state!(Sonic { cable, regs, cam, hz, sent, timeout, arrived, sent_link, starved });

#[cfg(test)]
mod tests {
    use super::*;

    struct Ram(Vec<u8>);
    impl Memory for Ram {
        fn get(&mut self, a: u32) -> u8 {
            self.0[a as usize]
        }
        fn put(&mut self, a: u32, v: u8) {
            self.0[a as usize] = v;
        }
    }
    impl Ram {
        fn fields(&mut self, at: usize, step: usize, v: &[u16]) {
            for (i, v) in v.iter().enumerate() {
                let a = at + (i + 1) * step - 2;
                self.0[a..a + 2].copy_from_slice(&v.to_be_bytes());
            }
        }
        fn field(&self, at: usize, step: usize, n: usize) -> u16 {
            let a = at + (n + 1) * step - 2;
            u16::from_be_bytes([self.0[a], self.0[a + 1]])
        }
    }

    /// The order in which Apple's driver stops the chip.
    #[test]
    fn stops() {
        let (mut s, mut m) = (Sonic::new(25_000_000), Ram(vec![]));
        for v in [0, ST | RXEN, RXDIS, HTX] {
            s.write(CR, v, 0, &mut m);
        }
        assert_eq!(s.read(CR, 0), ST | RXDIS | HTX);
        s.write(CR, RST, 0, &mut m);
        assert_eq!(s.read(CR, 0), RST | RXDIS | ST);
    }

    #[test]
    fn timer() {
        let (mut s, mut m) = (Sonic::new(25_000_000), Ram(vec![]));
        s.write(CR, 0, 0, &mut m);
        s.write(WT0, 99, 0, &mut m);
        assert_eq!(s.due(), u64::MAX);
        s.write(CR, ST, 1000, &mut m);
        assert_eq!((s.read(WT0, 1050), s.due()), (89, 1500));
        s.event(1500, &mut m);
        assert_eq!((s.read(ISR, 1500), s.read(WT1, 1510)), (TC, 0xffff));
    }

    #[test]
    fn loopback_through_the_lists() {
        for step in [2, 4] {
            let (mut s, mut m) = (Sonic::new(25_000_000), Ram(vec![0; 0x4_0000]));
            s.write(DCR, if step == 4 { 0x20 } else { 0 }, 0, &mut m);
            // Two buffers of 100 words, and two descriptions.
            m.fields(0x1000, step, &[0, 3, 100, 0, 0x400, 3, 100, 0]);
            m.fields(0x2000, step, &[0, 0, 0, 0, 0, 0x2100, 1]);
            m.fields(0x2100, step, &[0, 0, 0, 0, 0, 1, 1]);
            // Two packets of 61 bytes in two pieces, and the address filter.
            let next = 0x3100;
            m.fields(0x3000, step, &[0, 0, 61, 2, 0x5001, 0, 14, 0x6000, 0, 47, next]);
            m.fields(0x3100, step, &[0, 0, 61, 1, 0x5001, 0, 61, 1]);
            m.fields(0x4000, step, &[3, 0x2010, 0x4030, 0x6050, 8]);
            (0..14).for_each(|i| m.0[0x5001 + i] = i as u8);
            (0..47).for_each(|i| m.0[0x6000 + i] = 0x80 + i as u8);
            let end = 0x1000 + 8 * step as u16;
            for (r, v) in [
                (RCR, 0x0200),
                (EOBC, 40),
                (RSA, 0x1000),
                (REA, end),
                (RRP, 0x1000),
                (RWP, 0x1000),
                (CRDA, 0x2000),
                (CTDA, 0x3000),
                (CDP, 0x4000),
                (CDC, 1),
                (CEP, 3),
                (CR, 0),
                (CR, RRRA | LCAM),
                (CR, RXEN | TXP),
            ] {
                s.write(r, v, 0, &mut m);
            }
            assert_eq!([CAP2, 0x23, CAP0, CE].map(|r| s.read(r, 0)), [0x6050, 0x4030, 0x2010, 8]);
            assert_eq!(s.read(ISR, 0), LCD);
            assert!(s.due() > 1000 && s.due() < 3000);
            s.event(s.due(), &mut m);
            assert_eq!(s.read(ISR, 0), LCD | PKTRX);
            // 65 bytes fill 33 or 34 words, so 67 or 66 are left.
            let row = |m: &Ram, at| [0, 1, 2, 3, 4, 6].map(|n| m.field(at, step, n));
            assert_eq!(row(&m, 0x2000), [0x0203, 65, 0, 3, 0, 0]);
            assert_eq!(m.0[0x3_0000..][..14], m.0[0x5001..][..14]);
            assert_eq!(m.0[0x3_000e..][..47], m.0[0x6000..][..47]);
            assert_eq!(m.0[0x3_003d..][..4], checksum(&m.0[0x3_0000..][..61]).to_le_bytes());
            assert_eq!(m.0[0x3_0041], 0xff);
            assert_eq!(m.field(0x3000, step, 0), 0x181);
            s.event(s.due(), &mut m);
            // The end of both lists; the second buffer is the last.
            assert_eq!(s.read(ISR, 0), LCD | PKTRX | TXDN | RDE | RBE);
            assert_eq!(row(&m, 0x2100), [0x0243, 65, if step == 4 { 68 } else { 66 }, 3, 1, 1]);
            assert_eq!((s.read(CR, 0) & TXP, s.due()), (0, u64::MAX));
            assert_eq!((s.read(CRBA0, 0), s.read(RSC, 0)), (0x400, 0x100));
            // Longer lists go on where they ended.
            m.fields(0x3100 + 7 * step, step, &[0x3000]);
            m.fields(0x3000 + 10 * step, step, &[1]);
            m.fields(0x2100 + 5 * step, step, &[0x2000]);
            s.write(ISR, 0xffff, 0, &mut m);
            s.write(CR, TXP, 0, &mut m);
            s.event(s.due(), &mut m);
            assert_eq!(s.read(ISR, 0), PKTRX | TXDN);
            assert_eq!(m.field(0x2100, step, 6), 0);
            assert_eq!(row(&m, 0x2000), [0x0203, 65, 0x400, 3, 0x100, 0]);
            // From the cable only what is for it, at the speed of the cable.
            m.fields(0x2000 + 5 * step, step, &[0x2100]);
            s.write(ISR, 0xffff, 0, &mut m);
            s.write(RCR, 0, 0, &mut m);
            let to = |last| [&[0x10, 0x20, 0x30, 0x40, 0x50, last][..], &[7; 54]].concat();
            s.cable.arriving.extend([to(0x61), to(0x60)]);
            let start = s.due();
            s.event(start, &mut m);
            assert_eq!(s.read(ISR, 0), 0);
            assert_eq!(s.due() - start, (72 * 8 + 96) * 5 / 2);
            s.event(s.due(), &mut m);
            assert_eq!(s.read(ISR, 0) & (PKTRX | RBAE), PKTRX);
            assert_eq!(row(&m, 0x2100)[..2], [0x41, 64]);
        }
    }
}
