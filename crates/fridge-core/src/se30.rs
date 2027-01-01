//! Macintosh SE/30, and the Macintosh II, whose chips it took over.
//!
//! Time is in clocks of the 15.6672 MHz processor: 704 to a scan line of the
//! SE/30, 370 lines to a frame. The II has no picture of its own, only slots for
//! cards, and ours is always in one of them. Its 68020 has no memory management.
//! Instead a chip, the AMU, can switch to the 24-bit addresses of old programs.

use crate::card::Card;
use crate::io::{self, Io};
use crate::iwm::Drive;
use crate::machine::{Machine, Picture, BLACK_ON_WHITE};
use crate::pace::{self, Pace};
use crate::rtc::Rtc;
use crate::scsi::Scsi;
use crate::via::{self, Effect, Via};
use fridge_cpu::m68030::Cpu;
use fridge_cpu::state;
use fridge_cpu::state::{Loaded, Part, Reader, State};
use fridge_cpu::{Bus32, BusError};

pub const CLOCK_HZ: u64 = 15_667_200;
pub const LINE: u64 = 704;
pub const LINES: u32 = 370;
pub const WIDTH: usize = 512;
pub const HEIGHT: usize = 342;
const E: u64 = 20;
/// Processor clocks per clock of the shared chips.
const HALF: u64 = CLOCK_HZ / io::HZ;
/// Three clocks for an asynchronous bus cycle and one wait state.
const MEMORY: u64 = 4;
/// The address management unit of a Macintosh II takes one more: "the average RAM
/// 32-bit access rate" is 3.13 MHz in Designing Cards and Drivers for the Macintosh
/// II and Macintosh SE, and a fifth of the clock is 3.13 MHz.
const MEMORY_II: u64 = MEMORY + 1;
/// The screen's memory is two chips of 64K x 4 bits, so a bus cycle should move
/// one byte. Worked out from the chips, not measured.
const fn vram_time(size: u32) -> u64 {
    MEMORY * size as u64
}
/// The GLUE keeps SCC accesses 2.2 microseconds apart.
const SCC_RECOVERY: u64 = 35;
/// How long an unanswered access lasts. The real time is not published.
const BUS_TIMEOUT: u64 = 256;

/// The end of a scan line, or the next picture of the card.
const EV_LINE: usize = 0;
const EV_VIA2: usize = 1;
const EV_IO: usize = 2;

/// Our own declaration ROM, built from tools/se30video.
const VIDEO_ROM: &[u8; 0x2000] = include_bytes!("se30video.bin");

pub struct Se30Bus {
    pub now: u64,
    pace: Pace,
    next: u64,
    due: [u64; 3],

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
    video_irq: bool,
    scc_ready: u64,

    pub io: Io,
    pub via2: Via,
    pub interrupt_switch: bool,
    level: u8,
    /// The Mac has switched itself off.
    pub powered_off: bool,

    /// Only in a Macintosh II.
    slots: Option<Box<Slots>>,
    /// The AMU takes addresses to have 24 bits.
    short: bool,
}

/// What a Macintosh II has in place of the SE/30's video.
struct Slots {
    card: Card,
    /// Its interrupt line, as the GLUE last saw it.
    line: u8,
}
const CARD_SLOT: u32 = 9;

/// With a 68030 it is an SE/30, and with a 68020 a Macintosh II.
pub struct MacGlue<const G: u32> {
    pub cpu: Cpu<G>,
    pub bus: Se30Bus,
}
pub type MacSe30 = MacGlue<30>;
pub type MacIi = MacGlue<20>;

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

impl<const G: u32> MacGlue<G> {
    const II: bool = G == 20;

    pub fn new(rom: Vec<u8>, ram_size: usize) -> Result<Self, String> {
        let name = if Self::II { "II" } else { "SE/30" };
        if rom.len() != 0x4_0000 {
            return Err(format!("a Macintosh {name} ROM is 256 KB, this file is {} KB", rom.len() / 1024));
        }
        let megabytes = ram_size >> 20;
        let (a, _) = (ram_size & 0xf_ffff == 0 && (megabytes <= 8 || !Self::II))
            .then(|| banks(megabytes))
            .flatten()
            .ok_or(if Self::II {
                "a Macintosh II takes 1, 2, 4, 5 or 8 MB of memory"
            } else {
                "a Macintosh SE/30 takes 1, 2, 4, 5, 8, 16, 17, 20, 32, 64, 68, 80 or 128 MB of memory"
            })?;
        let mut bus = Se30Bus {
            now: 0,
            pace: Pace::default(),
            next: 0,
            due: [u64::MAX; 3],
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
            video_irq: false,
            scc_ready: 0,
            io: Io::new(false),
            via2: Via::new(),
            interrupt_switch: false,
            level: 0,
            powered_off: false,
            slots: Self::II.then(|| Box::new(Slots { card: Card::with_window(CARD_SLOT, CLOCK_HZ), line: 0 })),
            short: false,
        };
        bus.due[EV_LINE] = bus.slots.as_ref().map_or(LINE, |s| s.card.due);
        // Its own ROM knows only 800K floppies. With the SE/30's, which was sold as an
        // upgrade together with new drives, it takes 1.44 MB ones.
        if Self::II && bus.rom[..4] != [0x97, 0x22, 0x11, 0x36] {
            bus.io.swim.iwm.drives.iter_mut().for_each(|d| d.superdrive = false);
        }
        bus.map_memory();
        bus.reschedule();
        let mut m = Self { cpu: Cpu::new(), bus };
        m.cpu.reset(&mut m.bus);
        Ok(m)
    }
    fn card(&self) -> Option<&Card> {
        self.bus.slots.as_ref().map(|s| &s.card)
    }
}

