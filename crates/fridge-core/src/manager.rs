//! What Egret and Cuda have in common: the small processor beside the big one
//! that has the keyboard, clock, parameter RAM and power switch, and the
//! packets in which it is spoken to. They differ in how bytes cross VIA1.

use crate::adb::{Adb, Shift};
use crate::rtc::Rtc;
use crate::video_in::VideoIn;
use fridge_cpu::state;

/// 7.8336 MHz clocks.
pub const MS: u64 = 7834;
pub const BYTE_TIME: u64 = MS / 10;
const COMMAND_TIME: u64 = MS / 2;
const ADB_TIME: u64 = 3 * MS;
const POLL_TIME: u64 = 11 * MS;

const ADB: u8 = 0;
const PSEUDO: u8 = 1;
const ERROR: u8 = 2;
const TICK: u8 = 3;

const NO_ANSWER: u8 = 2;
const FROM_POLL: u8 = 0x40;

/// A processor that talks through the shift register of VIA1.
pub trait Helper: Send + fridge_cpu::state::State {
    fn new() -> Self
    where
        Self: Sized;
    fn reset(&mut self);
    fn manager(&mut self) -> &mut Manager;
    fn manager_ref(&self) -> &Manager;
    /// When `event` wants to be called.
    fn deadline(&self) -> u64;
    /// The line to VIA1 PB3; false is asserted.
    fn line_high(&self) -> bool;
    /// How the lines from the Mac read when it does not drive them.
    fn undriven(&self) -> u8;
    /// Port B as the Mac drives it.
    fn set_lines(&mut self, port_b: u8, now: u64);
    /// The Mac put a byte in the shift register, to be clocked out.
    fn byte_ready(&mut self, now: u64);
    fn second(&mut self);
    /// The deadline has passed. `out` is the shift register if the VIA is
    /// sending.
    fn event(&mut self, now: u64, out: Option<u8>, adb: &mut Adb, rtc: &mut Rtc) -> Shift;
}

#[derive(Clone, Debug, Default)]
pub struct Manager {
    /// Cuda has another set of commands.
    cuda: bool,
    polling: bool,
    pub next_poll: u64,
    /// 0 is off; 3 sends the time along on a Cuda.
    ticking: u8,
    tick_due: bool,
    pub powered_off: bool,
    /// The Mac asked to be started again.
    pub restart: bool,
    /// The chips on its two-wire bus.
    pub video: Option<Box<VideoIn>>,
}

impl Manager {
    pub fn cuda() -> Self {
        Self { cuda: true, ..Self::default() }
    }
    /// Stop everything that comes unasked.
    pub fn quiet(&mut self) {
        (self.polling, self.ticking, self.tick_due) = (false, 0, false);
    }
    /// When to look for something to say, if nothing else goes on.
    pub fn look(&mut self, now: u64) -> u64 {
        self.next_poll = self.next_poll.max(now + BYTE_TIME);
        if self.polling || self.tick_due {
            self.next_poll
        } else {
            u64::MAX
        }
    }
    /// True if that is news.
    pub fn second(&mut self) -> bool {
        self.tick_due |= self.ticking != 0;
        self.ticking != 0
    }
    pub fn work_time(packet: &[u8]) -> u64 {
        if packet.first() == Some(&ADB) {
            ADB_TIME
        } else {
            COMMAND_TIME
        }
    }
    /// A packet that nobody asked for.
    pub fn unasked(&mut self, now: u64, adb: &mut Adb, rtc: &Rtc) -> Option<Vec<u8>> {
        self.next_poll = now + POLL_TIME;
        if std::mem::take(&mut self.tick_due) {
            if self.cuda && self.ticking == 3 {
                return Some([&[0, PSEUDO, 0, 3][..], &rtc.seconds.to_be_bytes()].concat());
            }
            return Some(vec![0, TICK]);
        }
        if !self.polling {
            return None;
        }
        adb.poll().map(|(command, data)| [vec![0, ADB, FROM_POLL, command], data].concat())
    }
    /// Do what a packet asks, and make the answer.
    pub fn run(&mut self, packet: &[u8], adb: &mut Adb, rtc: &mut Rtc) -> Vec<u8> {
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
            // Power switches, wakening and the list of devices to poll.
            0x0b | 0x0d | 0x12 | 0x13 | 0x19 | 0x21 | 0x23 | 0x24 if self.cuda => {}
            0x10 if self.cuda => answer.push(0),
            0x1a if self.cuda => answer.extend([0, 0x0c]),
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
            0x07 => answer.extend((word(0) & 255..256).map(|a| rtc.pram[a])),
            0x0c => {
                for (a, &v) in (word(0) & 255..256).zip(data.iter().skip(2)) {
                    rtc.pram[a] = v;
                }
            }
            0x0a => self.powered_off = true,
            0x0f if !self.cuda => answer.extend([0, 0]),
            0x11 => {
                self.quiet();
                self.restart = true;
            }
            0x16 => answer.push(11),
            0x1b => self.ticking = data.first().copied().unwrap_or(1),
            0x22 => match self.video.as_mut().and_then(|v| v.message(data)) {
                Some(read) => answer.extend(read),
                None => return vec![0, ERROR, 5, kind, command],
            },
            _ => return vec![0, ERROR, 2, kind, command],
        }
        answer
    }
}

state!(Manager { cuda, polling, next_poll, ticking, tick_due, powered_off, restart; part video });
