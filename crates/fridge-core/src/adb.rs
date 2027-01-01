//! Apple Desktop Bus: the transceiver between VIA1 and the bus, with a
//! keyboard at address 2 and a mouse at address 3.
//!
//! The Mac steers the transceiver with two state lines and trades bytes through
//! the VIA's shift register. How long the transceiver takes is not published;
//! the times here are estimates. The interval of the automatic poll is.
use fridge_cpu::state;

/// 7.8336 MHz clocks.
const MS: u64 = 7834;
const COMMAND_TIME: u64 = 2 * MS;
const BYTE_TIME: u64 = 2 * MS / 5;
const POLL_TIME: u64 = 11 * MS;

/// What the VIA should see when a step ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shift {
    Nothing,
    /// The Mac's byte has been taken.
    Out,
    In(u8),
}

#[derive(Clone, Debug)]
struct Device {
    address: u8,
    home: u8,
    handler: u8,
    service: bool,
}
impl Device {
    fn new(address: u8, handler: u8) -> Self {
        Self { address, home: address, handler, service: true }
    }
    fn reset(&mut self) {
        self.address = self.home;
        self.service = true;
    }
    fn register3(&self) -> Vec<u8> {
        vec![0x40 | (self.service as u8) << 5 | self.address, self.handler]
    }
    fn listen3(&mut self, v: [u8; 2]) {
        match v[1] {
            0 => {
                self.service = v[0] & 0x20 != 0;
                self.address = v[0] & 15;
            }
            0xfe => self.address = v[0] & 15,
            0xfd | 0xff => {}
            h if h == self.handler => {}
            _ => {} // handlers this device does not have
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Doing {
    Nothing,
    Command,
    Byte,
    Poll,
}

#[derive(Clone, Debug)]
pub struct Adb {
    state: u8,
    doing: Doing,
    pub deadline: u64,
    /// The line to VIA1 PB3; false is asserted.
    pub int_high: bool,

    command: u8,
    last_talk: Option<u8>,
    /// The automatic poll found something the Mac has not fetched yet.
    pending: bool,
    reply: Vec<u8>,
    at: usize,
    heard: Vec<u8>,

    keyboard: Device,
    mouse: Device,
    keys: std::collections::VecDeque<u8>,
    down: [bool; 128],
    motion: [i32; 2],
    button: bool,
    button_sent: bool,
}

impl Default for Adb {
    fn default() -> Self {
        Self {
            state: 3,
            doing: Doing::Nothing,
            deadline: u64::MAX,
            int_high: true,
            command: 0,
            last_talk: None,
            pending: false,
            reply: vec![],
            at: 0,
            heard: vec![],
            keyboard: Device::new(2, 2),
            mouse: Device::new(3, 1),
            keys: Default::default(),
            down: [false; 128],
            motion: [0; 2],
            button: false,
            button_sent: false,
        }
    }
}

impl Adb {
    /// ST1 and ST0 as driven by the VIA.
    pub fn set_state(&mut self, state: u8, now: u64) {
        if state == self.state {
            return;
        }
        self.state = state;
        (self.doing, self.deadline) = match state {
            0 => (Doing::Command, now + COMMAND_TIME),
            3 => {
                self.int_high = true;
                self.pending = false;
                match self.last_talk {
                    Some(_) => (Doing::Poll, now + POLL_TIME),
                    None => (Doing::Nothing, u64::MAX),
                }
            }
            _ => (Doing::Byte, now + BYTE_TIME),
        };
    }

    /// The deadline has passed. `out` is the shift register if the VIA is
    /// sending.
    pub fn event(&mut self, now: u64, out: Option<u8>) -> Shift {
        self.deadline = u64::MAX;
        match std::mem::replace(&mut self.doing, Doing::Nothing) {
            Doing::Nothing => Shift::Nothing,
            Doing::Command => {
                // If a poll result is waiting, the Mac gets that instead, and
                // sends its command again later.
                self.int_high = !self.pending;
                if !std::mem::take(&mut self.pending) {
                    if let Some(c) = out {
                        self.run(c);
                    }
                }
                Shift::Out
            }
            Doing::Poll => {
                // After a service request the Mac sends a Talk and goes idle
                // at once: it expects that answer here.
                if self.at != 0 || self.reply.is_empty() {
                    self.start_talk(self.last_talk.unwrap_or(0x3c));
                }
                if self.reply.is_empty() && !self.service_request() {
                    (self.doing, self.deadline) = (Doing::Poll, now + POLL_TIME);
                    return Shift::Nothing;
                }
                self.pending = true;
                self.int_high = false;
                Shift::In(self.command)
            }
            Doing::Byte => {
                self.pending = false;
                let i = self.at;
                self.at += 1;
                if let Some(b) = out {
                    self.int_high = true;
                    self.heard.push(b);
                    if self.heard.len() == 2 {
                        self.listen([self.heard[0], self.heard[1]]);
                    }
                    return Shift::Out;
                }
                // Low means: no answer, service request, end of the data.
                self.int_high = match i {
                    0 => !self.reply.is_empty(),
                    1 => !self.service_request(),
                    _ => i < self.reply.len(),
                };
                Shift::In(self.reply.get(i).copied().unwrap_or(0xff))
            }
        }
    }

    fn run(&mut self, c: u8) {
        self.start_talk(c);
        let device = c >> 4;
        match c >> 2 & 3 {
            0 => {
                self.keyboard.reset();
                self.mouse.reset();
                self.flush(true, true);
            }
            1 => self.flush(device == self.keyboard.address, device == self.mouse.address),
            3 => self.last_talk = Some(c),
            _ => {}
        }
    }
    /// Take in a command, and the answer if it is a Talk.
    fn start_talk(&mut self, c: u8) {
        self.command = c;
        self.at = 0;
        self.heard.clear();
        self.reply.clear();
        if c >> 2 & 3 != 3 {
            return;
        }
        let device = c >> 4;
        if device == self.keyboard.address {
            self.reply = match c & 3 {
                0 if !self.keys.is_empty() => {
                    let first = self.keys.pop_front().unwrap();
                    vec![first, self.keys.pop_front().unwrap_or(0xff)]
                }
                2 => self.modifiers(),
                3 => self.keyboard.register3(),
                _ => vec![],
            };
        } else if device == self.mouse.address {
            self.reply = match c & 3 {
                0 if self.mouse_ready() => {
                    let mut part = |axis: usize| {
                        let d = self.motion[axis].clamp(-64, 63);
                        self.motion[axis] -= d;
                        d as u8 & 0x7f
                    };
                    let (y, x) = (part(1), part(0));
                    self.button_sent = self.button;
                    vec![(!self.button as u8) << 7 | y, 0x80 | x]
                }
                3 => self.mouse.register3(),
                _ => vec![],
            };
        }
    }
    fn listen(&mut self, v: [u8; 2]) {
        if self.command >> 2 & 3 != 2 || self.command & 3 != 3 {
            return;
        }
        let a = self.command >> 4;
        if a == self.keyboard.address {
            self.keyboard.listen3(v);
        } else if a == self.mouse.address {
            self.mouse.listen3(v);
        }
    }
    /// A whole command at once, for a Mac that leaves the bus to a processor of
    /// its own. Returns what the device answers.
    pub fn transact(&mut self, c: u8, data: &[u8]) -> Vec<u8> {
        self.run(c);
        if let Some(v) = data.first_chunk() {
            self.listen(*v);
        }
        std::mem::take(&mut self.reply)
    }
    /// Ask whichever device has something to say.
    pub fn poll(&mut self) -> Option<(u8, Vec<u8>)> {
        let device = match self.keys.is_empty() {
            false => self.keyboard.address,
            true if self.mouse_ready() => self.mouse.address,
            true => return None,
        };
        let c = device << 4 | 12;
        self.start_talk(c);
        Some((c, std::mem::take(&mut self.reply)))
    }
    fn flush(&mut self, keyboard: bool, mouse: bool) {
        if keyboard {
            // Keys still held down are reported again.
            self.keys.clear();
            self.keys.extend((0..128).filter(|&c| self.down[c as usize]));
        }
        if mouse {
            self.motion = [0; 2];
            self.button_sent = self.button;
        }
    }
    fn mouse_ready(&self) -> bool {
        self.motion != [0; 2] || self.button != self.button_sent
    }
    /// A device other than the one being talked to has something to say.
    fn service_request(&self) -> bool {
        let a = self.command >> 4;
        (a != self.keyboard.address && self.keyboard.service && !self.keys.is_empty())
            || (a != self.mouse.address && self.mouse.service && self.mouse_ready())
    }
    fn modifiers(&self) -> Vec<u8> {
        let up = |codes: &[usize]| !codes.iter().any(|&c| self.down[c]) as u16;
        let v = up(&[0x33]) << 14
            | up(&[0x39]) << 13
            | up(&[0x7f]) << 12
            | up(&[0x36, 0x7d]) << 11
            | up(&[0x38, 0x7b]) << 10
            | up(&[0x3a, 0x7c]) << 9
            | up(&[0x37]) << 8
            | up(&[0x47]) << 7
            | 0x807f;
        v.to_be_bytes().to_vec()
    }

    // ---- the host's side ----------------------------------------------------------

    /// `code` is a Mac virtual key code.
    pub fn key(&mut self, code: u8, down: bool) {
        let c = raw_code(code & 0x7f);
        if std::mem::replace(&mut self.down[c as usize], down) != down {
            self.keys.push_back(c | (!down as u8) << 7);
        }
    }
    pub fn release_all(&mut self) {
        for c in 0..128 {
            if std::mem::take(&mut self.down[c]) {
                self.keys.push_back(c as u8 | 0x80);
            }
        }
        self.button = false;
    }
    pub fn move_mouse(&mut self, dx: i32, dy: i32) {
        self.motion[0] += dx;
        self.motion[1] += dy;
    }
    pub fn set_button(&mut self, down: bool) {
        self.button = down;
    }
    /// Input the Mac has not fetched yet.
    pub fn busy(&self) -> bool {
        self.mouse_ready() || !self.keys.is_empty()
    }
}

/// The keyboard numbers a few keys differently from the system.
fn raw_code(v: u8) -> u8 {
    match v {
        0x3b => 0x36, // control
        0x3c => 0x7b, // right shift
        0x3d => 0x7c, // right option
        0x3e => 0x7d, // right control
        0x36 => 0x37, // right command
        0x7b => 0x3b, // arrows: left, right, down, up
        0x7c => 0x3c,
        0x7d => 0x3d,
        0x7e => 0x3e,
        v => v,
    }
}

state!(Device { address, home, handler, service });
state!(
    enum Doing {
        Nothing,
        Command,
        Byte,
        Poll,
    }
);
state!(Adb {
    state,
    doing,
    deadline,
    int_high,
    command,
    last_talk,
    pending,
    reply,
    at,
    heard,
    keyboard,
    mouse,
    keys,
    down,
    motion,
    button,
    button_sent
});

#[cfg(test)]
mod tests {
    use super::*;

    fn step(a: &mut Adb, state: u8, out: Option<u8>) -> (u8, bool) {
        a.set_state(state, 0);
        let v = match a.event(0, out) {
            Shift::In(b) => b,
            _ => 0,
        };
        (v, a.int_high)
    }

    #[test]
    fn talk_listen_and_service_request() {
        let mut a = Adb::default();
        assert_eq!(step(&mut a, 0, Some(0x2f)), (0, true));
        assert_eq!(step(&mut a, 1, None), (0x62, true));
        assert_eq!(step(&mut a, 2, None), (2, true));
        assert!(!step(&mut a, 1, None).1, "end of data");
        // Move the mouse to address 9.
        step(&mut a, 0, Some(0x3b));
        step(&mut a, 1, Some(0x09));
        step(&mut a, 2, Some(0xfe));
        step(&mut a, 0, Some(0x3f));
        assert!(!step(&mut a, 1, None).1, "nobody at 3");
        step(&mut a, 0, Some(0x9f));
        assert_eq!(step(&mut a, 1, None).0, 0x69);
        // A key while the mouse is being polled.
        step(&mut a, 0, Some(0x9c));
        a.key(0x7b, true);
        assert_eq!(step(&mut a, 3, None), (0x9c, false));
        assert!(!step(&mut a, 1, None).1);
        assert!(!step(&mut a, 2, None).1, "service request");
        step(&mut a, 0, Some(0x2c));
        assert_eq!(step(&mut a, 1, None), (0x3b, true));
        assert_eq!(step(&mut a, 2, None), (0xff, true));
        // The ROM may also go idle after the Talk and wait for its answer.
        a.key(0, true);
        step(&mut a, 0, Some(0x2c));
        assert_eq!(step(&mut a, 3, None), (0x2c, false));
        assert_eq!(step(&mut a, 1, None), (0, true));
    }
}
