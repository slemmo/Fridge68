//! Macintosh Plus.
//!
//! All time is in clocks of the 7.8336 MHz CPU. A scan line is 352 clocks
//! (704 pixels) and a frame 370 lines, so the 60.15 Hz vertical blanking, the
//! 22.25 kHz sound and the VIA's E clock (10 clocks) follow from the one count.

use crate::iwm::Drive;
use crate::iwm::Iwm;
use crate::keyboard::{Keyboard, Wire};
use crate::machine::{Machine, Picture, BLACK_ON_WHITE};
use crate::pace::{self, Pace};
use crate::rtc::Rtc;
use crate::scc::Scc;
use crate::scsi::Scsi;
use crate::via::{self, Effect, Via};
use fridge_cpu::state;
use fridge_cpu::{Bus, BusResult, M68000};

pub const CLOCK_HZ: u64 = 7_833_600;
pub const LINE: u64 = 352;
pub const LINES: u32 = 370;
pub const FRAME: u64 = LINE * LINES as u64;
pub const WIDTH: usize = 512;
pub const HEIGHT: usize = 342;
const ACTIVE: u64 = 256;
const E: u64 = 10;
/// Fastest the emulated mouse sends edges on one axis.
const MOUSE_STEP: u64 = 2100;

const EV_LINE: usize = 0;
const EV_VIA: usize = 1;
const EV_KEYBOARD: usize = 2;
const EV_SECOND: usize = 3;
const EV_MOUSE: usize = 4;
const EV_SCC: usize = 5;

pub struct PlusBus {
    pub now: u64,
    pace: Pace,
    next: u64,
    due: [u64; 6],

    ram: Vec<u8>,
    rom: Vec<u8>,
    overlay: bool,

    line: u32,
    line_start: u64,
    /// The last complete picture, one bit per pixel, 1 = black.
    pub screen: Vec<u8>,
    building: Vec<u8>,
    pub frames: u64,
    /// One signed sample per scan line since last taken.
    pub audio: Vec<i16>,

    pub via: Via,
    pub scc: Scc,
    pub iwm: Iwm,
    pub scsi: Scsi,
    pub rtc: Rtc,
    pub keyboard: Keyboard,
    /// Movement still to be sent, right and down positive.
    mouse: [i32; 2],
    quadrature: [bool; 2],
    pub mouse_button: bool,
    pub interrupt_switch: bool,
}

pub struct MacPlus {
    pub cpu: M68000,
    pub bus: PlusBus,
}

impl MacPlus {
    pub fn new(rom: Vec<u8>, ram_size: usize) -> Result<Self, String> {
        if rom.len() != 0x2_0000 {
            return Err(format!("a Macintosh Plus ROM is 128 KB, this file is {} KB", rom.len() / 1024));
        }
        if ![1 << 20, 2 << 20, 5 << 19, 4 << 20].contains(&ram_size) {
            return Err("a Macintosh Plus takes 1, 2, 2.5 or 4 MB of memory".into());
        }
        let mut bus = PlusBus {
            now: 0,
            pace: Pace::default(),
            next: 0,
            due: [u64::MAX; 6],
            ram: vec![0; ram_size],
            rom,
            overlay: true,
            line: 0,
            line_start: 0,
            screen: vec![0; WIDTH / 8 * HEIGHT],
            building: vec![0; WIDTH / 8 * HEIGHT],
            frames: 0,
            audio: vec![],
            via: Via::new(),
            scc: Scc::default(),
            iwm: Iwm::new(),
            scsi: Scsi::default(),
            rtc: Rtc::default(),
            keyboard: Keyboard::default(),
            mouse: [0; 2],
            quadrature: [false; 2],
            mouse_button: false,
            interrupt_switch: false,
        };
        bus.due[EV_LINE] = LINE;
        bus.due[EV_SECOND] = CLOCK_HZ;
        bus.reschedule();
        let mut m = Self { cpu: M68000::new(), bus };
        m.cpu.reset(&mut m.bus);
        Ok(m)
    }

