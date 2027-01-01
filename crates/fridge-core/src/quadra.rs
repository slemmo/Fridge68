//! Macintosh Quadra 605, 700 and 800.
//!
//! Time is in clocks of the processor. In the 800 the MEMC chip runs the memory
//! and makes the picture, and the IOSB chip holds both VIAs, sound and floppy
//! control. The 700 has separate chips for all that, with the MCU (also called
//! Orwell) for the memory. The 605 is an 800 made simpler: MEMCjr and PrimeTime do the
//! same, Cuda has the keyboard and clock, and its 68LC040 has no floating point.
//! The 53C96 has its own window for data in all.

use crate::card::Card;
use crate::cuda::Cuda;
use crate::dafb::{Clock, Dafb};
use crate::easc::Easc;
use crate::ethernet::Cable;
use crate::io::{self, Io};
use crate::iwm::Drive;
use crate::machine::{Machine, Picture};
use crate::manager::Helper;
use crate::model::Model;
use crate::pace::{self, Pace};
use crate::rtc::Rtc;
use crate::screen::Monitor;
use crate::scsi::Scsi;
use crate::scsi96::Scsi96;
use crate::se30::{get, put};
use crate::sonic::{self, Sonic};
use crate::via::{self, Effect, Via};
use fridge_cpu::state;
use fridge_cpu::{Bus32, BusError, M68040};

// Clocks per access. Apple published none of these; they are estimates from
// the speed of the memory chips.
const RAM_READ: u64 = 5;
const RAM_WRITE: u64 = 4;
const RAM_LINE: u64 = 8;
const ROM_READ: u64 = 7;
const ROM_LINE: u64 = 22;
const VRAM_READ: u64 = 7;
const VRAM_WRITE: u64 = 4;
const DEVICE: u64 = 12;
const SCSI_DATA: u64 = 6;
const BUS_TIMEOUT: u64 = 600;

const ROM_SIZE: usize = 0x10_0000;
/// Memory banks sit at multiples of 4 MB.
const UNIT: usize = 4 << 20;
const NOTHING: u32 = u32::MAX;

/// The last slot, which all of them have.
const CARD_SLOT: u32 = 14;

const EV_VIDEO: usize = 0;
const EV_IO: usize = 1;
const EV_SCSI: usize = 2;
const EV_VIA2: usize = 3;
const EV_SONIC: usize = 4;
const EV_CARD: usize = 5;

/// What differs between the boards.
struct Board {
    name: &'static str,
    hz: u64,
    /// Clocks of the shared chips in 15625 processor clocks.
    chips: u64,
    /// The SCC wants 2.2 microseconds between accesses.
    scc_recovery: u64,
    /// The model's identity on port A of VIA1.
    pins_a: u8,
    /// What reads at the very end of the I/O space, in Macs that have it.
    id: u32,
    memory: Memory,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Memory {
    Mcu,
    Memc,
    MemcJr,
}
impl Board {
    /// The two big chips of the later Quadras, or many smaller ones.
    fn memc(&self) -> bool {
        self.memory != Memory::Mcu
    }
}
const Q605: Board = Board {
    name: "Quadra 605",
    hz: 25_000_000,
    chips: 4896,
    scc_recovery: 55,
    pins_a: 0xff,
    id: 0xa55a_2225,
    memory: Memory::MemcJr,
};
const Q700: Board = Board {
    name: "Quadra 700",
    hz: 25_000_000,
    chips: 4896,
    scc_recovery: 55,
    pins_a: 0xc1,
    id: 0,
    memory: Memory::Mcu,
};
const Q800: Board = Board {
    name: "Quadra 800",
    hz: 33_333_333,
    chips: 3672,
    scc_recovery: 73,
    // Identity on PA6, PA4, PA2 and PA1: 0 1 0 1.
    pins_a: 0xbb,
    id: 0xa55a_2bad,
    memory: Memory::Memc,
};

/// The memory controller of the Quadra 700. Every bit of its settings has a
/// long word of its own, and they count only after a write to a strobe.
#[derive(Default)]
struct Mcu {
    staged: u64,
    /// Where banks B to D begin, six bits each, in units of 4 MB.
    banks: u32,
}
impl Mcu {
    fn new() -> Self {
        Self { staged: 0, banks: 0x30810 }
    }
    fn write(&mut self, a: u32, v: u32) {
        match a >> 2 & 63 {
            r @ 0..=33 => self.staged = self.staged & !(1 << r) | (v as u64 & 1) << r,
            40 => self.banks = self.staged as u32 & 0x3_ffff,
            _ => {}
        }
    }
    fn read(&self, a: u32) -> u32 {
        (self.staged >> (a >> 2 & 63) & 1) as u32
    }
}

/// Main memory as other masters of the bus than the processor see it.
struct Direct<'a> {
    ram: &'a mut [u8],
    map: &'a [u32; 256],
}
impl sonic::Memory for Direct<'_> {
    fn get(&mut self, addr: u32) -> u8 {
        ram_index(self.map, addr).map_or(0xff, |i| self.ram[i])
    }
    fn put(&mut self, addr: u32, v: u8) {
        if let Some(i) = ram_index(self.map, addr) {
            self.ram[i] = v;
        }
    }
}
#[inline(always)]
fn ram_index(map: &[u32; 256], addr: u32) -> Option<usize> {
    if addr >> 30 != 0 {
        return None;
    }
    let base = map[(addr >> 22) as usize];
    (base != NOTHING).then_some(base as usize + (addr as usize & (UNIT - 1)))
}

