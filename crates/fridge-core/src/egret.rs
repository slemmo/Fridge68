//! Egret, the small processor that has the keyboard, clock and parameter RAM
//! of the IIsi and other Macs from 1990 on.
//!
//! It trades packets with the Mac, a byte at a time through the shift register
//! of VIA1. Three lines on port B keep the two in step: `session` (PB3, low
//! while Egret has something to say), `full` (PB4, falls when the Mac has taken
//! a byte) and `system` (PB5, high during a transaction of the Mac). How long
//! Egret takes is not published; the times here are estimates.

use crate::adb::{Adb, Shift};
use crate::manager::{Helper, Manager, BYTE_TIME, MS};
use crate::rtc::Rtc;
use fridge_cpu::state;

/// An unasked packet that the Mac does not take is dropped after this.
const PATIENCE: u64 = 100 * MS;

const FULL: u8 = 0x10;
const SYSTEM: u8 = 0x20;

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
    manager: Manager,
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
            manager: Manager::default(),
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
        let at = self.manager.look(now);
        self.go(Doing::Idle, at);
    }

    fn next(&mut self, now: u64) {
        self.at += 1;
        if self.at < self.answer.len() {
            self.go(Doing::Give, now + BYTE_TIME);
        } else {
            self.idle(now);
        }
    }
    fn offer(&mut self, answer: Vec<u8>, now: u64) {
        self.session_high = false;
        (self.answer, self.at) = (answer, 0);
        self.go(Doing::Give, now + BYTE_TIME);
    }
}

impl Helper for Egret {
    fn new() -> Self {
        Self::default()
    }
    fn reset(&mut self) {
        *self = Self::default();
    }
    fn manager(&mut self) -> &mut Manager {
        &mut self.manager
    }
    fn manager_ref(&self) -> &Manager {
        &self.manager
    }
    fn deadline(&self) -> u64 {
        self.deadline
    }
    fn line_high(&self) -> bool {
        self.session_high
    }
    fn undriven(&self) -> u8 {
        0
    }
    fn set_lines(&mut self, port_b: u8, now: u64) {
        let was = std::mem::replace(&mut self.lines, port_b & (FULL | SYSTEM));
        let (rose, fell) = (self.lines & !was, was & !self.lines);
        match self.doing {
            Doing::Offered if rose & SYSTEM != 0 && self.at == 0 => self.next(now),
            Doing::Offered if fell & SYSTEM != 0 && self.at > 0 => self.idle(now),
            Doing::Offered if fell & FULL != 0 && self.at > 0 => self.next(now),
            Doing::Give if fell & SYSTEM != 0 && self.at > 0 => self.idle(now),
            Doing::Listen if fell & SYSTEM != 0 => {
                self.go(Doing::Work, now + Manager::work_time(&self.command));
            }
            _ => {}
        }
    }
    fn byte_ready(&mut self, now: u64) {
        if !matches!(self.doing, Doing::Listen | Doing::Take) {
            // Its command comes first; what we wanted to say is lost.
            self.session_high = true;
            self.command.clear();
        }
        self.go(Doing::Take, now + BYTE_TIME);
    }
    fn second(&mut self) {
        if self.manager.second() && self.doing == Doing::Idle {
            self.deadline = self.manager.next_poll;
        }
    }

    fn event(&mut self, now: u64, out: Option<u8>, adb: &mut Adb, rtc: &mut Rtc) -> Shift {
        self.deadline = u64::MAX;
        match self.doing {
            Doing::Idle => {
                match self.manager.unasked(now, adb, rtc) {
                    Some(packet) => self.offer(packet, now),
                    None => self.idle(now),
                }
                Shift::Nothing
            }
            Doing::Take => {
                if let Some(b) = out {
                    self.command.push(b);
                }
                self.go(Doing::Listen, u64::MAX);
                if self.lines & SYSTEM == 0 {
                    self.go(Doing::Work, now + MS / 2);
                }
                Shift::Out
            }
            Doing::Work => {
                let command = std::mem::take(&mut self.command);
                let answer = self.manager.run(&command, adb, rtc);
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
}

state!(
    enum Doing {
        Idle,
        Take,
        Listen,
        Work,
        Give,
        Offered,
    }
);
state!(Egret { doing, deadline, session_high, lines, command, answer, at, manager });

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
