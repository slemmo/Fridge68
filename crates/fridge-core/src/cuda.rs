//! Cuda, the successor of Egret in the LC 475, Quadra 605 and later Macs.
//!
//! It drives the shift register of VIA1 for both directions. Three lines on
//! port B keep the two in step: TREQ (PB3, low while Cuda has more to say),
//! BYTEACK (PB4, changes when the Mac is ready for another byte) and TIP (PB5,
//! low during a transaction). How long Cuda takes is not published; the times
//! here are estimates.

use crate::adb::{Adb, Shift};
use crate::manager::{Helper, Manager, BYTE_TIME};
use crate::rtc::Rtc;
use fridge_cpu::state;

const BYTEACK: u8 = 0x10;
const TIP: u8 = 0x20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Doing {
    Idle,
    /// Taking the byte in the shift register.
    Take,
    /// Between bytes of a command.
    Listen,
    Work,
    /// Putting byte `at` in the shift register. The first only gets attention.
    Give,
    /// Waiting for the Mac to be done with it.
    Offered,
    /// Both began at once. The Mac sees that and gives way.
    Collide,
    /// The Mac pulls BYTEACK alone: be quiet, and give a byte as a sign.
    Sync,
    Synced,
    /// One more byte after each transaction, to say that it is over.
    Farewell,
}

#[derive(Clone, Debug)]
pub struct Cuda {
    doing: Doing,
    deadline: u64,
    /// TREQ.
    quiet: bool,
    lines: u8,
    /// The Mac has put a byte in the shift register.
    loaded: bool,
    command: Vec<u8>,
    answer: Vec<u8>,
    at: usize,
    /// The answer has to be offered again.
    again: bool,
    manager: Manager,
}

impl Cuda {
    fn go(&mut self, doing: Doing, at: u64) {
        (self.doing, self.deadline) = (doing, at);
    }
    fn idle(&mut self, now: u64) {
        let at = self.manager.look(now);
        self.go(Doing::Idle, at);
    }
    fn offer(&mut self, now: u64) {
        (self.quiet, self.at, self.again) = (false, 0, false);
        self.go(Doing::Give, now + BYTE_TIME);
    }
    fn farewell(&mut self, now: u64) {
        self.quiet = true;
        self.go(Doing::Farewell, now + BYTE_TIME);
    }
}

impl Helper for Cuda {
    fn new() -> Self {
        Self {
            doing: Doing::Idle,
            deadline: u64::MAX,
            quiet: true,
            lines: BYTEACK | TIP,
            loaded: false,
            command: vec![],
            answer: vec![],
            at: 0,
            again: false,
            manager: Manager::cuda(),
        }
    }
    fn reset(&mut self) {
        let video = self.manager.video.take();
        *self = Self::new();
        self.manager.video = video;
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
        self.quiet
    }
    fn undriven(&self) -> u8 {
        BYTEACK | TIP
    }

    fn set_lines(&mut self, port_b: u8, now: u64) {
        let was = std::mem::replace(&mut self.lines, port_b & (BYTEACK | TIP));
        let changed = was ^ self.lines;
        if changed == 0 {
            return;
        }
        if self.lines & TIP != 0 {
            if changed & TIP != 0 {
                match self.doing {
                    Doing::Listen => self.go(Doing::Work, now + Manager::work_time(&self.command)),
                    Doing::Collide => {
                        self.again = true;
                        self.farewell(now);
                    }
                    _ => self.farewell(now),
                }
            } else if self.lines & BYTEACK == 0 {
                self.manager.quiet();
                (self.quiet, self.again) = (false, false);
                self.go(Doing::Sync, now + BYTE_TIME);
            } else if matches!(self.doing, Doing::Sync | Doing::Synced) {
                self.farewell(now);
            }
            return;
        }
        let begins = changed & TIP != 0;
        match self.doing {
            Doing::Give | Doing::Offered if begins && self.loaded => self.go(Doing::Collide, now + BYTE_TIME),
            _ if begins && self.loaded => {
                self.quiet = true;
                self.command.clear();
                self.go(Doing::Take, now + BYTE_TIME);
            }
            Doing::Listen if self.loaded => self.go(Doing::Take, now + BYTE_TIME),
            Doing::Offered if self.at + 1 < self.answer.len() && (self.at == 0) == begins => {
                self.at += 1;
                self.go(Doing::Give, now + BYTE_TIME);
            }
            _ => {}
        }
    }
    fn byte_ready(&mut self, _now: u64) {
        self.loaded = true;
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
                    Some(packet) => {
                        self.answer = packet;
                        self.offer(now);
                    }
                    None => self.idle(now),
                }
                Shift::Nothing
            }
            Doing::Take => {
                self.loaded = false;
                self.command.extend(out);
                self.doing = Doing::Listen;
                Shift::Out
            }
            Doing::Collide => {
                self.loaded = false;
                Shift::Out
            }
            Doing::Work => {
                let command = std::mem::take(&mut self.command);
                self.answer = self.manager.run(&command, adb, rtc);
                self.offer(now);
                Shift::Nothing
            }
            Doing::Give => {
                self.quiet = self.at + 1 == self.answer.len();
                self.doing = Doing::Offered;
                Shift::In(self.answer[self.at])
            }
            Doing::Sync => {
                self.doing = Doing::Synced;
                Shift::In(0)
            }
            Doing::Farewell => {
                if self.again {
                    self.offer(now + BYTE_TIME);
                } else {
                    self.idle(now + BYTE_TIME);
                }
                Shift::In(0)
            }
            Doing::Listen | Doing::Offered | Doing::Synced => Shift::Nothing,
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
        Collide,
        Sync,
        Synced,
        Farewell,
    }
);
state!(Cuda { doing, deadline, quiet, lines, loaded, command, answer, at, again, manager });