    /// The programmer's switch reset button.
    pub fn reset(&mut self) {
        self.bus.reset_devices();
        self.cpu.reset(&mut self.bus);
    }
    pub fn run_until(&mut self, time: u64) {
        while self.bus.now < time {
            self.cpu.step(&mut self.bus);
        }
    }
    /// Run until the next vertical blanking.
    pub fn run_frame(&mut self) {
        let f = self.bus.frames;
        while self.bus.frames == f {
            self.cpu.step(&mut self.bus);
        }
    }
    pub fn key(&mut self, code: u8, down: bool) {
        let now = self.bus.now;
        self.bus.keyboard.key(now, code, down);
        self.bus.due[EV_KEYBOARD] = self.bus.keyboard.deadline;
        self.bus.reschedule();
    }
    /// Let go of every key and the mouse button.
    pub fn release_input(&mut self) {
        let now = self.bus.now;
        self.bus.keyboard.release_all(now);
        self.bus.due[EV_KEYBOARD] = self.bus.keyboard.deadline;
        self.bus.reschedule();
        self.bus.mouse_button = false;
    }
    /// Relative movement in mouse counts.
    pub fn move_mouse(&mut self, dx: i32, dy: i32) {
        self.bus.mouse[0] += dx;
        self.bus.mouse[1] += dy;
        if self.bus.due[EV_MOUSE] == u64::MAX {
            self.bus.due[EV_MOUSE] = self.bus.now;
            self.bus.reschedule();
        }
    }
    /// Mouse movement that has not reached the Mac yet.
    pub fn mouse_pending(&self) -> bool {
        self.bus.mouse != [0; 2]
    }
}

impl Machine for MacPlus {
    fn clock_hz(&self) -> u64 {
        CLOCK_HZ
    }
    fn now(&self) -> u64 {
        self.bus.now
    }
    fn frames(&self) -> u64 {
        self.bus.frames
    }
    fn frame_clocks(&self) -> u64 {
        FRAME
    }
    fn instructions(&self) -> u64 {
        self.cpu.instructions
    }
    fn set_pace(&mut self, step: u32) {
        self.bus.pace.set(step);
    }
    fn step(&mut self) {
        self.cpu.step(&mut self.bus);
    }
    fn run_frame(&mut self) {
        MacPlus::run_frame(self);
    }
    fn reset(&mut self) {
        MacPlus::reset(self);
    }
    fn interrupt(&mut self, down: bool) {
        self.bus.interrupt_switch = down;
    }
    fn halted(&self) -> bool {
        self.cpu.is_halted()
    }

    fn picture(&self) -> Picture<'_> {
        Picture {
            width: WIDTH,
            height: HEIGHT,
            depth: 1,
            row_bytes: WIDTH / 8,
            pixels: &self.bus.screen,
            palette: &BLACK_ON_WHITE,
        }
    }
    fn audio(&mut self) -> &mut Vec<i16> {
        &mut self.bus.audio
    }

    fn key(&mut self, code: u8, down: bool) {
        MacPlus::key(self, code, down);
    }
    fn move_mouse(&mut self, dx: i32, dy: i32) {
        MacPlus::move_mouse(self, dx, dy);
    }
    fn mouse_pending(&self) -> bool {
        MacPlus::mouse_pending(self)
    }
    fn set_button(&mut self, down: bool) {
        self.bus.mouse_button = down;
    }
    fn release_input(&mut self) {
        MacPlus::release_input(self);
    }

    fn drives(&mut self) -> &mut [Drive; 2] {
        self.bus.iwm.drives.first_chunk_mut().unwrap()
    }
    fn scsi(&mut self) -> &mut Scsi {
        &mut self.bus.scsi
    }
    fn rtc(&mut self) -> &mut Rtc {
        &mut self.bus.rtc
    }

    fn ram(&self) -> &[u8] {
        &self.bus.ram
    }
    fn undisturbed(&self) -> bool {
        self.cpu.sr() & 0x700 == 0
    }
    fn ram_at_mut(&mut self, addr: u32) -> &mut [u8] {
        let i = (addr as usize).min(self.bus.ram.len());
        &mut self.bus.ram[i..]
    }
    fn pc(&self) -> u32 {
        self.cpu.instruction_address()
    }
    fn opcode(&mut self) -> Option<u16> {
        Some(self.cpu.ir)
    }
    fn describe(&self) -> String {
        let c = &self.cpu;
        format!(
            "pc {:06x} sr {:04x} halted {} stopped {}\nd {:08x?}\na {:08x?}",
            c.instruction_address(),
            c.sr(),
            c.is_halted(),
            c.is_stopped(),
            c.d,
            c.a
        )
    }
}

