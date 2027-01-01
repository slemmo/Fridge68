//! Macintosh Plus keyboard (M0110A). The Mac sends a command byte through the
//! VIA shift register, the keyboard answers with one byte.

use fridge_cpu::state;
use std::collections::VecDeque;

/// CPU clocks per millisecond.
const MS: u64 = 7834;
/// 8 clocks of 400 us, plus the time the keyboard takes to notice.
const COMMAND_TIME: u64 = 33 * MS / 10;
/// 8 clocks of 330 us, plus turnaround.
const REPLY_TIME: u64 = 36 * MS / 10;
const INQUIRY_TIMEOUT: u64 = 250 * MS;

const NULL: u8 = 0x7b;

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Idle,
    Receiving,
    /// An Inquiry waits for a key until the deadline.
    Waiting,
    Sending(u8),
}

#[derive(Clone, Debug)]
pub struct Keyboard {
    state: State,
    queue: VecDeque<u8>,
    /// When `event` must be called, or MAX.
    pub deadline: u64,
    down: [bool; 128],
}

impl Default for Keyboard {
    fn default() -> Self {
        Self { state: State::Idle, queue: VecDeque::new(), deadline: u64::MAX, down: [false; 128] }
    }
}

/// What the wire did at a deadline.
#[derive(Debug, PartialEq)]
pub enum Wire {
    Nothing,
    /// The command byte has been clocked out of the VIA.
    TakeCommand,
    /// A reply byte has been clocked in.
    Deliver(u8),
}

impl Keyboard {
    /// The Mac loaded the shift register in send mode.
    pub fn command_started(&mut self, now: u64) {
        self.state = State::Receiving;
        self.deadline = now + COMMAND_TIME;
    }

    pub fn event(&mut self, now: u64, mac_listening: bool) -> Wire {
        self.deadline = u64::MAX;
        match self.state {
            State::Idle => Wire::Nothing,
            State::Receiving => Wire::TakeCommand,
            State::Waiting => {
                self.send(now, NULL);
                Wire::Nothing
            }
            State::Sending(_) if !mac_listening => {
                self.deadline = now + MS;
                Wire::Nothing
            }
            State::Sending(b) => {
                self.state = State::Idle;
                Wire::Deliver(b)
            }
        }
    }
    fn send(&mut self, now: u64, b: u8) {
        self.state = State::Sending(b);
        self.deadline = now + REPLY_TIME;
    }

    pub fn command(&mut self, now: u64, c: u8) {
        self.state = State::Idle;
        match c {
            0x10 => match self.queue.pop_front() {
                Some(b) => self.send(now, b),
                None => {
                    self.state = State::Waiting;
                    self.deadline = now + INQUIRY_TIMEOUT;
                }
            },
            0x14 => {
                let b = self.queue.pop_front().unwrap_or(NULL);
                self.send(now, b);
            }
            0x16 => {
                self.queue.clear();
                self.send(now, 0x0b); // M0110A
            }
            0x36 => self.send(now, 0x7d),
            _ => {}
        }
    }

    /// A key changed. `code` is a Mac virtual key code (as on later Macs and
    /// in macOS); codes the Plus keyboard lacks are ignored.
    pub fn key(&mut self, now: u64, code: u8, down: bool) {
        let Some((prefix, raw)) = plus_code(code) else { return };
        let code = code as usize & 127;
        if self.down[code] == down {
            return;
        }
        self.down[code] = down;
        let up = if down { 0 } else { 0x80 };
        match prefix {
            Prefix::None => {}
            Prefix::Keypad => self.queue.push_back(0x79),
            Prefix::ShiftKeypad => self.queue.extend([0x71 | up, 0x79]),
        }
        self.queue.push_back(raw | up);
        if self.state == State::Waiting {
            let b = self.queue.pop_front().unwrap();
            self.send(now, b);
        }
    }
    pub fn release_all(&mut self, now: u64) {
        for c in 0..128 {
            if self.down[c] {
                self.key(now, c as u8, false);
            }
        }
    }
}

enum Prefix {
    None,
    Keypad,
    ShiftKeypad,
}

fn plus_code(v: u8) -> Option<(Prefix, u8)> {
    use Prefix::*;
    Some(match v {
        0x00..=0x33 | 0x37..=0x3a if v != 0x34 => (None, v << 1 | 1),
        // Right-hand modifiers: the Plus reports both as the same key.
        0x36 => (None, 0x6f),
        0x3c => (None, 0x71),
        0x3d => (None, 0x75),
        0x7b => (Keypad, 0x0d),
        0x7c => (Keypad, 0x05),
        0x7d => (Keypad, 0x11),
        0x7e => (Keypad, 0x1b),
        0x43 => (ShiftKeypad, 0x05),
        0x45 => (ShiftKeypad, 0x0d),
        0x4b => (ShiftKeypad, 0x1b),
        0x51 => (ShiftKeypad, 0x11),
        0x41 | 0x47 | 0x4c | 0x4e | 0x52..=0x59 | 0x5b | 0x5c => (Keypad, (v - 0x40) << 1 | 1),
        _ => return Option::None,
    })
}

state!(
    enum State {
        Idle,
        Receiving,
        Waiting,
        Sending(x),
    }
);
state!(Keyboard { state, queue, deadline, down });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inquiry_waits_for_a_key() {
        let mut k = Keyboard::default();
        k.command_started(0);
        assert_eq!(k.event(k.deadline, true), Wire::TakeCommand);
        k.command(100, 0x10);
        assert_eq!(k.deadline, 100 + INQUIRY_TIMEOUT);
        k.key(5000, 0, true);
        assert_eq!(k.deadline, 5000 + REPLY_TIME);
        assert_eq!(k.event(k.deadline, false), Wire::Nothing, "holds until the Mac listens");
        assert_eq!(k.event(k.deadline, true), Wire::Deliver(0x01));
    }

    #[test]
    fn documented_codes() {
        let raw = |v| plus_code(v).map(|(_, r)| r);
        assert_eq!(raw(0x24), Some(0x49)); // Return
        assert_eq!(raw(0x37), Some(0x6f)); // Command
        assert_eq!(raw(0x52), Some(0x25)); // Keypad 0
        assert_eq!(raw(0x5c), Some(0x39)); // Keypad 9
        assert_eq!(raw(0x35), None); // no Escape key
    }
}