pub struct QuadraBus {
    board: &'static Board,
    pub now: u64,
    pace: Pace,
    next: u64,
    /// Our own graphics card, in place of the built-in video.
    card: Option<Box<Card>>,
    due: [u64; 6],

    ram: Vec<u8>,
    /// Size of each bank and where it begins in `ram`.
    banks: Vec<(usize, usize)>,
    /// Where each 4 MB of the first gigabyte lands in `ram`.
    map: [u32; 256],
    memc: [u32; 32],
    mcu: Mcu,
    rom: Vec<u8>,
    overlay: bool,

    pub io: Io,
    pub via2: Via,
    slot_irq: bool,
    dafb: Dafb,
    scsi96: Scsi96,
    scsi_irq: bool,
    sonic: Sonic,
    iosb: [u8; 32],
    kiwi: [u32; 64],
    scc_ready: u64,
    pub interrupt_switch: bool,
    level: u8,
    pub powered_off: bool,
    restart: bool,
}

pub struct MacQuadra {
    pub cpu: M68040,
    pub bus: QuadraBus,
}

/// The modules in the four sockets for a total in megabytes; 8 are soldered in.
fn modules(mb: usize) -> Option<&'static [usize]> {
    Some(match mb {
        8 => &[],
        12 => &[4],
        16 => &[8],
        24 => &[16],
        32 => &[16, 8],
        40 => &[32],
        72 => &[32, 32],
        136 => &[32, 32, 32, 32],
        _ => return None,
    })
}