impl PlusBus {
    pub fn ram(&self) -> &[u8] {
        &self.ram
    }
    pub fn ram_mut(&mut self) -> &mut [u8] {
        &mut self.ram
    }

    // ---- time ------------------------------------------------------------------

    fn reschedule(&mut self) {
        self.next = *self.due.iter().min().unwrap();
    }
    #[inline(always)]
    fn pass(&mut self, clocks: u64) {
        self.now += clocks;
        if self.now >= self.next {
            self.events();
        }
    }
    /// Time that the processor and memory take.
    #[inline(always)]
    fn cpu(&mut self, clocks: u64) {
        let t = self.pace.time(self.now, clocks);
        self.pass(t);
    }
    /// The original speed returns for some microseconds.
    fn hold(&mut self, micros: u64) {
        self.pace.hold(self.now + micros * CLOCK_HZ / 1_000_000);
    }
    #[cold]
    #[inline(never)]
    fn events(&mut self) {
        while self.now >= self.next {
            let (i, &at) = self.due.iter().enumerate().min_by_key(|(_, &t)| t).unwrap();
            match i {
                EV_LINE => self.end_of_line(at),
                EV_VIA => {
                    self.via.advance(at / E);
                    self.via_changed();
                }
                EV_KEYBOARD => self.keyboard_event(at),
                EV_SECOND => {
                    self.rtc.seconds = self.rtc.seconds.wrapping_add(1);
                    self.via.raise(via::IRQ_CA2);
                    self.due[EV_SECOND] = at + CLOCK_HZ;
                }
                EV_MOUSE => self.mouse_event(at),
                _ => {
                    self.scc.event(at);
                    self.due[EV_SCC] = self.scc.next_event();
                }
            }
            self.reschedule();
        }
    }
    fn via_changed(&mut self) {
        self.due[EV_VIA] = self.via.next_tick().saturating_mul(E);
        self.reschedule();
    }

    // ---- video and sound -----------------------------------------------------------

    fn end_of_line(&mut self, at: u64) {
        let top = self.ram.len();
        let port_a = self.via.port_a(0x7f);
        let line = self.line as usize;
        if line < HEIGHT {
            let screen = top - if port_a & 0x40 != 0 { 0x5900 } else { 0xd900 };
            let row = line * WIDTH / 8;
            self.building[row..row + 64].copy_from_slice(&self.ram[screen + row..][..64]);
        }
        // The sound buffer starts with the first line of vertical blanking.
        let buffer = top - if port_a & 8 != 0 { 0x300 } else { 0x5f00 };
        let index = (line + LINES as usize - HEIGHT) % LINES as usize;
        let level = self.ram[buffer + index * 2] as i32 - 0x80;
        let on = self.via.port_b(0x7f) & 0x80 == 0;
        let volume = port_a as i32 & 7;
        // The sound chip keeps a little output even at volume 0.
        self.audio.push(if on { (level * (volume + 1) * 32) as i16 } else { 0 });
        if self.audio.len() > 1 << 20 {
            self.audio.clear(); // 47 seconds unread: nobody is listening
        }
        self.via.pb6_pulse();

        self.line_start = at;
        self.due[EV_LINE] = at + LINE;
        self.line += 1;
        if self.line == HEIGHT as u32 {
            if !self.via.ca1_rising() {
                self.via.raise(via::IRQ_CA1);
            }
            std::mem::swap(&mut self.screen, &mut self.building);
            self.frames += 1;
        } else if self.line == LINES {
            self.line = 0;
            if self.via.ca1_rising() {
                self.via.raise(via::IRQ_CA1);
            }
        }
    }

