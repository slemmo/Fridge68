//! NCR 53C96, the SCSI controller of the Quadras. It runs whole selections and
//! transfers by itself; the processor feeds it through its FIFO or through a
//! window where the chip's data request holds up each access.
//!
//! The bus and its disks are shared with the 5380. Time is in 7.8336 MHz clocks.

use crate::io::HZ;
use crate::scsi::Scsi;
use fridge_cpu::state;
use std::collections::VecDeque;

// Interrupt register.
const ILLEGAL: u8 = 0x40;
const DISCONNECTED: u8 = 0x20;
const BUS_SERVICE: u8 = 0x10;
const DONE: u8 = 8;
const RESET: u8 = 0x80;

// Bus phases, as on the MSG, C/D and I/O lines.
const DATA_OUT: u8 = 0;
const DATA_IN: u8 = 1;
const COMMAND: u8 = 2;
const STATUS: u8 = 3;
const MESSAGE_OUT: u8 = 6;
const MESSAGE_IN: u8 = 7;

const FIFO: usize = 16;
/// Estimates: arbitration and selection, and the end of a transfer.
const SELECT_TIME: u64 = 60;
const STEP_TIME: u64 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dma {
    Off,
    /// A selection is waiting for this many message bytes, then the command.
    Select(u8),
    /// Moving bytes for as long as the bus stays in this phase.
    Transfer(u8),
}

#[derive(Debug)]
pub struct Scsi96 {
    /// The chip's own clock.
    clock_hz: u64,
    count: u16,
    /// Bytes of the current transfer that have not crossed the data window.
    left: u32,
    terminal: bool,
    fifo: VecDeque<u8>,
    command: u8,
    target: u8,
    timeout: u8,
    clock_factor: u8,
    config: [u8; 3],
    causes: u8,
    step: u8,
    irq: bool,
    /// After Reset Chip, nothing but a NOP gets through.
    locked: bool,
    dma: Dma,
    /// Causes and step of the interrupt that comes at `due`.
    coming: (u8, u8),
    pub due: u64,
    /// A memory controller empties the FIFO by itself, also when the target
    /// sends less than expected. Otherwise software gets the rest from it.
    pub emptied: bool,
}

impl Scsi96 {
    pub fn new(clock_hz: u64) -> Self {
        Self {
            clock_hz,
            count: 0,
            left: 0,
            terminal: false,
            fifo: VecDeque::new(),
            command: 0,
            target: 0,
            timeout: 0,
            clock_factor: 2,
            config: [0; 3],
            causes: 0,
            step: 0,
            irq: false,
            locked: false,
            dma: Dma::Off,
            coming: (0, 0),
            due: u64::MAX,
            emptied: false,
        }
    }
    pub fn reset(&mut self) {
        let id = self.config[0] & 7;
        *self = Self {
            emptied: self.emptied,
            count: self.count,
            target: self.target,
            timeout: self.timeout,
            ..Self::new(self.clock_hz)
        };
        self.config[0] = id;
        self.locked = true;
    }
    pub fn irq(&self) -> bool {
        self.irq
    }
    pub fn event(&mut self) {
        self.due = u64::MAX;
        (self.causes, self.step) = self.coming;
        self.irq = true;
    }
    fn interrupt(&mut self, causes: u8, step: u8, at: u64) {
        self.dma = Dma::Off;
        self.coming = (causes, step);
        self.due = at;
    }

    // ---- registers --------------------------------------------------------------

