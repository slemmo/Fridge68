//! Macintosh SE, SE FDHD and Classic.
//!
//! A Mac Plus with one custom chip for its logic, ADB instead of the old
//! keyboard and mouse, and a SCSI interrupt. Time is in clocks of the
//! 7.8336 MHz processor, which is also the time of the chips around the VIA.

use crate::io::{Io, E};
use crate::iwm::Drive;
use crate::machine::{Machine, Picture, BLACK_ON_WHITE};
use crate::model::Model;
use crate::pace::{self, Pace};
use crate::plus::{CLOCK_HZ, FRAME, HEIGHT, LINE, LINES, WIDTH};
use crate::rtc::Rtc;
use crate::scsi::Scsi;
use crate::via;
use fridge_cpu::state;
use fridge_cpu::{Bus, BusResult, M68000};

/// Part of a scan line in which the picture is fetched.
const ACTIVE: u64 = 256;

const EV_LINE: usize = 0;
const EV_IO: usize = 1;

pub struct SeBus {
    pub now: u64,
    pace: Pace,
    next: u64,
    due: [u64; 2],

    ram: Vec<u8>,
    rom: Vec<u8>,
    overlay: bool,

    line: u32,
    line_start: u64,
    screen: Vec<u8>,
    building: Vec<u8>,
    frames: u64,

    io: Io,
    /// PA3 low tells a Classic from an SE.
    pins_a: u8,
    level: u8,
    interrupt_switch: bool,
}

pub struct MacSe {
    pub cpu: M68000,
    pub bus: SeBus,
}

impl MacSe {
    pub fn new(model: Model, rom: Vec<u8>, ram_size: usize) -> Result<Self, String> {
        if ![1 << 20, 2 << 20, 5 << 19, 4 << 20].contains(&ram_size) {
            return Err("this Mac takes 1, 2, 2.5 or 4 MB of memory".into());
        }
        let mut io = Io::new(false);
        io.no_sound_chip();
        if model == Model::Se {
            io.swim.iwm.drives[0].superdrive = false;
        }
        let mut bus = SeBus {
            now: 0,
            pace: Pace::default(),
            next: 0,
            due: [LINE, 0],
            ram: vec![0; ram_size],
            rom,
            overlay: true,
            line: 0,
            line_start: 0,
            screen: vec![0; WIDTH / 8 * HEIGHT],
            building: vec![0; WIDTH / 8 * HEIGHT],
            frames: 0,
            io,
            pins_a: if model == Model::Classic { 0xf7 } else { 0xff },
            level: 0,
            interrupt_switch: false,
        };
        bus.reschedule();
        let mut m = Self { cpu: M68000::new(), bus };
        m.cpu.reset(&mut m.bus);
        Ok(m)
    }
}

impl Machine for MacSe {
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
        let f = self.bus.frames;
        while self.bus.frames == f {
            self.cpu.step(&mut self.bus);
        }
    }
    fn reset(&mut self) {
        self.bus.reset_devices();
        self.cpu.reset(&mut self.bus);
    }
    fn interrupt(&mut self, down: bool) {
        self.bus.interrupt_switch = down;
        self.bus.reschedule();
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
        &mut self.bus.io.audio
    }

    fn key(&mut self, code: u8, down: bool) {
        self.bus.io.adb.key(code, down);
    }
    fn move_mouse(&mut self, dx: i32, dy: i32) {
        self.bus.io.adb.move_mouse(dx, dy);
    }
    fn mouse_pending(&self) -> bool {
        self.bus.io.adb.busy()
    }
    fn set_button(&mut self, down: bool) {
        self.bus.io.adb.set_button(down);
    }
    fn release_input(&mut self) {
        self.bus.io.adb.release_all();
    }

    fn drives(&mut self) -> &mut [Drive; 2] {
        self.bus.io.swim.iwm.drives.first_chunk_mut().unwrap()
    }
    fn scsi(&mut self) -> &mut Scsi {
        &mut self.bus.io.scsi
    }
    fn rtc(&mut self) -> &mut Rtc {
        &mut self.bus.io.rtc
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
            "pc {:06x} sr {:04x} halted {} stopped {} overlay {}\nd {:08x?}\na {:08x?}",
            c.instruction_address(),
            c.sr(),
            c.is_halted(),
            c.is_stopped(),
            self.bus.overlay,
            c.d,
            c.a
        )
    }
}