impl MacQuadra {
    pub fn new(model: Model, rom: Vec<u8>, ram_size: usize) -> Result<Self, String> {
        let board = match model {
            Model::Quadra605 => &Q605,
            Model::Quadra700 => &Q700,
            _ => &Q800,
        };
        if rom.len() != ROM_SIZE {
            return Err(format!("a {} ROM is 1024 KB, this file is {} KB", board.name, rom.len() / 1024));
        }
        let mut banks = vec![(0, 0); 10];
        let mut at = 0;
        let mut fit = |bank: usize, mb: usize| {
            banks[bank] = (mb << 20, at);
            at += mb << 20;
        };
        fit(0, 4);
        if board.memory == Memory::Memc {
            let sockets = (ram_size & 0xf_ffff == 0)
                .then(|| modules(ram_size >> 20))
                .flatten()
                .ok_or("a Quadra 800 takes 8, 12, 16, 24, 32, 40, 72 or 136 MB of memory")?;
            fit(1, 4);
            for (i, &m) in sockets.iter().enumerate() {
                // 8 and 32 MB modules have two sides.
                let sides = if m == 8 || m == 32 { 2 } else { 1 };
                (0..sides).for_each(|s| fit(2 + 2 * i + s, m / sides));
            }
        } else if board.memory == Memory::MemcJr {
            // One module, with two sides if it has 8 or 32 MB.
            match ram_size >> 10 {
                0x1000 => {}
                0x2000 => fit(1, 4),
                0x3000 => (1..3).for_each(|b| fit(b, 4)),
                0x5000 => fit(1, 16),
                0x9000 => (1..3).for_each(|b| fit(b, 16)),
                _ => return Err("a Quadra 605 takes 4, 8, 12, 20 or 36 MB of memory".into()),
            }
        } else {
            // Four equal modules of 1 or 4 MB beside what is soldered in.
            match ram_size >> 10 {
                0x1000 => {}
                0x2000 => fit(1, 4),
                0x5000 => fit(1, 16),
                _ => return Err("a Quadra 700 takes 4, 8 or 20 MB of memory".into()),
            }
        }
        let mut memc = [0; 32];
        if board.memory == Memory::Memc {
            (0..10).for_each(|b| memc[1 + b] = 0x100 + 0x10 * b as u32);
        } else {
            (0..5).for_each(|b| memc[1 + b] = 0x40 * b as u32);
        }
        memc[11] = 0xff;
        let mut io = Io::new(true);
        io.easc = Some(Easc::new(if board.memc() { 0xbb } else { 0xb0 }));
        if board.memory == Memory::MemcJr {
            io.helper = Some(Box::new(Cuda::new()));
        }
        let clock = match board.memory {
            Memory::Mcu => Clock::Dp8531,
            Memory::Memc => Clock::Memc,
            Memory::MemcJr => Clock::MemcJr,
        };
        let mut bus = QuadraBus {
            board,
            now: 0,
            pace: Pace::default(),
            next: 0,
            card: None,
            due: [u64::MAX; 6],
            ram: vec![0; ram_size],
            banks,
            map: [NOTHING; 256],
            memc,
            mcu: Mcu::new(),
            rom,
            overlay: true,
            io,
            via2: Via::new(),
            slot_irq: false,
            dafb: Dafb::new(board.hz, clock),
            scsi96: Scsi96::new(25_000_000),
            scsi_irq: false,
            sonic: Sonic::new(board.hz),
            iosb: [0; 32],
            kiwi: [0; 64],
            scc_ready: 0,
            interrupt_switch: false,
            level: 0,
            powered_off: false,
            restart: false,
        };
        bus.map_banks();
        bus.reschedule();
        let mut m = Self { cpu: M68040::new(), bus };
        m.cpu.fpu.present = board.memory != Memory::MemcJr;
        m.cpu.reset(&mut m.bus);
        Ok(m)
    }
}

impl Machine for MacQuadra {
    fn clock_hz(&self) -> u64 {
        self.bus.board.hz
    }
    fn now(&self) -> u64 {
        self.bus.now
    }
    fn frames(&self) -> u64 {
        self.bus.card.as_ref().map_or(self.bus.dafb.screen.frames, |c| c.frames)
    }
    fn frame_clocks(&self) -> u64 {
        self.bus.card.as_ref().map_or_else(|| self.bus.dafb.frame_clocks(), |c| c.frame_clocks())
    }
    fn instructions(&self) -> u64 {
        self.cpu.instructions
    }
    /// The 605 has a socket that takes a full 68040.
    fn set_fpu(&mut self, present: bool) -> bool {
        let can = present || self.bus.board.memory == Memory::MemcJr;
        if can {
            self.cpu.fpu.present = present;
        }
        can
    }
    fn set_pace(&mut self, step: u32) {
        self.bus.pace.set(step);
    }
    fn step(&mut self) {
        self.cpu.step(&mut self.bus);
        if self.bus.restart {
            self.reset();
        }
    }
    fn run_frame(&mut self) {
        let f = self.frames();
        while self.frames() == f {
            self.step();
        }
    }
    fn reset(&mut self) {
        self.bus.reset_devices();
        self.cpu.reset(&mut self.bus);
    }
    fn powered_off(&self) -> bool {
        self.bus.powered_off || self.bus.io.switched_off()
    }
    fn interrupt(&mut self, down: bool) {
        self.bus.interrupt_switch = down;
        self.bus.reschedule();
    }
    fn halted(&self) -> bool {
        self.cpu.is_halted()
    }

