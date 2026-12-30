//! Macintosh SE/30.
//!
//! Time is in clocks of the 15.6672 MHz processor: 704 to a scan line, 370
//! lines to a frame. Chips shared with the Plus keep its 7.8336 MHz time base.

use crate::adb::{Adb, Shift};
use crate::asc::Asc;
use crate::iwm::Drive;
use crate::machine::{Machine, Picture, BLACK_ON_WHITE};
use crate::rtc::Rtc;
use crate::scc::Scc;
use crate::scsi::Scsi;
use crate::swim::Swim;
use crate::via::{self, Effect, Via};
use fridge_cpu::{Bus32, BusError, M68030};

pub const CLOCK_HZ: u64 = 15_667_200;
pub const LINE: u64 = 704;
pub const LINES: u32 = 370;
pub const WIDTH: usize = 512;
pub const HEIGHT: usize = 342;
const E: u64 = 20;
/// Processor clocks per tick of the shared chips.
const HALF: u64 = 2;
/// Three clocks for an asynchronous bus cycle and one wait state.
const MEMORY: u64 = 4;
/// The GLUE keeps SCC accesses 2.2 microseconds apart.
const SCC_RECOVERY: u64 = 35;
/// How long an unanswered access lasts. The real time is not published.
const BUS_TIMEOUT: u64 = 256;

const EV_LINE: usize = 0;
const EV_VIA1: usize = 1;
const EV_VIA2: usize = 2;
const EV_ADB: usize = 3;
const EV_SECOND: usize = 4;
const EV_SCC: usize = 5;

/// Our own declaration ROM, built from tools/se30video.
const VIDEO_ROM: &[u8; 0x2000] = include_bytes!("se30video.rom");

pub struct Se30Bus {
    pub now: u64,
    next: u64,
    due: [u64; 6],

    /// Bank A, then bank B.
    ram: Vec<u8>,
    bank_a: usize,
    /// Addresses below this are the same in `ram`.
    flat: usize,
    rom: Vec<u8>,
    overlay: bool,
    vram: Vec<u8>,

    line: u32,
    /// The last complete picture, one bit per pixel, 1 = black.
    pub screen: Vec<u8>,
    building: Vec<u8>,
    pub frames: u64,
    /// One signed sample per scan line since last taken.
    pub audio: Vec<i16>,
    video_irq: bool,
    /// Lines from the SCSI chip, to see them change.
    scsi_irq: bool,
    scsi_drq: bool,
    scc_ready: u64,

    pub via1: Via,
    pub via2: Via,
    pub adb: Adb,
    pub scc: Scc,
    pub swim: Swim,
    pub scsi: Scsi,
    pub asc: Asc,
    pub rtc: Rtc,
    pub interrupt_switch: bool,
    /// The Mac has switched itself off.
    pub powered_off: bool,
}

pub struct MacSe30 {
    pub cpu: M68030,
    pub bus: Se30Bus,
}

/// Sizes of the two banks for a total in megabytes.
fn banks(mb: usize) -> Option<(usize, usize)> {
    Some(match mb {
        1 | 4 | 16 | 64 => (mb, 0),
        2 | 8 | 32 | 128 => (mb / 2, mb / 2),
        5 | 20 | 80 => (mb / 5 * 4, mb / 5),
        17 | 68 => (mb / 17 * 16, mb / 17),
        _ => return None,
    })
}

impl MacSe30 {
    pub fn new(rom: Vec<u8>, ram_size: usize) -> Result<Self, String> {
        if rom.len() != 0x4_0000 {
            return Err(format!("a Macintosh SE/30 ROM is 256 KB, this file is {} KB", rom.len() / 1024));
        }
        let (a, _) = (ram_size & 0xf_ffff == 0)
            .then(|| banks(ram_size >> 20))
            .flatten()
            .ok_or("a Macintosh SE/30 takes 1, 2, 4, 5, 8, 16, 17, 20, 32, 64, 68, 80 or 128 MB of memory")?;
        let mut bus = Se30Bus {
            now: 0,
            next: 0,
            due: [u64::MAX; 6],
            ram: vec![0; ram_size],
            bank_a: a << 20,
            flat: 0,
            rom,
            overlay: true,
            vram: vec![0; 0x1_0000],
            line: 0,
            screen: vec![0; WIDTH / 8 * HEIGHT],
            building: vec![0; WIDTH / 8 * HEIGHT],
            frames: 0,
            audio: vec![],
            video_irq: false,
            scsi_irq: false,
            scsi_drq: false,
            scc_ready: 0,
            via1: Via::new(),
            via2: Via::new(),
            adb: Adb::default(),
            scc: Scc::default(),
            swim: Swim::new(),
            scsi: Scsi::default(),
            asc: Asc::default(),
            rtc: Rtc::default(),
            interrupt_switch: false,
            powered_off: false,
        };
        bus.due[EV_LINE] = LINE;
        bus.due[EV_SECOND] = CLOCK_HZ;
        bus.map_memory();
        bus.reschedule();
        let mut m = Self { cpu: M68030::new(), bus };
        m.cpu.reset(&mut m.bus);
        Ok(m)
    }
}