impl<const G: u32> Machine for MacGlue<G>
where
    Self: State,
{
    fn clock_hz(&self) -> u64 {
        CLOCK_HZ
    }
    fn now(&self) -> u64 {
        self.bus.now
    }
    fn frames(&self) -> u64 {
        self.card().map_or(self.bus.frames, |c| c.frames)
    }
    fn frame_clocks(&self) -> u64 {
        self.card().map_or(LINE * LINES as u64, |c| c.frame_clocks())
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
        let f = self.frames();
        while self.frames() == f {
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
    fn interrupt(&mut self, down: bool) {
        self.bus.interrupt_switch = down;
        self.bus.reschedule();
    }
    fn halted(&self) -> bool {
        self.cpu.is_halted()
    }

    fn picture(&self) -> Picture<'_> {
        if let Some(card) = self.card() {
            return card.picture();
        }
        Picture {
            width: WIDTH,
            height: HEIGHT,
            depth: 1,
            row_bytes: WIDTH / 8,
            pixels: &self.bus.screen,
            palette: &BLACK_ON_WHITE,
        }
    }
    fn picture_changed(&mut self) -> bool {
        self.bus.slots.as_mut().is_none_or(|s| s.card.changed())
    }
    /// The Macintosh II always has it.
    fn install_card(&mut self) -> bool {
        Self::II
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
        self.cpu.forget_data();
        let addr = if self.bus.short { addr & 0xff_ffff } else { addr };
        let i = (addr as usize).min(self.bus.ram.len());
        &mut self.bus.ram[i..]
    }
    fn ram_at(&mut self, addr: u32) -> &[u8] {
        self.ram_at_mut(addr)
    }
    fn pc(&self) -> u32 {
        self.cpu.pc
    }
    /// Assumes the two memory maps that the Mac OS sets up.
    fn opcode(&mut self) -> Option<u16> {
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
        ) + &self.card().map_or(String::new(), |c| format!("\n24-bit addresses {}, {}", self.bus.short, c.describe()))
    }
}

impl Se30Bus {
    // ---- time ------------------------------------------------------------------