    /// Video takes every other RAM cycle while a line is being drawn, and
    /// sound the last one before each line. Returns the clocks to wait.
    ///
    /// This reproduces Apple's average of 2.56 MB/s, but which half of each
    /// 8 clocks belongs to the CPU is an assumption.
    #[inline(always)]
    fn ram_wait(&self) -> u64 {
        if self.pace.fast(self.now) {
            return 0;
        }
        // The memory's cycles take 4 clocks, in step with the picture. Outside
        // the picture too: that fits the speed of real ones.
        let pos = self.now - self.line_start;
        let at = pos.next_multiple_of(4);
        let video = at < ACTIVE && self.line < HEIGHT as u32 && at & 4 != 0;
        let sound = (LINE - 4..LINE).contains(&at);
        at - pos + if video || sound { 4 } else { 0 }
    }

    // ---- inputs -----------------------------------------------------------------------

    fn keyboard_event(&mut self, at: u64) {
        match self.keyboard.event(at, self.via.shift_mode() == 3) {
            Wire::Nothing => {}
            Wire::TakeCommand => {
                self.via.raise(via::IRQ_SR);
                let c = self.via.sr;
                self.keyboard.command(at, c);
            }
            Wire::Deliver(b) => {
                self.via.sr = b;
                self.via.raise(via::IRQ_SR);
            }
        }
        self.due[EV_KEYBOARD] = self.keyboard.deadline;
    }
    /// One edge per axis: channel A of the SCC carries X1, channel B Y1.
    fn mouse_event(&mut self, at: u64) {
        for (axis, channel) in [(0, 1), (1, 0)] {
            if self.mouse[axis] == 0 || self.scc.dcd_busy(channel) {
                continue;
            }
            let edge = !self.scc.dcd(channel);
            // The SCC's DCD bit is the inverse of its pin. The ROM moves right
            // or up when that bit and the quadrature level differ.
            let forward = if axis == 0 { self.mouse[0] > 0 } else { self.mouse[1] < 0 };
            self.quadrature[axis] = edge != forward;
            self.mouse[axis] -= self.mouse[axis].signum();
            self.scc.set_dcd(channel, edge);
        }
        self.due[EV_MOUSE] = if self.mouse == [0; 2] { u64::MAX } else { at + MOUSE_STEP };
    }

    // ---- devices ----------------------------------------------------------------------

    fn sel(&self) -> bool {
        self.via.port_a(0x7f) & 0x20 != 0
    }
    /// An access answered with VPA runs in step with the E clock and takes 10
    /// to 19 clocks.
    fn e_cycle(&mut self) {
        let p = (self.now + 3) % E;
        let clocks = 3 + if p <= 3 { E - p } else { 2 * E - p };
        self.pass(clocks - 1);
    }
    fn via_access(&mut self, addr: u32, write: Option<u8>) -> u8 {
        self.e_cycle();
        let reg = (addr >> 9) as u8 & 15;
        self.hold(pace::after_via(reg, write.is_some()));
        let tick = self.now / E;
        let mut result = 0xff;
        if let Some(v) = write {
            let sel = self.sel();
            if reg == 1 || reg == 15 || reg == 3 {
                self.iwm.before_select_change(sel, self.now);
            }
            match self.via.write(reg, tick, v) {
                Effect::None => {}
                Effect::PortA => self.overlay = self.via.port_a(0x7f) & 0x10 != 0,
                Effect::PortB => {
                    let b = self.via.port_b(0x7f);
                    self.rtc.lines(b & 1 != 0, b & 2 != 0, b & 4 != 0);
                }
                Effect::ShiftOut => {
                    self.keyboard.command_started(self.now);
                    self.due[EV_KEYBOARD] = self.keyboard.deadline;
                }
            }
        } else {
            let blank = self.now - self.line_start >= ACTIVE;
            let pins_b = self.rtc.data_out as u8
                | 0x06
                | (!self.mouse_button as u8) << 3
                | (self.quadrature[0] as u8) << 4
                | (self.quadrature[1] as u8) << 5
                | (blank as u8) << 6
                | 0x80;
            result = self.via.read(reg, tick, 0xff, pins_b);
        }
        self.via_changed();
        self.pass(1);
        result
    }
    fn iwm_access(&mut self, addr: u32, write: Option<u8>) -> u8 {
        self.hold(pace::AFTER_FLOPPY);
        self.pass(4);
        let (reg, sel) = ((addr >> 9) as u8 & 15, self.sel());
        match write {
            Some(v) => {
                self.iwm.write(reg, sel, self.now, v);
                0
            }
            None => self.iwm.read(reg, sel, self.now),
        }
    }
    fn scc_access(&mut self, addr: u32, write: Option<u8>) -> u8 {
        self.hold(pace::AFTER_CHIP);
        self.pass(4);
        let (ch, data) = ((addr >> 1 & 1) as usize, addr & 4 != 0);
        let v = match write {
            Some(v) => {
                self.scc.write(ch, data, v, self.now);
                0
            }
            None => self.scc.read(ch, data),
        };
        self.due[EV_SCC] = self.scc.next_event();
        self.reschedule();
        v
    }
    fn scsi_access(&mut self, addr: u32, write: Option<u8>) -> u8 {
        self.hold(pace::AFTER_CHIP);
        self.pass(4);
        let (reg, dack) = ((addr >> 4) as u8 & 7, addr & 0x200 != 0);
        match write {
            Some(v) => {
                self.scsi.write(reg, dack, v);
                0
            }
            None => self.scsi.read(reg, dack),
        }
    }