    /// While data comes in the chip reads ahead until its FIFO is full.
    fn ahead(&self, bus: &Scsi) -> u32 {
        if self.dma == Dma::Transfer(DATA_IN) && bus.phase_lines() == DATA_IN {
            self.left.min(FIFO as u32).min(bus.data_left() as u32)
        } else {
            0
        }
    }
    pub fn read(&mut self, reg: u8, bus: &mut Scsi, now: u64) -> u8 {
        let ahead = self.ahead(bus);
        match reg & 15 {
            0 => (self.left - ahead) as u8,
            1 => ((self.left - ahead) >> 8) as u8,
            2 => {
                if ahead > 0 {
                    let v = self.window_byte(bus, None);
                    self.window_done(bus, now);
                    return v;
                }
                self.fifo.pop_front().unwrap_or(0)
            }
            3 => self.command,
            4 => {
                let terminal = self.terminal || ahead > 0 && ahead == self.left;
                (self.irq as u8) << 7 | (terminal as u8) << 4 | bus.phase_lines()
            }
            5 => {
                if !self.irq {
                    return 0;
                }
                self.irq = false;
                self.step = 0;
                std::mem::take(&mut self.causes)
            }
            6 => self.step,
            7 => self.step << 5 | (self.fifo.len() as u32 + ahead).min(16) as u8,
            8 => self.config[0],
            11 => self.config[1],
            12 => self.config[2],
            _ => 0,
        }
    }
    pub fn write(&mut self, reg: u8, v: u8, bus: &mut Scsi, now: u64) {
        match reg & 15 {
            0 => self.count = self.count & 0xff00 | v as u16,
            1 => self.count = self.count & 0xff | (v as u16) << 8,
            2 => {
                if matches!(self.dma, Dma::Select(_)) {
                    self.window_byte(bus, Some(v));
                    self.window_done(bus, now);
                } else if self.fifo.len() < FIFO {
                    self.fifo.push_back(v);
                }
            }
            3 => self.run(v, bus, now),
            4 => self.target = v & 7,
            5 => self.timeout = v,
            8 => self.config[0] = v,
            9 => self.clock_factor = v & 7,
            11 => self.config[1] = v,
            12 => self.config[2] = v,
            _ => {}
        }
    }

    // ---- commands ---------------------------------------------------------------

    fn run(&mut self, v: u8, bus: &mut Scsi, now: u64) {
        let command = v & 0x7f;
        if self.locked && command != 0 && command != 2 {
            return;
        }
        self.command = v;
        let dma = v & 0x80 != 0;
        if dma {
            self.left = if self.count == 0 { 0x1_0000 } else { self.count as u32 };
            self.terminal = false;
        }
        match command {
            0 => self.locked = false,
            1 => self.fifo.clear(),
            2 => {
                self.reset();
                self.command = v;
            }
            3 => {
                bus.reset();
                self.dma = Dma::Off;
                self.due = u64::MAX;
                if self.config[0] & 0x40 == 0 {
                    self.interrupt(RESET, 0, now + SELECT_TIME);
                }
            }
            0x41 | 0x42 | 0x43 | 0x46 => self.select(command, dma, bus, now),
            0x44 | 0x45 | 0x1a | 0x1b => {}
            0x10 | 0x11 | 0x12 | 0x18 if bus.connected() => match command {
                0x10 => self.transfer(dma, bus, now),
                0x11 => {
                    if bus.phase_lines() == STATUS {
                        self.fifo.push_back(bus.peek());
                        bus.accept();
                    }
                    if bus.phase_lines() == MESSAGE_IN {
                        self.fifo.push_back(bus.peek());
                    }
                    self.interrupt(DONE, 0, now + STEP_TIME);
                }
                0x12 => {
                    bus.accept();
                    let next = if bus.connected() { BUS_SERVICE } else { DISCONNECTED };
                    self.interrupt(next, 0, now + STEP_TIME);
                }
                _ => {
                    let phase = bus.phase_lines();
                    while self.left > 0 && bus.connected() && bus.phase_lines() == phase {
                        if phase & 1 != 0 {
                            bus.accept()
                        } else {
                            bus.send(0, false)
                        }
                        self.left -= 1;
                    }
                    self.terminal = self.left == 0;
                    self.interrupt(BUS_SERVICE, 0, now + STEP_TIME);
                }
            },
            _ => self.interrupt(ILLEGAL, 0, now + 1),
        }
    }

    fn select(&mut self, command: u8, dma: bool, bus: &mut Scsi, now: u64) {
        if !bus.connect(self.target as usize, command != 0x41) {
            let factor = if self.clock_factor == 0 { 8 } else { self.clock_factor as u64 };
            let wait = self.timeout.max(1) as u64 * 8192 * factor * HZ / self.clock_hz;
            return self.interrupt(DISCONNECTED, 0, now + wait);
        }
        let mut messages = match command {
            0x41 => 0,
            0x46 => 3,
            _ => 1,
        };
        while let (true, Some(b)) = (messages > 0, self.fifo.front()) {
            messages -= 1;
            bus.send(*b, messages == 0 && command != 0x43);
            self.fifo.pop_front();
        }
        if command == 0x43 {
            return self.interrupt(BUS_SERVICE | DONE, 1, now + SELECT_TIME);
        }
        while bus.phase_lines() == COMMAND && messages == 0 {
            let Some(b) = self.fifo.pop_front() else { break };
            bus.send(b, false);
        }
        if messages == 0 && bus.phase_lines() != COMMAND {
            self.interrupt(BUS_SERVICE | DONE, 4, now + SELECT_TIME);
        } else if dma {
            self.step = 2;
            self.dma = Dma::Select(messages);
        } else {
            self.interrupt(BUS_SERVICE | DONE, 2, now + SELECT_TIME);
        }
    }

