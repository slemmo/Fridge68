//! Egret, the small processor that has the keyboard, clock and parameter RAM
//! of the IIsi and other Macs from 1990 on.
//!
//! It trades packets with the Mac, a byte at a time through the shift register
//! of VIA1. Three lines on port B keep the two in step: `session` (PB3, low
//! while Egret has something to say), `full` (PB4, falls when the Mac has taken
//! a byte) and `system` (PB5, high during a transaction of the Mac). How long
//! Egret takes is not published; the times here are estimates.

use crate::adb::{Adb, Shift};
use crate::rtc::Rtc;

/// 7.8336 MHz clocks.
const MS: u64 = 7834;
const BYTE_TIME: u64 = MS / 10;
const COMMAND_TIME: u64 = MS / 2;
const ADB_TIME: u64 = 3 * MS;
const POLL_TIME: u64 = 11 * MS;
/// An unasked packet that the Mac does not take is dropped after this.
const PATIENCE: u64 = 100 * MS;

const FULL: u8 = 0x10;
const SYSTEM: u8 = 0x20;

const ADB: u8 = 0;
const PSEUDO: u8 = 1;
const ERROR: u8 = 2;
const TICK: u8 = 3;

const NO_ANSWER: u8 = 2;
const FROM_POLL: u8 = 0x40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Doing {
    Idle,
    /// Taking the byte in the shift register.
    Take,
    /// Between bytes of a command.
    Listen,
    Work,
    /// Putting byte `at` in the shift register.
    Give,
    /// Waiting for the Mac to be done with it.
    Offered,
}

#[derive(Clone, Debug)]
pub struct Egret {
    doing: Doing,
    pub deadline: u64,
    /// The line to VIA1 PB3; false is asserted.
    pub session_high: bool,
    lines: u8,
    command: Vec<u8>,
    answer: Vec<u8>,
    at: usize,
    polling: bool,
    next_poll: u64,
    ticking: bool,
    tick_due: bool,
    pub powered_off: bool,
}

impl Default for Egret {
    fn default() -> Self {
        Self {
            doing: Doing::Idle,
            deadline: u64::MAX,
            session_high: true,
            lines: 0,
            command: vec![],
            answer: vec![],
            at: 0,
            polling: false,
            next_poll: 0,
            ticking: false,
            tick_due: false,
            powered_off: false,
        }
    }
}

impl Egret {
    fn go(&mut self, doing: Doing, at: u64) {
        (self.doing, self.deadline) = (doing, at);
    }
    fn idle(&mut self, now: u64) {
        self.session_high = true;
        self.command.clear();
        self.next_poll = self.next_poll.max(now + BYTE_TIME);
        self.go(Doing::Idle, if self.polling || self.tick_due { self.next_poll } else { u64::MAX });
    }

    /// Port B as the Mac drives it.
    pub fn set_lines(&mut self, port_b: u8, now: u64) {
        let was = std::mem::replace(&mut self.lines, port_b & (FULL | SYSTEM));
        let (rose, fell) = (self.lines & !was, was & !self.lines);
        match self.doing {
            Doing::Offered if rose & SYSTEM != 0 && self.at == 0 => self.next(now),
            Doing::Offered if fell & SYSTEM != 0 && self.at > 0 => self.idle(now),
            Doing::Offered if fell & FULL != 0 && self.at > 0 => self.next(now),
            Doing::Give if fell & SYSTEM != 0 && self.at > 0 => self.idle(now),
            Doing::Listen if fell & SYSTEM != 0 => {
                let adb = self.command.first() == Some(&ADB);
                self.go(Doing::Work, now + if adb { ADB_TIME } else { COMMAND_TIME });
            }
            _ => {}
        }
    }
    fn next(&mut self, now: u64) {
        self.at += 1;
        if self.at < self.answer.len() {
            self.go(Doing::Give, now + BYTE_TIME);
        } else {
            self.idle(now);
        }
    }
    /// The Mac put a byte in the shift register, to be clocked out.
    pub fn byte_ready(&mut self, now: u64) {
        if !matches!(self.doing, Doing::Listen | Doing::Take) {
            // Its command comes first; what we wanted to say is lost.
            self.session_high = true;
            self.command.clear();
        }
        self.go(Doing::Take, now + BYTE_TIME);
    }
    pub fn second(&mut self) {
        if self.ticking {
            self.tick_due = true;
            if self.doing == Doing::Idle {
                self.deadline = self.next_poll;
            }
        }
    }