    fn picture(&self) -> Picture<'_> {
        self.bus.card.as_ref().map_or_else(|| self.bus.dafb.picture(), |c| c.picture())
    }
    fn set_monitor(&mut self, m: Monitor) {
        self.bus.dafb.monitor = m;
    }
    fn picture_changed(&mut self) -> bool {
        self.bus.card.as_mut().is_none_or(|c| c.changed())
    }
    fn install_card(&mut self) -> bool {
        self.set_monitor(Monitor::None);
        self.bus.card = Some(Box::new(Card::new(CARD_SLOT, self.bus.board.hz)));
        self.bus.reschedule();
        true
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

    fn ethernet(&mut self) -> Option<&mut Cable> {
        (self.bus.board.memory != Memory::MemcJr).then_some(&mut self.bus.sonic.cable)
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
        let p = self.cpu.peek_translation(&mut self.bus, addr);
        let i = p.and_then(|p| self.bus.ram_index(p)).unwrap_or(0);
        &mut self.bus.ram[i..]
    }
    fn ram_at(&mut self, addr: u32) -> &[u8] {
        let p = self.cpu.peek_translation(&mut self.bus, addr);
        &self.bus.ram[p.and_then(|p| self.bus.ram_index(p)).unwrap_or(0)..]
    }
    fn pc(&self) -> u32 {
        self.cpu.pc
    }
    fn opcode(&mut self) -> Option<u16> {
        let a = self.cpu.pc;
        let v = match a >> 28 {
            4 => &self.bus.rom[a as usize & (ROM_SIZE - 1)..],
            0..=3 => &self.bus.ram[self.bus.ram_index(a)?..],
            _ => return None,
        };
        Some(u16::from_be_bytes([*v.first()?, *v.get(1)?]))
    }
    fn describe(&self) -> String {
        let c = &self.cpu;
        format!(
            "pc {:08x} sr {:04x} vbr {:08x} cacr {:x} halted {} stopped {} overlay {}\nd {:08x?}\na {:08x?}\nmemc {:03x?}\nscsi {:?}\n{}",
            c.pc,
            c.sr(),
            c.vbr,
            c.cacr,
            c.is_halted(),
            c.is_stopped(),
            self.bus.overlay,
            c.d,
            c.a,
            &self.bus.memc[..16],
            self.bus.scsi96,
            self.bus.card.as_ref().map_or_else(|| self.bus.dafb.describe(), |c| c.describe()),
        )
    }
}

impl QuadraBus {
    // ---- time ------------------------------------------------------------------