    /// Where a RAM address lands, if it is one.
    #[inline(always)]
    fn ram_index(&self, addr: u32) -> Option<usize> {
        let a = addr as usize;
        let window = if self.overlay { 0x60_0000..0x80_0000 } else { 0..0x40_0000 };
        window.contains(&a).then(|| self.mirror(a - window.start))
    }
    #[inline(always)]
    fn mirror(&self, a: usize) -> usize {
        let n = self.ram.len();
        if n == 5 << 19 {
            // 2 MB in row 1, 512 KB repeated above it.
            if a < 2 << 20 {
                a
            } else {
                2 << 20 | a & 0x7_ffff
            }
        } else {
            a & (n - 1)
        }
    }
    #[inline(always)]
    fn rom_index(&self, addr: u32) -> Option<usize> {
        let hit = match addr >> 20 {
            0 => self.overlay,
            4 => true,
            _ => false,
        };
        // A 128 KB ROM is not selected where A17 is set.
        (hit && addr & 0x2_0000 == 0).then_some(addr as usize & 0x1_ffff)
    }

    /// Devices sit on one byte of the bus; a read elsewhere finds nothing.
    fn device_read(&mut self, addr: u32) -> u8 {
        match addr >> 19 {
            0x0b => self.scsi_access(addr, None),
            0x10..=0x13 if addr & 1 == 0 => self.scc_access(addr, None),
            0x10..=0x13 => {
                self.scc.reset();
                self.pass(4);
                0xff
            }
            0x18..=0x1b if addr & 1 != 0 => self.iwm_access(addr, None),
            0x1d if addr & 1 == 0 => self.via_access(addr, None),
            0x1e => {
                self.pass(4);
                0 // phase read: always in phase
            }
            _ => {
                self.pass(4);
                0xff
            }
        }
    }
    fn device_write(&mut self, addr: u32, v: u8) {
        match addr >> 19 {
            0x0b => _ = self.scsi_access(addr, Some(v)),
            0x14..=0x17 => _ = self.scc_access(addr, Some(v)),
            0x18..=0x1b => _ = self.iwm_access(addr, Some(v)),
            0x1d => _ = self.via_access(addr, Some(v)),
            _ => self.pass(4),
        }
    }
}