impl SeBus {
    // ---- time ------------------------------------------------------------------

    /// After anything that may have moved an interrupt line or an event.
    fn reschedule(&mut self) {
        self.level = self.interrupt_level();
        self.due[EV_IO] = self.io.next();
        self.next = self.due[EV_LINE].min(self.due[EV_IO]);
    }
    fn interrupt_level(&self) -> u8 {
        // PB6 keeps the SCSI interrupt away from the processor.
        let scsi = self.io.scsi.irq() && self.io.via1.port_b(0xff) & 0x40 == 0;
        if self.interrupt_switch {
            4
        } else if self.io.scc.irq() {
            2
        } else {
            (scsi || self.io.via1.irq()) as u8
        }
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
    #[cold]
    #[inline(never)]
    fn events(&mut self) {
        while self.now >= self.next {
            if self.due[EV_LINE] <= self.due[EV_IO] {
                self.end_of_line(self.due[EV_LINE]);
            } else {
                self.io.run(self.due[EV_IO]);
            }
            self.reschedule();
        }
    }

    fn end_of_line(&mut self, at: u64) {
        let top = self.ram.len();
        let port_a = self.io.via1.port_a(self.pins_a);
        let line = self.line as usize;
        if line < HEIGHT {
            let screen = top - if port_a & 0x40 != 0 { 0x5900 } else { 0xd900 };
            let row = line * WIDTH / 8;
            self.building[row..row + 64].copy_from_slice(&self.ram[screen + row..][..64]);
        }
        // The sound buffer starts with the first line of vertical blanking.
        let index = (line + LINES as usize - HEIGHT) % LINES as usize;
        let level = self.ram[top - 0x300 + index * 2] as i32 - 0x80;
        let on = self.io.via1.port_b(0xff) & 0x80 == 0;
        // As on the Plus, a little is left at volume 0.
        self.io.push_sample(if on { (level * ((port_a as i32 & 7) + 1) * 32) as i16 } else { 0 });

        self.line_start = at;
        self.due[EV_LINE] = at + LINE;
        self.line += 1;
        let rising = self.io.via1.ca1_rising();
        if self.line == HEIGHT as u32 {
            if !rising {
                self.io.via1.raise(via::IRQ_CA1);
            }
            std::mem::swap(&mut self.screen, &mut self.building);
            self.frames += 1;
        } else if self.line == LINES {
            self.line = 0;
            if rising {
                self.io.via1.raise(via::IRQ_CA1);
            }
        }
    }

    /// Video takes one RAM cycle in four while a line is being drawn, and
    /// sound the last one before each line. Which of the four is an assumption.
    #[inline(always)]
    fn ram_wait(&self) -> u64 {
        if self.pace.fast(self.now) {
            return 0;
        }
        // The memory's cycles take 4 clocks, in step with the picture. Outside
        // the picture too: that fits the speed of real ones.
        let pos = self.now - self.line_start;
        let at = pos.next_multiple_of(4);
        let video = at < ACTIVE && self.line < HEIGHT as u32 && at & 12 == 12;
        let sound = (LINE - 4..LINE).contains(&at);
        at - pos + if video || sound { 4 } else { 0 }
    }

    // ---- devices ----------------------------------------------------------------------

    fn e_cycle(&mut self) {
        let p = (self.now + 3) % E;
        let clocks = 3 + if p <= 3 { E - p } else { 2 * E - p };
        self.pass(clocks - 1);
    }
    /// Devices sit on one byte of the bus; a read elsewhere finds nothing.
    fn device(&mut self, addr: u32, write: Option<u8>) -> u8 {
        let reg = (addr >> 9) as u8 & 15;
        let (micros, clocks) = match addr >> 19 {
            0x18..=0x1b => (pace::AFTER_FLOPPY, 4),
            0x1d => (pace::after_via(reg, write.is_some()), 0),
            _ => (pace::AFTER_CHIP, 4),
        };
        self.pace.hold(self.now + micros * CLOCK_HZ / 1_000_000);
        self.pass(clocks);
        let v = match addr >> 19 {
            0x0b => {
                self.overlay = false;
                self.io.scsi((addr >> 4) as u8 & 7, addr & 0x200 != 0, write)
            }
            0x10..=0x17 => self.io.scc(addr, self.now, write),
            0x18..=0x1b if addr & 1 != 0 => self.io.swim(reg, self.now, write),
            0x1d if addr & 1 == 0 => {
                self.e_cycle();
                let v = self.io.via1(reg, self.now, self.pins_a, write);
                // PA4 low selects the upper internal drive, which we leave out.
                // The Classic has one drive, and its ROM uses PA4 for the screen.
                self.io.swim.iwm.other_internal = self.pins_a & 8 != 0 && self.io.via1.port_a(self.pins_a) & 0x10 == 0;
                self.reschedule();
                self.pass(1);
                return v;
            }
            _ => 0xff,
        };
        self.reschedule();
        v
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
    fn rom_index(&mut self, addr: u32) -> Option<usize> {
        let own = addr >> 20 == 4;
        if !own && !(self.overlay && addr >> 20 == 0) {
            return None;
        }
        // The first access to the ROM's own place ends the overlay.
        self.overlay &= !own;
        Some(addr as usize & (self.rom.len() - 1))
    }
}

impl Bus for SeBus {
    #[inline]
    fn read16(&mut self, addr: u32, _fc: u8) -> BusResult<u16> {
        if let Some(i) = self.ram_index(addr) {
            self.cpu(4 + self.ram_wait());
            return Ok(u16::from_be_bytes([self.ram[i], self.ram[i + 1]]));
        }
        if let Some(i) = self.rom_index(addr) {
            self.cpu(4);
            return Ok(u16::from_be_bytes([self.rom[i], self.rom[i + 1]]));
        }
        Ok(match addr >> 19 {
            0x18..=0x1b => 0xff00 | self.device(addr | 1, None) as u16,
            _ => self.device(addr, None) as u16 * 0x101,
        })
    }
    #[inline]
    fn read8(&mut self, addr: u32, _fc: u8) -> BusResult<u8> {
        if let Some(i) = self.ram_index(addr) {
            self.cpu(4 + self.ram_wait());
            return Ok(self.ram[i]);
        }
        if let Some(i) = self.rom_index(addr) {
            self.cpu(4);
            return Ok(self.rom[i]);
        }
        Ok(self.device(addr, None))
    }
    #[inline]
    fn write16(&mut self, addr: u32, _fc: u8, data: u16) -> BusResult<()> {
        if let Some(i) = self.ram_index(addr) {
            self.cpu(4 + self.ram_wait());
            self.ram[i..i + 2].copy_from_slice(&data.to_be_bytes());
            return Ok(());
        }
        match addr >> 19 {
            0x10..=0x1b | 0x0b => _ = self.device(addr | 1, Some(data as u8)),
            _ => _ = self.device(addr, Some((data >> 8) as u8)),
        }
        Ok(())
    }
    #[inline]
    fn write8(&mut self, addr: u32, _fc: u8, data: u8) -> BusResult<()> {
        if let Some(i) = self.ram_index(addr) {
            self.cpu(4 + self.ram_wait());
            self.ram[i] = data;
            return Ok(());
        }
        self.device(addr, Some(data));
        Ok(())
    }
    #[inline]
    fn idle(&mut self, clocks: u32) {
        self.cpu(clocks as u64);
    }
    #[inline]
    fn ipl(&mut self) -> u8 {
        self.level
    }
    fn interrupt_ack(&mut self, level: u8) -> u8 {
        self.interrupt_switch = false;
        self.level = self.interrupt_level();
        self.e_cycle();
        self.pass(1);
        24 + level
    }
    fn reset_devices(&mut self) {
        self.io.reset(self.now);
        self.overlay = true;
        self.reschedule();
    }
}

state!(SeBus { now, pace, next, due, overlay, line, line_start, screen, building, frames, io, pins_a, level, interrupt_switch; part ram; skip rom });
state!(MacSe { cpu, bus });