    /// The time of the shared chips.
    #[inline]
    fn chip_time(&self, now: u64) -> u64 {
        now * self.board.chips / 15625
    }
    /// The first processor clock at or after a time of the shared chips.
    fn cpu_time(&self, chips: u64) -> u64 {
        match chips.checked_mul(15625) {
            Some(v) => v.div_ceil(self.board.chips),
            None => u64::MAX,
        }
    }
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
        self.due[EV_VIDEO] = self.dafb.due;
        self.due[EV_IO] = self.cpu_time(self.io.next());
        self.due[EV_SCSI] = self.cpu_time(self.scsi96.due);
        self.due[EV_VIA2] = self.cpu_time(self.via2.next_tick().saturating_mul(io::E));
        self.due[EV_SONIC] = self.sonic.due();
        self.due[EV_CARD] = self.card.as_ref().map_or(u64::MAX, |c| c.due);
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
        self.pace.hold(self.now + micros * self.board.hz / 1_000_000);
    }
    #[cold]
    #[inline(never)]
    fn events(&mut self) {
        while self.now >= self.next {
            let (i, &at) = self.due.iter().enumerate().min_by_key(|(_, &t)| t).unwrap();
            match i {
                EV_VIDEO => self.dafb.event(),
                EV_IO => {
                    self.io.run(self.chip_time(at));
                    self.restart |= self.io.restart();
                }
                EV_SCSI => self.scsi96.event(),
                EV_VIA2 => self.via2.advance(self.chip_time(at) / io::E),
                EV_CARD => self.card.iter_mut().for_each(|c| c.event()),
                _ => self.sonic.event(self.now, &mut Direct { ram: &mut self.ram, map: &self.map }),
            }
            self.lines_changed();
        }
    }
    /// After anything that may have moved an interrupt line or an event.
    fn lines_changed(&mut self) {
        self.via2.raise(self.io.take_edges());
        let scsi = self.scsi96.irq();
        if scsi & !std::mem::replace(&mut self.scsi_irq, scsi) {
            self.via2.raise(io::SCSI_IRQ);
        }
        let slot = self.slots() != 0x7f;
        if slot & !std::mem::replace(&mut self.slot_irq, slot) {
            self.via2.raise(via::IRQ_CA1);
        }
        self.reschedule();
    }
    /// Interrupt lines of the slots, active low: Ethernet, A to E, video.
    fn slots(&self) -> u8 {
        let card = self.card.as_ref().map_or(0, |c| c.slot_bit());
        0x7f & !(self.sonic.irq() as u8 | (self.dafb.irq() as u8) << 6 | card)
    }

    // ---- devices ----------------------------------------------------------------------

    fn via_access(&mut self, second: bool, reg: u8, write: Option<u8>) -> u8 {
        // In step with the E clock.
        let c = self.chip_time(self.now);
        let p = c % io::E;
        let end = c - p + if p <= io::E / 2 { io::E } else { 2 * io::E };
        self.pass(self.cpu_time(end).saturating_sub(self.now + 1));
        let now = self.chip_time(self.now);
        let v =
            if second { self.via2(reg, now / io::E, write) } else { self.io.via1(reg, now, self.board.pins_a, write) };
        self.lines_changed();
        self.pass(1);
        v
    }
    fn via2(&mut self, reg: u8, tick: u64, write: Option<u8>) -> u8 {
        match write {
            Some(v) => {
                if self.via2.write(reg, tick, v) == Effect::PortB {
                    self.powered_off |= self.via2.port_b(0xff) & 4 == 0 && self.board.memory != Memory::MemcJr;
                }
                0
            }
            None => {
                let v = self.via2.read(reg, tick, 0x80 | self.slots(), 0xff);
                // The data request of the SCSI chip can be seen as it is.
                if reg == 13 {
                    v & !1 | self.scsi96.request(&self.io.scsi) as u8
                } else {
                    v
                }
            }
        }
    }
    /// The window where SCSI data crosses.
    fn scsi_window(&mut self, size: u32, write: Option<u32>) -> Result<u32, BusError> {
        self.pass(SCSI_DATA);
        let limit = self.now + BUS_TIMEOUT;
        while !self.scsi96.request(&self.io.scsi) {
            if self.now >= limit {
                return Err(BusError);
            }
            self.pass(16);
        }
        let mut v = 0;
        for i in 0..size {
            let out = write.map(|w| (w >> (8 * (size - 1 - i))) as u8);
            let more = self.scsi96.request(&self.io.scsi);
            v = v << 8 | if more { self.scsi96.window_byte(&mut self.io.scsi, out) as u32 } else { 0xff };
        }
        let now = self.chip_time(self.now);
        self.scsi96.window_done(&mut self.io.scsi, now);
        self.lines_changed();
        Ok(v)
    }
    /// A register that is a long word: merge or cut out the bytes accessed.
    fn long(addr: u32, size: u32, write: Option<u32>, old: u32) -> u32 {
        let shift = 8 * (4 - (addr & 3) - size);
        let mask = u32::MAX >> (32 - 8 * size);
        match write {
            Some(v) => old & !(mask << shift) | v << shift,
            None => old >> shift & mask,
        }
    }
    #[inline(never)]
    fn io(&mut self, addr: u32, size: u32, write: Option<u32>) -> Result<u32, BusError> {
        let a = addr & 0x3_ffff;
        let window = match a >> 13 {
            // SCSI shares this place with the memory controller in the 700.
            7 if !self.board.memc() && a & 0x1000 != 0 => 8,
            w => w,
        };
        // Chips on eight data lines take the first byte of an access, and put
        // theirs on all four lanes: the ROM tests bit 0 of a long word.
        let byte = write.map(|v| (v >> (8 * (size - 1))) as u8);
        let lanes = 0x0101_0101 >> (8 * (4 - size));
        let reg = (a >> 9) as u8 & 15;
        self.hold(match a >> 13 {
            0 | 1 => pace::after_via(reg, write.is_some()),
            15 => pace::AFTER_FLOPPY,
            _ => pace::AFTER_CHIP,
        });
        if window < 2 {
            return Ok(self.via_access(window == 1, reg, byte) as u32 * lanes);
        }
        if window == 8 && a & 0x100 != 0 {
            return self.scsi_window(size, write);
        }
        self.pass(DEVICE);
        let now = self.chip_time(self.now);
        let v = match window {
            4 | 5 if self.board.memory == Memory::MemcJr => 0,
            4 => {
                const STATION: [u8; 8] = [0x10, 0, 0xe0, 0x90, 0xe0, 0x40, 0, 0x3f];
                return Ok((0..size).fold(0, |v, i| v << 8 | STATION[(a + i) as usize & 7] as u32));
            }
            5 => {
                let r = (a >> 2) as usize & 63;
                // Writing ones to the interrupt status clears it.
                let old = if write.is_some() && r == sonic::ISR { 0 } else { self.sonic.read(r, self.now) };
                let v = Self::long(a, size, write, old as u32);
                if write.is_some() {
                    self.sonic.write(r, v as u16, self.now, &mut Direct { ram: &mut self.ram, map: &self.map });
                }
                self.lines_changed();
                return Ok(v);
            }
            6 => {
                self.pass(self.scc_ready.saturating_sub(self.now));
                self.scc_ready = self.now + self.board.scc_recovery;
                self.io.scc(a, self.chip_time(self.now), byte)
            }
            7 if !self.board.memc() => {
                let v = Self::long(a, size, write, self.mcu.read(a));
                if write.is_some() {
                    self.mcu.write(a, v);
                    self.map_banks();
                }
                return Ok(v);
            }
            7 if self.board.memory == Memory::MemcJr => {
                // Registers have six bits; the last one holds the bits above.
                let r = (a >> 2) as usize & 31;
                if write.is_some() {
                    let v = Self::long(a, size, write, 0);
                    self.memc[r] = if r == 31 { v & 0x3ff } else { self.memc[31] << 6 | v & 63 };
                    self.map_banks();
                } else if r != 31 {
                    self.memc[31] = self.memc[r] >> 6;
                }
                return Ok(Self::long(a, size, None, self.memc[r]));
            }
            7 => {
                let r = (a >> 2) as usize & 15;
                let v = Self::long(a, size, write, self.memc[r]);
                if write.is_some() {
                    self.memc[r] = v;
                    self.map_banks();
                } else if r == 0 {
                    return Ok(v & Self::long(a, size, None, !0xe00));
                }
                return Ok(v);
            }
            8 => match byte {
                Some(v) => {
                    self.scsi96.write((a >> 4) as u8, v, &mut self.io.scsi, now);
                    0
                }
                None => self.scsi96.read((a >> 4) as u8, &mut self.io.scsi, now),
            },
            10 => {
                let mut v = 0;
                for i in 0..size {
                    let out = write.map(|w| (w >> (8 * (size - 1 - i))) as u8);
                    v = v << 8 | self.io.asc(a + i, out) as u32;
                }
                self.lines_changed();
                return Ok(v);
            }
            12 if self.board.memc() => {
                let r = (a >> 8) as usize & 31;
                match byte {
                    Some(v) => {
                        self.iosb[r] = v;
                        0
                    }
                    None => match r {
                        0 => self.iosb[0] & !1,
                        3 => self.iosb[3] & 0x1f | 0x20,
                        _ => self.iosb[r],
                    },
                }
            }
            15 => self.io.swim(reg, now, byte),
            20 => {
                let r = (a >> 2) as usize & 63;
                let v = Self::long(a, size, write, self.kiwi[r]);
                if write.is_some() {
                    self.kiwi[r] = v;
                }
                return Ok(v);
            }
            _ => 0,
        };
        self.lines_changed();
        Ok(v as u32 * lanes)
    }

    // ---- memory -----------------------------------------------------------------------

    fn map_banks(&mut self) {
        self.map = [NOTHING; 256];
        let start = |b: usize| match b {
            _ if self.board.memory == Memory::Memc => self.memc[1 + b] as usize & 0xff,
            _ if self.board.memc() => (self.memc[1 + b] as usize & 0x3ff) >> 2,
            0 => 0,
            _ => (self.mcu.banks >> (6 * (b - 1))) as usize & 63,
        };
        for (b, &(size, at)) in self.banks.iter().enumerate().filter(|(_, b)| b.0 != 0) {
            let from = start(b);
            let others = (0..10).filter(|&o| self.banks[o].0 != 0).map(start);
            let end = others.filter(|&s| s > from).min().unwrap_or(256).min(from + 16);
            for u in from..end {
                self.map[u] = (at + (u - from) * UNIT % size) as u32;
            }
        }
    }
    #[inline(always)]
    fn ram_index(&self, addr: u32) -> Option<usize> {
        ram_index(&self.map, addr)
    }
    #[cold]
    fn unanswered<T>(&mut self) -> Result<T, BusError> {
        self.pass(BUS_TIMEOUT);
        Err(BusError)
    }
    /// Picture memory and its registers, in the space of slot 9.
    fn video(&mut self, addr: u32, size: u32, write: Option<u32>) -> Result<u32, BusError> {
        let a = addr & 0xff_ffff;
        if a < 0x20_0000 {
            let i = a as usize & (self.dafb.vram.len() - 1);
            self.pass(if write.is_some() { VRAM_WRITE } else { VRAM_READ });
            return Ok(match write {
                Some(v) => {
                    put(&mut self.dafb.vram, i, size, v);
                    0
                }
                None => get(&self.dafb.vram, i, size),
            });
        }
        if !(0x80_0000..0x80_0400).contains(&a) {
            return self.unanswered();
        }
        self.pass(DEVICE);
        let v = Self::long(a, size, write, 0);
        // Behind the MEMCjr these have six bits too.
        let jr = self.board.memory == Memory::MemcJr && a & 0x200 == 0;
        let v = match write {
            Some(_) => {
                self.dafb.write(a, if jr { self.memc[31] << 6 | v & 63 } else { v });
                0
            }
            None => {
                let request = self.scsi96.request(&self.io.scsi);
                let v = self.dafb.read(a, request);
                if jr {
                    self.memc[31] = v >> 6;
                }
                Self::long(a, size, None, v)
            }
        };
        self.lines_changed();
        Ok(v)
    }
    #[inline(never)]
    fn slow(&mut self, addr: u32, size: u32, write: Option<u32>) -> Result<u32, BusError> {
        if let Some(card) = self.card.as_deref_mut().filter(|c| c.here(addr)) {
            let v = match write {
                Some(v) => {
                    if card.write(addr, size, v) {
                        self.lines_changed();
                    }
                    0
                }
                None => card.read(addr, size),
            };
            self.cpu(if write.is_some() { RAM_WRITE } else { RAM_READ });
            return Ok(v);
        }
        match addr >> 24 {
            0..=0x3f => {
                self.pass(RAM_READ);
                Ok(u32::MAX >> (32 - 8 * size)) // empty bank
            }
            0x40..=0x4f => {
                self.overlay = false;
                self.pass(ROM_READ);
                Ok(0)
            }
            0x50..=0x53 => self.io(addr, size, write),
            // Read-only: the ROM checks that a write changes nothing.
            0x5f if addr >= 0x5fff_f000 && self.board.id != 0 => {
                self.pass(DEVICE);
                Ok(Self::long(addr, size, None, self.board.id))
            }
            0xf9 => self.video(addr, size, write),
            _ => self.unanswered(),
        }
    }
}

