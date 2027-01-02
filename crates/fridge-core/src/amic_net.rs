//! The part of AMIC, in the first Power Macs, that moves Ethernet packets
//! between the controller and memory: two buffers to send from, and a ring of
//! pages for what arrives.

use crate::mace::Mace;
use fridge_cpu::state;

/// Where they are from the base of AMIC's memory. The ring is at the start.
const SEND_BUFFERS: [u32; 2] = [0x1_4000, 0x1_4800];
const PAGES: u8 = 0xc0;
const PAGE: u32 = 256;
/// Data starts this far into the first page, after the status.
const HEAD: u32 = 8;

// Control of each way.
const RESET: u8 = 1;
const RUN: u8 = 2;
const WANTED: u8 = 8;
const OVERRUN: u8 = 0x40;
const FLAG: u8 = 0x80;
/// Both sets of registers for sending are free.
const FREE: u8 = 0x60;

// The bits that its interrupts have.
const SENT_IRQ: u8 = 0x10;
const RECEIVED_IRQ: u8 = 0x20;

#[derive(Clone, Copy)]
pub enum Reg {
    Count(usize, usize),
    Send,
    Receive,
    /// The page that the next packet goes to.
    Head,
    /// The page that the Mac reads next.
    Tail,
}

#[derive(Default)]
pub struct Packets {
    send: u8,
    receive: u8,
    counts: [[u8; 2]; 2],
    /// The buffer that got a count last. Drivers use one, or both in turn.
    set: usize,
    head: u8,
    tail: u8,
}

impl Packets {
    pub fn register(a: u32) -> Option<Reg> {
        Some(match a {
            0x2044 | 0x2045 | 0x2054 | 0x2055 => Reg::Count((a >> 4) as usize - 0x204, a as usize & 1),
            0x1c20 => Reg::Send,
            0x2028 => Reg::Receive,
            0x2030 => Reg::Head,
            0x2034 => Reg::Tail,
            _ => return None,
        })
    }
    pub fn access(&mut self, reg: Reg, write: Option<u8>) -> u8 {
        let Some(v) = write else {
            return match reg {
                Reg::Count(set, i) => self.counts[set][i],
                Reg::Send if self.send & RUN == 0 => self.send | FREE,
                Reg::Send => self.send | FREE & !(0x20 << self.set),
                Reg::Receive => self.receive,
                Reg::Head => self.head,
                Reg::Tail => self.tail,
            };
        };
        match reg {
            Reg::Count(set, i) => {
                self.counts[set][i] = v;
                self.set = set;
            }
            Reg::Send => self.send = self.send & FLAG & !v | v & (RUN | WANTED),
            Reg::Receive => {
                self.receive = self.receive & (FLAG | OVERRUN) & !v | v & (RUN | WANTED);
                if v & RESET != 0 {
                    (self.head, self.tail, self.receive) = (0, 0, 0);
                }
            }
            Reg::Head => {}
            Reg::Tail => self.tail = v % PAGES,
        }
        0
    }
    pub fn irq(&self) -> u8 {
        let wants = |r: u8| r & FLAG != 0 && r & WANTED != 0;
        wants(self.send) as u8 * SENT_IRQ | wants(self.receive) as u8 * RECEIVED_IRQ
    }

    /// Move what can move. `place` tells where something from the base of
    /// AMIC's memory is in `memory`.
    pub fn go(&mut self, mace: &mut Mace, now: u64, place: impl Fn(u32) -> Option<usize>, memory: &mut [u8]) {
        if self.send & RUN != 0 && mace.can_send() {
            let count = u16::from_be_bytes(self.counts[self.set]) as u32;
            // Longer than any packet: the chip would stop by itself.
            let packet = (0..count.min(1518)).map(|i| place(SEND_BUFFERS[self.set] + i).map_or(0xff, |i| memory[i]));
            mace.send(packet.collect(), now);
            self.send = self.send & !RUN | FLAG;
        }
        while self.receive & RUN != 0 {
            // One page stays free, or a full ring would look like an empty one.
            let free = (self.tail as u32 + PAGES as u32 - self.head as u32 - 1) % PAGES as u32;
            let Some(n) = mace.next_length() else { break };
            let pages = (n as u32 + HEAD).div_ceil(PAGE);
            if pages > free {
                break;
            }
            let Some((status, data)) = mace.take() else { break };
            let head = [status[1], status[0], status[2], status[3], 0, 0, 0, 0];
            let start = self.head as u32 * PAGE;
            for (i, b) in head.into_iter().chain(data).enumerate() {
                if let Some(to) = place((start + i as u32) % (PAGES as u32 * PAGE)) {
                    memory[to] = b;
                }
            }
            self.head = ((self.head as u32 + pages) % PAGES as u32) as u8;
            self.receive |= FLAG;
        }
    }
}

state!(Packets { send, receive, counts, set, head, tail });