    /// Decided whenever a chip was touched or an event is over.
    fn interrupt_level(&self) -> u8 {
        if self.interrupt_switch {
            7
        } else if self.io.scc.irq() {
            4
        } else if self.via2.irq() {
            2
        } else {
            self.io.via1.irq() as u8
        }
    }
    fn reschedule(&mut self) {
        self.level = self.interrupt_level();
        self.due[EV_IO] = self.io.next().saturating_mul(HALF);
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
                EV_VIA2 => {
                    // VIA2's timer 1 makes the 60.15 Hz tick on its PB7, which
                    // is wired to VIA1.
                    let was = self.tick_line();
                    self.via2.advance(at / E);
                    let is = self.tick_line();
                    if was != is && is == self.io.via1.ca1_rising() {
                        self.io.via1.raise(via::IRQ_CA1);
                    }
                    self.via2_changed();
                }
                _ => {
                    self.io.run(at / HALF);
                    self.io_changed();
                }
            }
            self.reschedule();
        }
    }
    fn tick_line(&self) -> bool {
        self.via2.port_b(0xff) & 0x80 != 0
    }
    fn via2_changed(&mut self) {
        self.due[EV_VIA2] = self.via2.next_tick().saturating_mul(E);
        self.reschedule();
    }
    /// After anything that touched the shared chips.
    fn io_changed(&mut self) {
        self.via2.raise(self.io.take_edges());
        self.reschedule();
    }

    /// The VIA sees a slot's line change, not that it is low.
    fn card_changed(&mut self) {
        let Some(s) = &mut self.slots else { return };
        let line = s.card.slot_bit();
        if line & !std::mem::replace(&mut s.line, line) != 0 {
            self.via2.raise(via::IRQ_CA1);
        }
        self.reschedule();
    }
    fn end_of_line(&mut self, at: u64) {
        if let Some(s) = &mut self.slots {
            s.card.event();
            self.due[EV_LINE] = s.card.due;
            return self.card_changed();
        }
        let line = self.line as usize;
        if line < HEIGHT {
            // Taken to be as on the compact Macs: 1 selects the main screen.
            let main = self.io.via1.port_a(0xff) & 0x40 != 0;
            let from = if main { 0x8040 } else { 0x40 } + line * 64;
            self.building[line * 64..][..64].copy_from_slice(&self.vram[from..][..64]);
        }
        self.due[EV_LINE] = at + LINE;
        self.line += 1;
        if self.line == HEIGHT as u32 {
            std::mem::swap(&mut self.screen, &mut self.building);
            self.frames += 1;
            if self.io.via1.port_b(0xff) & 0x40 == 0 && !self.video_irq {
                self.video_irq = true;
                self.via2.raise(via::IRQ_CA1);
            }
        } else if self.line == LINES {
            self.line = 0;
        }
    }

    // ---- devices ----------------------------------------------------------------------

    /// The GLUE runs VIA accesses in step with the E clock.
    fn e_cycle(&mut self) {
        let p = self.now % E;
        self.pass(if p <= E / 2 { E - p } else { 2 * E - p } - 1);
    }
    fn via1_access(&mut self, reg: u8, write: Option<u8>) -> u8 {
        self.e_cycle();
        // A6 low: a Macintosh II, or a IIx. Its ROM looks for the floppy chip by it.
        let pins = if self.slots.is_some() { 0xbf } else { 0xff };
        let result = self.io.via1(reg, self.now / HALF, pins, write);
        if write.is_some() {
            self.overlay = self.io.via1.port_a(0xff) & 0x10 != 0;
            if self.io.via1.port_b(0xff) & 0x40 != 0 {
                self.video_irq = false;
            }
        }
        self.io_changed();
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
                Effect::PortB => {
                    let pins = self.via2.port_b(0xff);
                    self.powered_off |= pins & 4 == 0;
                    self.short = self.slots.is_some() && pins & 8 == 0;
                }
                _ => {}
            },
            None => {
                let (lines, pins) = match &self.slots {
                    // PB3 low tells an SE/30 from a IIx; PB6 low is the speaker.
                    None => ((self.video_irq as u8) << 5, 0xb7),
                    Some(s) => (s.line, 0xbf),
                };
                result = self.via2.read(reg, tick, 0xff & !lines, pins);
            }
        }
        self.via2_changed();
        self.pass(1);
        result
    }
    /// A byte across one of the two windows that move SCSI data.
    fn scsi_data(&mut self, wait: bool, write: Option<u8>) -> Result<u8, BusError> {
        self.pass(self.memory());
        if wait && !self.io.scsi.ready() {
            self.pass(BUS_TIMEOUT);
            return Err(BusError);
        }
        Ok(self.io.scsi(0, true, write))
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
        let reg = (a >> 9) as u8 & 15;
        self.hold(match a >> 13 {
            0 | 1 => pace::after_via(reg, write.is_some()),
            11 => pace::AFTER_FLOPPY,
            _ => pace::AFTER_CHIP,
        });
        let v = match a >> 13 {
            0 => return Ok(self.via1_access(reg, write)),
            1 => return Ok(self.via2_access(reg, write)),
            2 => {
                let wait = self.scc_ready.saturating_sub(self.now);
                self.pass(wait + self.memory());
                self.scc_ready = self.now + SCC_RECOVERY;
                self.io.scc(a, self.now / HALF, write)
            }
            3 => self.scsi_data(true, write)?,
            8 => {
                self.pass(self.memory());
                self.io.scsi((a >> 4) as u8 & 7, false, write)
            }
            9 => self.scsi_data(false, write)?,
            10 => {
                self.pass(self.memory() + write.is_none() as u64);
                self.io.asc(a, write)
            }
            11 => {
                self.pass(self.memory());
                self.io.swim(reg, self.now / HALF, write)
            }
            _ => return self.unanswered(),
        };
        self.io_changed();
        Ok(v)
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
        if a < self.flat {
            Some(a)
        } else {
            self.ram_mirror(a)
        }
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
    /// Clocks of a bus cycle.
    #[inline(always)]
    fn memory(&self) -> u64 {
        if self.slots.is_some() {
            MEMORY_II
        } else {
            MEMORY
        }
    }
    /// What the AMU makes of an address with 24 bits.
    #[inline(never)]
    fn lengthen(&self, addr: u32) -> u32 {
        let low = addr & 0xf_ffff;
        match addr >> 20 & 15 {
            n @ 0..8 => n << 20 | low,
            8 => 0x4000_0000 | low,
            15 => 0x5000_0000 | low,
            slot => 0xf000_0000 | slot << 24 | low,
        }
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
        if let Some(s) = self.slots.as_deref().filter(|s| s.card.here(addr)) {
            let v = s.card.read(addr, size);
            self.cpu(self.memory());
            return Ok(v);
        }
        match addr >> 28 {
            0..=3 => {
                self.pass(self.memory());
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
                let Some(place) = self.slot(addr).filter(|_| self.slots.is_none()) else {
                    return self.unanswered().map(u32::from);
                };
                // The video ROM is a single byte-wide chip too.
                self.pass(vram_time(size));
                Ok(match place {
                    Ok(i) => get(&self.vram, i, size),
                    Err(i) => get(VIDEO_ROM, i, size),
                })
            }
        }
    }
    #[inline(never)]
    fn slow_write(&mut self, addr: u32, size: u32, data: u32) -> Result<(), BusError> {
        if let Some(s) = self.slots.as_deref_mut().filter(|s| s.card.here(addr)) {
            if s.card.write(addr, size, data) {
                self.card_changed();
            }
            self.cpu(self.memory());
            return Ok(());
        }
        match addr >> 28 {
            0..=4 => self.pass(self.memory()),
            5 => {
                for i in 0..size {
                    self.io(addr + i, Some((data >> (8 * (size - 1 - i))) as u8))?;
                }
            }
            _ => {
                let Some(place) = self.slot(addr).filter(|_| self.slots.is_none()) else {
                    return self.unanswered().map(|_| ());
                };
                self.pass(vram_time(size));
                if let Ok(i) = place {
                    put(&mut self.vram, i, size, data);
                }
            }
        }
        Ok(())
    }
}