impl Bus32 for QuadraBus {
    #[inline]
    fn read(&mut self, addr: u32, size: u32, _fc: u8) -> Result<u32, BusError> {
        let rom = addr >> 28 == 4;
        if rom || self.overlay && addr < 0x4000_0000 {
            // The first access to the ROM's own place ends the overlay.
            self.overlay &= !rom;
            self.cpu(ROM_READ);
            return Ok(get(&self.rom, addr as usize & (ROM_SIZE - 1), size));
        }
        if let Some(i) = self.ram_index(addr) {
            self.cpu(RAM_READ);
            return Ok(get(&self.ram, i, size));
        }
        self.slow(addr, size, None)
    }
    #[inline]
    fn write(&mut self, addr: u32, size: u32, _fc: u8, data: u32) -> Result<(), BusError> {
        if !self.overlay {
            if let Some(i) = self.ram_index(addr) {
                self.cpu(RAM_WRITE);
                put(&mut self.ram, i, size, data);
                return Ok(());
            }
        }
        self.slow(addr, size, Some(data)).map(|_| ())
    }
    #[inline]
    fn cacheable(&self, addr: u32) -> bool {
        addr < 0x5000_0000 || addr >> 21 == 0xf900_0000 >> 21
    }
    #[inline]
    fn cached_read(&mut self, addr: u32, size: u32) -> u32 {
        if addr >> 28 == 4 || self.overlay && addr < 0x4000_0000 {
            return get(&self.rom, addr as usize & (ROM_SIZE - 1), size);
        }
        match self.ram_index(addr) {
            Some(i) => get(&self.ram, i, size),
            None if addr >> 24 == 0xf9 => get(&self.dafb.vram, addr as usize & (self.dafb.vram.len() - 1), size),
            None => u32::MAX >> (32 - 8 * size),
        }
    }
    #[inline]
    fn cached_write(&mut self, addr: u32, size: u32, data: u32) {
        match self.ram_index(addr) {
            Some(i) if !self.overlay => put(&mut self.ram, i, size, data),
            None if addr >> 24 == 0xf9 => {
                let i = addr as usize & (self.dafb.vram.len() - 1);
                put(&mut self.dafb.vram, i, size, data)
            }
            _ => {}
        }
    }
    #[inline]
    fn line_burst(&mut self, addr: u32, write: bool) {
        let clocks = match addr >> 28 {
            0..=3 => RAM_LINE - write as u64,
            4 => {
                self.overlay = false;
                ROM_LINE
            }
            _ => 4 * if write { VRAM_WRITE } else { VRAM_READ },
        };
        self.cpu(clocks);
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
        self.io.reset(self.chip_time(self.now));
        self.via2.reset();
        self.scsi96.reset();
        let cable = std::mem::take(&mut self.sonic.cable);
        self.sonic = Sonic::new(self.board.hz);
        self.sonic.cable = cable;
        self.card.iter_mut().for_each(|c| c.reset());
        self.overlay = true;
        self.restart = false;
        self.lines_changed();
    }
}

state!(Mcu { staged, banks });
state!(QuadraBus { now, pace, next, due, banks, map, memc, mcu, overlay, io, via2, slot_irq, dafb, scsi96, scsi_irq, sonic, iosb, kiwi, scc_ready, interrupt_switch, level, powered_off, restart; part card, ram; skip board, rom });
state!(MacQuadra { cpu, bus });