#[cfg(test)]
mod tests {
    use super::*;

    struct Mac {
        cuda: Cuda,
        adb: Adb,
        rtc: Rtc,
        now: u64,
    }
    impl Mac {
        /// Wait for the shift register.
        fn wait(&mut self, out: Option<u8>) -> u8 {
            loop {
                self.now = self.cuda.deadline;
                assert_ne!(self.now, u64::MAX, "Cuda is silent while it does {:?}", self.cuda.doing);
                match self.cuda.event(self.now, out, &mut self.adb, &mut self.rtc) {
                    Shift::Nothing => {}
                    Shift::Out => return 0,
                    Shift::In(b) => return b,
                }
            }
        }
        fn send(&mut self, packet: &[u8]) {
            for (i, &b) in packet.iter().enumerate() {
                self.cuda.byte_ready(self.now);
                self.cuda.set_lines(if i % 2 == 0 { BYTEACK } else { 0 }, self.now);
                self.wait(Some(b));
            }
        }
        fn idle_lines(&mut self) {
            self.cuda.set_lines(TIP | BYTEACK, self.now);
        }
        fn receive(&mut self) -> Vec<u8> {
            self.wait(None);
            assert!(!self.cuda.line_high());
            let mut got = vec![];
            let mut ack = BYTEACK;
            loop {
                self.cuda.set_lines(ack, self.now);
                got.push(self.wait(None));
                if self.cuda.line_high() {
                    break;
                }
                ack ^= BYTEACK;
            }
            self.idle_lines();
            self.wait(None);
            assert!(self.cuda.line_high());
            got
        }
        fn talk(&mut self, packet: &[u8]) -> Vec<u8> {
            self.send(packet);
            self.idle_lines();
            self.receive()
        }
    }

    #[test]
    fn packets() {
        let mut m = Mac { cuda: Cuda::new(), adb: Adb::default(), rtc: Rtc::default(), now: 0 };
        // The sync cycle.
        m.cuda.set_lines(TIP, 0);
        m.wait(None);
        assert!(!m.cuda.line_high());
        m.idle_lines();
        assert!(m.cuda.line_high());
        m.wait(None);

        assert_eq!(m.talk(&[1, 9, 1, 2, 3, 4]), [1, 0, 9]);
        assert_eq!(m.talk(&[1, 3]), [1, 0, 3, 1, 2, 3, 4]);
        assert_eq!(m.talk(&[0, 0x2f]), [0, 0, 0x2f, 0x62, 2]);
        assert_eq!(m.talk(&[1, 0x0f]), [2, 2, 1, 0x0f]);

        // A tick at the moment when the Mac wants to say something.
        assert_eq!(m.talk(&[1, 0x1b, 3]), [1, 0, 0x1b]);
        m.cuda.second();
        m.wait(None);
        assert!(!m.cuda.line_high());
        m.send(&[1]);
        assert!(!m.cuda.line_high(), "the Mac must notice");
        m.idle_lines();
        m.wait(None);
        assert_eq!(m.receive(), [1, 0, 3, 1, 2, 3, 4]);
        assert_eq!(m.talk(&[1, 0]), [1, 0, 0]);
    }
}