    /// The deadline has passed. `out` is the shift register if the VIA is
    /// sending.
    pub fn event(&mut self, now: u64, out: Option<u8>, adb: &mut Adb, rtc: &mut Rtc) -> Shift {
        self.deadline = u64::MAX;
        match self.doing {
            Doing::Idle => {
                self.next_poll = now + POLL_TIME;
                if std::mem::take(&mut self.tick_due) {
                    self.offer(vec![0, TICK], now);
                } else if let Some((command, data)) = adb.poll().filter(|_| self.polling) {
                    self.offer([vec![0, ADB, FROM_POLL, command], data].concat(), now);
                } else {
                    self.idle(now);
                }
                Shift::Nothing
            }
            Doing::Take => {
                if let Some(b) = out {
                    self.command.push(b);
                }
                self.go(Doing::Listen, u64::MAX);
                if self.lines & SYSTEM == 0 {
                    self.go(Doing::Work, now + COMMAND_TIME);
                }
                Shift::Out
            }
            Doing::Work => {
                let command = std::mem::take(&mut self.command);
                let answer = self.run(&command, adb, rtc);
                self.offer(answer, now);
                Shift::Nothing
            }
            Doing::Give => {
                self.session_high = self.at + 1 == self.answer.len();
                self.go(Doing::Offered, if self.at == 0 { now + PATIENCE } else { u64::MAX });
                Shift::In(self.answer[self.at])
            }
            Doing::Offered => {
                self.idle(now);
                Shift::Nothing
            }
            Doing::Listen => Shift::Nothing,
        }
    }
    fn offer(&mut self, answer: Vec<u8>, now: u64) {
        self.session_high = false;
        (self.answer, self.at) = (answer, 0);
        self.go(Doing::Give, now + BYTE_TIME);
    }

    fn run(&mut self, packet: &[u8], adb: &mut Adb, rtc: &mut Rtc) -> Vec<u8> {
        let (&kind, rest) = packet.split_first().unwrap_or((&ERROR, &[]));
        let (&command, data) = rest.split_first().unwrap_or((&0, &[]));
        let word = |i: usize| {
            (data.get(i).copied().unwrap_or(0) as usize) << 8 | data.get(i + 1).copied().unwrap_or(0) as usize
        };
        let mut answer = vec![0, kind, 0, command];
        if kind == ADB {
            let reply = adb.transact(command, data);
            if reply.is_empty() && command >> 2 & 3 == 3 {
                answer[2] |= NO_ANSWER;
            }
            answer.extend(reply);
            return answer;
        }
        if kind != PSEUDO {
            return vec![0, ERROR, 1, kind, command];
        }
        let on = data.first().is_none_or(|&v| v != 0);
        match command {
            0x00 | 0x0e | 0x14 => {}
            0x01 => {
                self.polling = on;
                self.next_poll = 0;
            }
            // Its own memory, with parameter RAM at $100.
            0x02 => answer.extend((word(0)..word(0) + 256).map(|a| if a >> 8 == 1 { rtc.pram[a & 255] } else { 0 })),
            0x08 => {
                for (a, &v) in (word(0)..).zip(data.iter().skip(2)).filter(|(a, _)| a >> 8 == 1) {
                    rtc.pram[a & 255] = v;
                }
            }
            0x03 => answer.extend(rtc.seconds.to_be_bytes()),
            0x09 => rtc.seconds = (word(0) as u32) << 16 | word(2) as u32,
            0x07 => answer.extend((word(0)..256).map(|a| rtc.pram[a])),
            0x0c => {
                for (a, &v) in (word(0)..256).zip(data.iter().skip(2)) {
                    rtc.pram[a] = v;
                }
            }
            0x0a => self.powered_off = true,
            0x0f => answer.extend([0, 0]),
            0x11 => (self.polling, self.ticking) = (false, false),
            0x16 => answer.push(11),
            0x1b => self.ticking = on,
            _ => return vec![0, ERROR, 2, kind, command],
        }
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Send a packet as the ROM does, and take the answer.
    fn talk(e: &mut Egret, adb: &mut Adb, rtc: &mut Rtc, packet: &[u8]) -> Vec<u8> {
        let mut now = 0;
        e.set_lines(SYSTEM, now);
        for &b in packet {
            e.byte_ready(now);
            now = e.deadline;
            assert_eq!(e.event(now, Some(b), adb, rtc), Shift::Out);
        }
        e.set_lines(0, now);
        let mut got = vec![];
        loop {
            while e.deadline != u64::MAX && e.doing != Doing::Offered {
                now = e.deadline;
                if let Shift::In(b) = e.event(now, None, adb, rtc) {
                    got.push(b);
                }
            }
            if e.session_high {
                e.set_lines(0, now);
                return got;
            }
            if got.len() > 1 {
                e.set_lines(SYSTEM | FULL, now);
            }
            e.set_lines(SYSTEM, now);
        }
    }

    #[test]
    fn packets() {
        let (mut e, mut a, mut r) = (Egret::default(), Adb::default(), Rtc::default());
        assert_eq!(talk(&mut e, &mut a, &mut r, &[1, 9, 1, 2, 3, 4]), [0, 1, 0, 9]);
        assert_eq!(talk(&mut e, &mut a, &mut r, &[1, 3]), [0, 1, 0, 3, 1, 2, 3, 4]);
        assert_eq!(talk(&mut e, &mut a, &mut r, &[1, 8, 1, 0x10, 7, 8]), [0, 1, 0, 8]);
        assert_eq!(talk(&mut e, &mut a, &mut r, &[1, 7, 0, 0x10])[..6], [0, 1, 0, 7, 7, 8]);
        assert_eq!(talk(&mut e, &mut a, &mut r, &[0, 0x2f]), [0, 0, 0, 0x2f, 0x62, 2]);
        assert_eq!(talk(&mut e, &mut a, &mut r, &[0, 0x5f]), [0, 0, 2, 0x5f]);
        assert_eq!(talk(&mut e, &mut a, &mut r, &[1, 0x77]), [0, 2, 2, 1, 0x77]);
    }
}