#[inline(always)]
pub(crate) fn get(m: &[u8], i: usize, size: u32) -> u32 {
    if size == 4 {
        return u32::from_be_bytes(m[i..i + 4].try_into().unwrap());
    }
    m[i..i + size as usize].iter().fold(0, |v, &b| v << 8 | b as u32)
}
#[inline(always)]
pub(crate) fn put(m: &mut [u8], i: usize, size: u32, v: u32) {
    if size == 4 {
        return m[i..i + 4].copy_from_slice(&v.to_be_bytes());
    }
    m[i..i + size as usize].copy_from_slice(&v.to_be_bytes()[4 - size as usize..]);
}

impl Bus32 for Se30Bus {
    #[inline]
    fn read(&mut self, addr: u32, size: u32, _fc: u8) -> Result<u32, BusError> {
        let addr = if self.short { self.lengthen(addr) } else { addr };
        if let Some(i) = self.rom_index(addr) {
            self.cpu(self.memory());
            return Ok(get(&self.rom, i, size));
        }
        if addr < 0x4000_0000 {
            if let Some(i) = self.ram_index(addr) {
                self.cpu(self.memory());
                return Ok(get(&self.ram, i, size));
            }
        }
        self.slow_read(addr, size)
    }
    #[inline]
    fn write(&mut self, addr: u32, size: u32, _fc: u8, data: u32) -> Result<(), BusError> {
        let addr = if self.short { self.lengthen(addr) } else { addr };
        if addr < 0x4000_0000 && !self.overlay {
            if let Some(i) = self.ram_index(addr) {
                self.cpu(self.memory());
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
        self.cpu(clocks as u64);
    }
    #[inline]
    fn now(&self) -> u64 {
        self.now
    }
    fn processor_clocks(&self) -> u64 {
        self.now + self.pace.saved
    }
    #[inline]
    fn ipl(&mut self) -> u8 {
        self.level
    }
    fn interrupt_ack(&mut self, level: u8) -> u8 {
        if level == 7 {
            self.interrupt_switch = false;
            self.level = self.interrupt_level();
        }
        self.pass(4);
        24 + level
    }
    fn reset_devices(&mut self) {
        self.io.reset(self.now / HALF);
        self.via2.reset();
        self.overlay = true;
        self.video_irq = false;
        self.short = false;
        if let Some(s) = &mut self.slots {
            s.card.reset();
            s.line = 0;
        }
        self.map_memory();
        self.via2_changed();
    }
}

state!(Se30Bus { now, pace, next, due, bank_a, flat, overlay, line, screen, building, frames, video_irq, scc_ready, io, via2, interrupt_switch, level, powered_off; part ram, vram; skip rom, slots, short });
state!(MacSe30 { cpu, bus });
state!(Slots { card, line });

/// The SE/30's, and then what it does not have.
impl State for MacIi {
    fn save(&self, out: &mut Vec<u8>) {
        self.cpu.save(out);
        self.bus.save(out);
        self.bus.slots.save_part(out);
        self.bus.short.save(out);
    }
    fn load(&mut self, from: &mut Reader) -> Loaded {
        self.cpu.load(from)?;
        self.bus.load(from)?;
        self.bus.slots.load_part(from)?;
        self.bus.short.load(from)
    }
}