impl Bus for PlusBus {
    #[inline]
    fn read16(&mut self, addr: u32, _fc: u8) -> BusResult<u16> {
        if let Some(i) = self.ram_index(addr) {
            let w = self.ram_wait();
            self.cpu(4 + w);
            return Ok(u16::from_be_bytes([self.ram[i], self.ram[i + 1]]));
        }
        if let Some(i) = self.rom_index(addr) {
            self.cpu(4);
            return Ok(u16::from_be_bytes([self.rom[i], self.rom[i + 1]]));
        }
        Ok(match addr >> 19 {
            // A word access to the SCC only shifts the clock phase, and
            // selects the chip for reading and writing at once: a reset.
            0x10..=0x17 => {
                self.scc.reset();
                self.pass(4);
                0xffff
            }
            0x18..=0x1b => 0xff00 | self.device_read(addr | 1) as u16,
            _ => (self.device_read(addr) as u16) * 0x101,
        })
    }
    #[inline]
    fn read8(&mut self, addr: u32, _fc: u8) -> BusResult<u8> {
        if let Some(i) = self.ram_index(addr) {
            let w = self.ram_wait();
            self.cpu(4 + w);
            return Ok(self.ram[i]);
        }
        if let Some(i) = self.rom_index(addr) {
            self.cpu(4);
            return Ok(self.rom[i]);
        }
        Ok(self.device_read(addr))
    }
    #[inline]
    fn write16(&mut self, addr: u32, _fc: u8, data: u16) -> BusResult<()> {
        if let Some(i) = self.ram_index(addr) {
            let w = self.ram_wait();
            self.cpu(4 + w);
            self.ram[i..i + 2].copy_from_slice(&data.to_be_bytes());
            return Ok(());
        }
        match addr >> 19 {
            0x10..=0x17 => {
                self.scc.reset();
                self.pass(4);
            }
            0x18..=0x1b | 0x0b => self.device_write(addr | 1, data as u8),
            _ => self.device_write(addr, (data >> 8) as u8),
        }
        Ok(())
    }
    #[inline]
    fn write8(&mut self, addr: u32, _fc: u8, data: u8) -> BusResult<()> {
        if let Some(i) = self.ram_index(addr) {
            let w = self.ram_wait();
            self.cpu(4 + w);
            self.ram[i] = data;
            return Ok(());
        }
        self.device_write(addr, data);
        Ok(())
    }
    #[inline]
    fn idle(&mut self, clocks: u32) {
        self.cpu(clocks as u64);
    }
    #[inline]
    fn ipl(&mut self) -> u8 {
        if self.interrupt_switch {
            4
        } else if self.scc.irq() {
            2
        } else {
            self.via.irq() as u8
        }
    }
    fn interrupt_ack(&mut self, level: u8) -> u8 {
        self.interrupt_switch = false;
        self.e_cycle();
        self.pass(1);
        24 + level
    }
    fn reset_devices(&mut self) {
        self.via.reset();
        self.scc.reset();
        self.iwm.reset();
        self.scsi.reset();
        self.overlay = true;
        self.via_changed();
    }
}

state!(PlusBus { now, pace, next, due, overlay, line, line_start, screen, building, frames, audio, via, scc, iwm, scsi, rtc, keyboard, mouse, quadrature, mouse_button, interrupt_switch; part ram; skip rom });
state!(MacPlus { cpu, bus });

#[cfg(test)]
mod tests {
    use super::*;

    /// The Plus ROM's handlers ($401BD8 and $401C00 in version 3) move right
    /// or up when the SCC's DCD bit and the quadrature level differ.
    #[test]
    fn mouse_direction() {
        for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            // Reset vectors, then a loop.
            let mut rom = vec![0; 0x20000];
            rom[..8].copy_from_slice(&[0, 0, 0x10, 0, 0, 0x40, 0, 0x10]);
            rom[0x10..0x12].copy_from_slice(&[0x60, 0xfe]);
            let mut m = MacPlus::new(rom, 1 << 20).unwrap();
            for _ in 0..4 {
                m.move_mouse(dx, dy);
                m.run_frame();
                assert!(!m.mouse_pending());
                let differ = |axis: usize, ch| m.bus.scc.dcd(ch) != m.bus.quadrature[axis];
                if dx != 0 {
                    assert_eq!(differ(0, 1), dx > 0);
                } else {
                    assert_eq!(differ(1, 0), dy < 0);
                }
            }
        }
    }
}