impl Machine for MacSe30 {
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
        LINE * LINES as u64
    }
    fn instructions(&self) -> u64 {
        self.cpu.instructions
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
    fn powered_off(&self) -> bool {
        self.bus.powered_off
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
        self.bus.adb.key(code, down);
    }
    fn move_mouse(&mut self, dx: i32, dy: i32) {
        self.bus.adb.move_mouse(dx, dy);
    }
    fn mouse_pending(&self) -> bool {
        self.bus.adb.busy()
    }
    fn set_button(&mut self, down: bool) {
        self.bus.adb.set_button(down);
    }
    fn release_input(&mut self) {
        self.bus.adb.release_all();
    }

    fn drives(&mut self) -> &mut [Drive; 2] {
        &mut self.bus.swim.iwm.drives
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
    fn pc(&self) -> u32 {
        self.cpu.pc
    }
    /// Assumes the two memory maps that the Mac OS sets up.
    fn opcode(&self) -> Option<u16> {
        let a = self.cpu.pc as usize;
        let a = if a < 0x4000_0000 { a & 0xff_ffff } else { a };
        let (m, i) = if a >= 0x80_0000 { (&self.bus.rom, a & 0x3_ffff) } else { (&self.bus.ram, a) };
        Some(u16::from_be_bytes([*m.get(i)?, *m.get(i + 1)?]))
    }
    fn describe(&self) -> String {
        let c = &self.cpu;
        format!(
            "pc {:08x} sr {:04x} vbr {:08x} cacr {:x} halted {} stopped {} overlay {}\nd {:08x?}\na {:08x?}\nmmu tc {:08x} crp {:08x?}",
            c.pc,
            c.sr(),
            c.vbr,
            c.cacr,
            c.is_halted(),
            c.is_stopped(),
            self.bus.overlay,
            c.d,
            c.a,
            c.mmu.tc,
            c.mmu.crp
        )
    }
}

impl Se30Bus {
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
    #[cold]
    #[inline(never)]
    fn events(&mut self) {
        while self.now >= self.next {
            let (i, &at) = self.due.iter().enumerate().min_by_key(|(_, &t)| t).unwrap();
            match i {
                EV_LINE => self.end_of_line(at),
                EV_VIA1 => {
                    self.via1.advance(at / E);
                    self.vias_changed();
                }
                EV_VIA2 => {
                    // VIA2's timer 1 makes the 60.15 Hz tick on its PB7, which
                    // is wired to VIA1.
                    let was = self.tick_line();
                    self.via2.advance(at / E);
                    let is = self.tick_line();
                    if was != is && is == self.via1.ca1_rising() {
                        self.via1.raise(via::IRQ_CA1);
                    }
                    self.vias_changed();
                }
                EV_ADB => {
                    let out = (self.via1.shift_mode() == 7).then_some(self.via1.sr);
                    match self.adb.event(at / HALF, out) {
                        Shift::Nothing => {}
                        Shift::Out => self.via1.raise(via::IRQ_SR),
                        Shift::In(b) => {
                            if out.is_none() {
                                self.via1.sr = b;
                            }
                            self.via1.raise(via::IRQ_SR);
                        }
                    }
                    self.due[EV_ADB] = self.adb.deadline.saturating_mul(HALF);
                }
                EV_SECOND => {
                    self.rtc.seconds = self.rtc.seconds.wrapping_add(1);
                    self.via1.raise(via::IRQ_CA2);
                    self.due[EV_SECOND] = at + CLOCK_HZ;
                }
                _ => {
                    self.scc.event(at / HALF);
                    self.due[EV_SCC] = self.scc.next_event().saturating_mul(HALF);
                }
            }
            self.reschedule();
        }
    }
    fn tick_line(&self) -> bool {
        self.via2.port_b(0xff) & 0x80 != 0
    }
    fn vias_changed(&mut self) {
        self.due[EV_VIA1] = self.via1.next_tick().saturating_mul(E);
        self.due[EV_VIA2] = self.via2.next_tick().saturating_mul(E);
        self.reschedule();
    }

    fn end_of_line(&mut self, at: u64) {
        let line = self.line as usize;
        if line < HEIGHT {
            // Taken to be as on the compact Macs: 1 selects the main screen.
            let main = self.via1.port_a(0xff) & 0x40 != 0;
            let from = if main { 0x8040 } else { 0x40 } + line * 64;
            self.building[line * 64..][..64].copy_from_slice(&self.vram[from..][..64]);
        }
        let s = self.asc.sample();
        self.audio.push(s);
        if self.audio.len() > 1 << 20 {
            self.audio.clear(); // 47 seconds unread: nobody is listening
        }
        self.asc_changed();
        self.due[EV_LINE] = at + LINE;
        self.line += 1;
        if self.line == HEIGHT as u32 {
            std::mem::swap(&mut self.screen, &mut self.building);
            self.frames += 1;
            if self.via1.port_b(0xff) & 0x40 == 0 && !self.video_irq {
                self.video_irq = true;
                self.via2.raise(via::IRQ_CA1);
            }
        } else if self.line == LINES {
            self.line = 0;
        }
    }

    // ---- devices ----------------------------------------------------------------------

    fn asc_changed(&mut self) {
        if self.asc.take_irq() {
            self.via2.raise(via::IRQ_CB1);
        }
    }
    fn scsi_changed(&mut self) {
        let irq = self.scsi.irq();
        if irq && !std::mem::replace(&mut self.scsi_irq, irq) {
            self.via2.raise(via::IRQ_CB2);
        }
        self.scsi_irq = irq;
        let drq = self.scsi.drq();
        if drq && !std::mem::replace(&mut self.scsi_drq, drq) {
            self.via2.raise(via::IRQ_CA2);
        }
        self.scsi_drq = drq;
    }
    /// The GLUE runs VIA accesses in step with the E clock.
    fn e_cycle(&mut self) {
        let p = self.now % E;
        self.pass(if p <= E / 2 { E - p } else { 2 * E - p } - 1);
    }
    fn via1_access(&mut self, reg: u8, write: Option<u8>) -> u8 {
        self.e_cycle();
        let tick = self.now / E;
        let mut result = 0;
        match write {
            Some(v) => {
                if matches!(reg, 1 | 3 | 15) {
                    let sel = self.sel();
                    self.swim.before_select_change(sel, self.now / HALF);
                }
                match self.via1.write(reg, tick, v) {
                    Effect::PortA => self.overlay = self.via1.port_a(0xff) & 0x10 != 0,
                    Effect::PortB => {
                        let b = self.via1.port_b(0xff);
                        self.rtc.lines(b & 1 != 0, b & 2 != 0, b & 4 != 0);
                        self.adb.set_state(b >> 4 & 3, self.now / HALF);
                        self.due[EV_ADB] = self.adb.deadline.saturating_mul(HALF);
                        if b & 0x40 != 0 {
                            self.video_irq = false;
                        }
                    }
                    _ => {}
                }
            }
            None => {
                let pins_b = self.rtc.data_out as u8 | (self.adb.int_high as u8) << 3 | 0xf6;
                result = self.via1.read(reg, tick, 0xff, pins_b);
            }
        }
        self.vias_changed();
        self.pass(1);
        result
    }
    fn via2_access(&mut self, reg: u8, write: Option<u8>) -> u8 {
        self.e_cycle();
        let tick = self.now / E;
        let mut result = 0;
        match write {
            Some(v) => match self.via2.write(reg, tick, v) {
                Effect::PortA => self.map_memory(),
                Effect::PortB => self.powered_off |= self.via2.port_b(0xff) & 4 == 0,
                _ => {}
            },
            None => {
                let slots = 0x3f & !((self.video_irq as u8) << 5);
                // PB3 low tells an SE/30 from a IIx; PB6 low is the speaker.
                result = self.via2.read(reg, tick, 0xc0 | slots, 0xb7);
            }
        }
        self.vias_changed();
        self.pass(1);
        result
    }
    fn sel(&self) -> bool {
        self.via1.port_a(0xff) & 0x20 != 0
    }
    /// A byte across one of the two windows that move SCSI data.
    fn scsi_data(&mut self, wait: bool, write: Option<u8>) -> Result<u8, BusError> {
        self.pass(MEMORY);
        if wait && !self.scsi.ready() {
            self.pass(BUS_TIMEOUT);
            return Err(BusError);
        }
        let v = match write {
            Some(v) => {
                self.scsi.write(0, true, v);
                0
            }
            None => self.scsi.read(0, true),
        };
        self.scsi_changed();
        Ok(v)
    }

    #[cold]
    fn unanswered(&mut self) -> Result<u8, BusError> {
        self.pass(BUS_TIMEOUT);
        Err(BusError)
    }
    /// One byte of the I/O space.
    #[inline(never)]
    fn io(&mut self, addr: u32, write: Option<u8>) -> Result<u8, BusError> {
        if addr >> 24 != 0x50 {
            return self.unanswered();
        }
        let a = addr & 0x1_ffff;
        Ok(match a >> 13 {
            0 => self.via1_access((a >> 9) as u8 & 15, write),
            1 => self.via2_access((a >> 9) as u8 & 15, write),
            2 => {
                let wait = self.scc_ready.saturating_sub(self.now);
                self.pass(wait + MEMORY);
                self.scc_ready = self.now + SCC_RECOVERY;
                let (ch, data) = ((a >> 1 & 1) as usize, a & 4 != 0);
                let now = self.now / HALF;
                let v = match write {
                    Some(v) => {
                        self.scc.write(ch, data, v, now);
                        0
                    }
                    None => self.scc.read(ch, data),
                };
                self.due[EV_SCC] = self.scc.next_event().saturating_mul(HALF);
                self.reschedule();
                v
            }
            3 => self.scsi_data(true, write)?,
            8 => {
                self.pass(MEMORY);
                let reg = (a >> 4) as u8 & 7;
                let v = match write {
                    Some(v) => {
                        self.scsi.write(reg, false, v);
                        0
                    }
                    None => self.scsi.read(reg, false),
                };
                self.scsi_changed();
                v
            }
            9 => self.scsi_data(false, write)?,
            10 => match write {
                Some(v) => {
                    self.pass(MEMORY);
                    self.asc.write(a, v);
                    self.asc_changed();
                    0
                }
                None => {
                    self.pass(MEMORY + 1);
                    self.asc.read(a)
                }
            },
            11 => {
                self.pass(MEMORY);
                let (reg, sel, now) = ((a >> 9) as u8 & 15, self.sel(), self.now / HALF);
                match write {
                    Some(v) => {
                        self.swim.write(reg, sel, now, v);
                        0
                    }
                    None => self.swim.read(reg, sel, now),
                }
            }
            _ => return self.unanswered(),
        })
    }

    // ---- memory -----------------------------------------------------------------------

    /// VIA2 PA7 and PA6 tell the GLUE how big bank A is.
    fn map_memory(&mut self) {
        let span = self.span();
        self.flat = if self.bank_a == span { self.ram.len() } else { self.bank_a.min(span) };
    }
    fn span(&self) -> usize {
        1 << (20 + 2 * (self.via2.port_a(0xff) >> 6))
    }
    /// Where an address below $40000000 lands in RAM.
    #[inline(always)]
    fn ram_index(&self, addr: u32) -> Option<usize> {
        let a = addr as usize;
        if a < self.flat { Some(a) } else { self.ram_mirror(a) }
    }
    #[inline(never)]
    fn ram_mirror(&self, a: usize) -> Option<usize> {
        let (span, size_b) = (self.span(), self.ram.len() - self.bank_a);
        if a & span == 0 {
            Some(a & (span - 1) & (self.bank_a - 1))
        } else {
            (size_b != 0).then(|| self.bank_a + (a & (span - 1) & (size_b - 1)))
        }
    }
    #[inline(always)]
    fn rom_index(&self, addr: u32) -> Option<usize> {
        let r = addr >> 28;
        (r == 4 || self.overlay && r < 4).then_some(addr as usize & 0x3_ffff)
    }
    /// Slot $E: 64 KB of video RAM in two places, and the declaration ROM.
    fn slot(&self, addr: u32) -> Option<Result<usize, usize>> {
        match addr >> 16 {
            0xfe00 | 0xfee0 => Some(Ok(addr as usize & 0xffff)),
            0xfeff => Some(Err(addr as usize & 0x1fff)),
            _ => None,
        }
    }
    #[inline(never)]
    fn slow_read(&mut self, addr: u32, size: u32) -> Result<u32, BusError> {
        match addr >> 28 {
            0..=3 => {
                self.pass(MEMORY);
                Ok(u32::MAX >> (32 - 8 * size)) // empty bank
            }
            5 => {
                let mut v = 0;
                for i in 0..size {
                    v = v << 8 | self.io(addr + i, None)? as u32;
                }
                Ok(v)
            }
            _ => {
                let Some(place) = self.slot(addr) else { return self.unanswered().map(u32::from) };
                self.pass(MEMORY);
                Ok(match place {
                    Ok(i) => get(&self.vram, i, size),
                    Err(i) => get(VIDEO_ROM, i, size),
                })
            }
        }
    }
    #[inline(never)]
    fn slow_write(&mut self, addr: u32, size: u32, data: u32) -> Result<(), BusError> {
        match addr >> 28 {
            0..=4 => self.pass(MEMORY),
            5 => {
                for i in 0..size {
                    self.io(addr + i, Some((data >> (8 * (size - 1 - i))) as u8))?;
                }
            }
            _ => {
                let Some(place) = self.slot(addr) else { return self.unanswered().map(|_| ()) };
                self.pass(MEMORY);
                if let Ok(i) = place {
                    put(&mut self.vram, i, size, data);
                }
            }
        }
        Ok(())
    }
}

#[inline(always)]
fn get(m: &[u8], i: usize, size: u32) -> u32 {
    if size == 4 {
        return u32::from_be_bytes(m[i..i + 4].try_into().unwrap());
    }
    m[i..i + size as usize].iter().fold(0, |v, &b| v << 8 | b as u32)
}
#[inline(always)]
fn put(m: &mut [u8], i: usize, size: u32, v: u32) {
    if size == 4 {
        return m[i..i + 4].copy_from_slice(&v.to_be_bytes());
    }
    m[i..i + size as usize].copy_from_slice(&v.to_be_bytes()[4 - size as usize..]);
}

impl Bus32 for Se30Bus {
    #[inline]
    fn read(&mut self, addr: u32, size: u32, _fc: u8) -> Result<u32, BusError> {
        if let Some(i) = self.rom_index(addr) {
            self.pass(MEMORY);
            return Ok(get(&self.rom, i, size));
        }
        if addr < 0x4000_0000 {
            if let Some(i) = self.ram_index(addr) {
                self.pass(MEMORY);
                return Ok(get(&self.ram, i, size));
            }
        }
        self.slow_read(addr, size)
    }
    #[inline]
    fn write(&mut self, addr: u32, size: u32, _fc: u8, data: u32) -> Result<(), BusError> {
        if addr < 0x4000_0000 && !self.overlay {
            if let Some(i) = self.ram_index(addr) {
                self.pass(MEMORY);
                put(&mut self.ram, i, size, data);
                return Ok(());
            }
        }
        self.slow_write(addr, size, data)
    }
    #[inline]
    fn cacheable(&self, addr: u32) -> bool {
        addr < 0x5000_0000
    }
    #[inline]
    fn idle(&mut self, clocks: u32) {
        self.pass(clocks as u64);
    }
    #[inline]
    fn now(&self) -> u64 {
        self.now
    }
    #[inline]
    fn ipl(&mut self) -> u8 {
        if self.interrupt_switch {
            7
        } else if self.scc.irq() {
            4
        } else if self.via2.irq() {
            2
        } else {
            self.via1.irq() as u8
        }
    }
    fn interrupt_ack(&mut self, level: u8) -> u8 {
        if level == 7 {
            self.interrupt_switch = false;
        }
        self.pass(4);
        24 + level
    }
    fn reset_devices(&mut self) {
        self.via1.reset();
        self.via2.reset();
        self.scc.reset();
        self.swim.reset();
        self.scsi.reset();
        self.asc.reset();
        self.overlay = true;
        self.video_irq = false;
        self.adb.set_state(3, self.now / HALF);
        self.map_memory();
        self.vias_changed();
    }
}