    fn transfer(&mut self, dma: bool, bus: &mut Scsi, now: u64) {
        let phase = bus.phase_lines();
        if matches!(phase, DATA_OUT | COMMAND | MESSAGE_OUT) {
            while let (true, Some(b)) = (bus.phase_lines() == phase, self.fifo.front()) {
                bus.send(*b, self.fifo.len() == 1 && !dma);
                self.fifo.pop_front();
            }
        }
        if dma && phase != STATUS && phase != MESSAGE_IN {
            self.dma = Dma::Transfer(phase);
            return self.window_done(bus, now);
        }
        match phase {
            DATA_IN | STATUS => {
                self.fifo.push_back(bus.peek());
                bus.accept();
            }
            // The byte stays unacknowledged until Message Accepted.
            MESSAGE_IN => {
                self.fifo.push_back(bus.peek());
                return self.interrupt(DONE, 0, now + STEP_TIME);
            }
            _ => {}
        }
        self.interrupt(BUS_SERVICE, 0, now + STEP_TIME);
    }

    // ---- the data window --------------------------------------------------------

    /// The data request line.
    pub fn request(&self, bus: &Scsi) -> bool {
        match self.dma {
            Dma::Off => false,
            Dma::Select(_) => true,
            Dma::Transfer(phase) => self.left > 0 && bus.phase_lines() == phase,
        }
    }
    /// Move one byte; only while `request` is up.
    pub fn window_byte(&mut self, bus: &mut Scsi, write: Option<u8>) -> u8 {
        self.left = self.left.saturating_sub(1);
        self.terminal = self.left == 0;
        let v = write.unwrap_or(0);
        match &mut self.dma {
            Dma::Select(n) if *n > 0 => {
                *n -= 1;
                bus.send(v, *n == 0);
            }
            _ if bus.phase_lines() & 1 == 0 => bus.send(v, self.left == 0),
            _ => {
                let v = bus.peek();
                bus.accept();
                return v;
            }
        }
        0
    }
    /// What a transfer left in the FIFO also comes through the window.
    pub fn rest(&mut self) -> u8 {
        self.fifo.pop_front().unwrap_or(0)
    }
    /// After each access: has the transfer come to its end?
    pub fn window_done(&mut self, bus: &mut Scsi, now: u64) {
        match self.dma {
            Dma::Off => {}
            Dma::Select(n) => {
                if n == 0 && bus.phase_lines() != COMMAND {
                    self.interrupt(BUS_SERVICE | DONE, 4, now + SELECT_TIME);
                }
            }
            Dma::Transfer(phase) => {
                let rest = bus.data_left();
                if phase == DATA_IN && !self.emptied && rest <= FIFO && (rest as u32) < self.left {
                    while bus.phase_lines() == phase {
                        let b = self.window_byte(bus, None);
                        self.fifo.push_back(b);
                    }
                }
                // A single last byte stays in the FIFO.
                if phase == DATA_IN && self.request(bus) && self.left.min(bus.data_left() as u32) == 1 {
                    let b = self.window_byte(bus, None);
                    self.fifo.push_back(b);
                }
                if !self.request(bus) {
                    self.interrupt(BUS_SERVICE, 0, now + STEP_TIME);
                }
            }
        }
    }
}

state!(
    enum Dma {
        Off,
        Select(x),
        Transfer(x),
    }
);
state!(Scsi96 {
    clock_hz,
    count,
    left,
    terminal,
    fifo,
    command,
    target,
    timeout,
    clock_factor,
    config,
    causes,
    step,
    irq,
    locked,
    dma,
    coming,
    due,
    emptied
});
