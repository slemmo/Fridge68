//! Power Macintosh 6100/66, the first kind of Power Mac.
//!
//! The HMC runs the memory. AMIC has the interrupts, moves data between chips
//! and memory, and shows a part of main memory as the picture. The small chips
//! are those of the last Quadras. Time is in clocks of the processor.

use crate::amic_net::Packets;
use crate::ariel::Ariel;
use crate::awacs::Awacs;
use crate::card::Card;
use crate::cuda::Cuda;
use crate::ethernet::Cable;
use crate::io::{self, Io};
use crate::iwm::Drive;
use crate::mace::Mace;
use crate::machine::{Machine, Picture};
use crate::manager::Helper;
use crate::newage::Memory;
use crate::pace::{self, Pace};
use crate::rtc::Rtc;
use crate::screen::Monitor;
use crate::scsi::Scsi;
use crate::scsi96::Scsi96;
use crate::sound_in::SoundIn;
use crate::swim3::Swim3;
use fridge_cpu::ppc::{msr, Kind, Page, Ppc, PpcBus};
use fridge_cpu::state::{self, State};

const HZ: u64 = 66_000_000;
/// Clocks of the shared chips, 7.8336 MHz, in 6875 processor clocks.
const CHIPS: u64 = 816;

// Estimates, in processor clocks: the bus runs at half the speed.
const RAM_LINE: u64 = 14;
const ROM_LINE: u64 = 26;
const WRITE_BACK: u64 = 6;
const RAM_READ: u64 = 12;
const RAM_WRITE: u64 = 6;
const ROM_READ: u64 = 22;
const DEVICE: u64 = 24;
/// The SCC wants 2.2 microseconds between accesses.
const SCC_RECOVERY: u64 = 145;
/// SCSI data crosses in pieces, at about 5 MB a second.
const PIECE: u32 = 16;
const PIECE_TIME: u64 = 211;

const ROM_SIZE: usize = 0x40_0000;
/// Soldered to the board.
const BOARD: usize = 8 << 20;
/// Memory banks are at multiples of 2 MB.
const UNIT: usize = 2 << 20;
const NOTHING: u32 = u32::MAX;
/// What the picture is taken from, at most.
const PICTURE: usize = 2 << 20;

const CARD_SLOT: u32 = 14;
/// The Ethernet address in Apple's PROM, each byte backwards. The last two
/// make all of them together $FF.
const STATION: [u8; 8] = [0x10, 0, 0xe0, 0x90, 0xe0, 0x40, 0, 0x3f];

const EV_VIDEO: usize = 0;
const EV_IO: usize = 1;
const EV_SCSI: usize = 2;
const EV_TRANSFER: usize = 3;
const EV_SOUND: usize = 4;
const EV_FLOPPY: usize = 5;
const EV_CABLE: usize = 6;
const EV_CARD: usize = 7;

// Interrupts, as the processor finds them.
const VIA1: u8 = 1;
const VIA2: u8 = 2;
const SCC: u8 = 4;
const ETHERNET: u8 = 8;
const DMA: u8 = 0x10;
const BUTTON: u8 = 0x20;
/// Changes of any line count, not their level.
const CHANGES: u8 = 0x40;
const LATCH: u8 = 0x80;

// Flags of what is left of the second VIA.
const SCSI_DATA: u8 = 1;
const SLOTS: u8 = 2;
const SCSI_IRQ: u8 = 8;
const FLOPPY: u8 = 0x20;
const BLANKING: u8 = 0x40;

// Control of a DMA channel.
const DMA_RESET: u8 = 1;
const DMA_RUN: u8 = 2;
const DMA_TO_DEVICE: u8 = 0x40;
const DMA_FLAG: u8 = 0x80;

/// A DMA channel for the SCSI or the floppy controller.
#[derive(Default)]
struct Channel {
    control: u8,
    base: u32,
    at: u32,
    count: u16,
}
impl Channel {
    fn control(&mut self, v: u8) {
        if v & (DMA_RESET | DMA_RUN) != 0 {
            self.at = self.base;
        }
        self.control = self.control & DMA_FLAG & !v | v & 0x4a;
    }
    fn runs(&self) -> bool {
        self.control & DMA_RUN != 0
    }
}
fn set_byte(v: &mut u32, i: u32, b: u8) {
    let s = 8 * (3 - (i & 3));
    *v = *v & !(0xff << s) | (b as u32) << s;
}

/// RAM and then the ROM, which saved states leave out.
struct Whole(Vec<u8>);
impl std::ops::Deref for Whole {
    type Target = Vec<u8>;
    fn deref(&self) -> &Vec<u8> {
        &self.0
    }
}
impl std::ops::DerefMut for Whole {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        &mut self.0
    }
}
impl State for Whole {
    fn save(&self, out: &mut Vec<u8>) {
        u8::save_all(&self.0[..self.0.len() - ROM_SIZE], out);
    }
    fn load(&mut self, from: &mut state::Reader) -> state::Loaded {
        let n = self.0.len() - ROM_SIZE;
        u8::load_all(&mut self.0[..n], from)
    }
}

pub struct PdmBus {
    pub now: u64,
    pace: Pace,
    next: u64,
    due: [u64; 8],
    card: Option<Box<Card>>,

    memory: Whole,
    ram_size: usize,
    /// Size of each of the two banks in the sockets.
    bank: usize,
    banks: usize,
    /// Where each 2 MB of the first 512 MB are in `memory`.
    map: [u32; 256],
    hmc: u64,
    hmc_at: u32,
    moved: bool,

    pub io: Io,
    ariel: Ariel,
    awacs: Awacs,
    scsi96: Scsi96,
    mace: Mace,
    floppy: Swim3,
    scc_ready: u64,
    sounds: u64,
    pub interrupt_switch: bool,
    restart: bool,

    control: u8,
    lines: u8,
    via2_lines: u8,
    via2_flags: u8,
    via2_enabled: u8,
    slots_enabled: u8,
    dma_base: u32,
    scsi_dma: Channel,
    floppy_dma: Channel,
    packets: Packets,
    /// Registers of AMIC that do nothing here.
    others: [u8; 0x100],
}

pub struct MacPdm {
    pub cpu: Ppc,
    pub bus: PdmBus,
}

impl MacPdm {
    pub fn new(rom: Vec<u8>, ram_size: usize) -> Result<Self, String> {
        if rom.len() != ROM_SIZE {
            return Err(format!("a Power Mac 6100 ROM is 4096 KB, this file is {} KB", rom.len() / 1024));
        }
        // A pair of equal modules with one side, or with two.
        let (bank, banks) = match ram_size >> 20 {
            8 => (0, 0),
            16 => (8, 1),
            24 => (8, 2),
            40 => (32, 1),
            72 => (32, 2),
            136 => (64, 2),
            _ => (1, 0),
        };
        if ram_size & 0xf_ffff != 0 || bank == 1 {
            return Err("a Power Mac 6100 takes 8, 16, 24, 40, 72 or 136 MB of memory".into());
        }
        let mut io = Io::new(true);
        io.no_sound_chip();
        io.helper = Some(Box::new(Cuda::new()));
        let mut memory = vec![0; ram_size];
        memory.extend(rom);
        let mut bus = PdmBus {
            now: 0,
            pace: Pace::default(),
            next: 0,
            due: [u64::MAX; 8],
            card: None,
            memory: Whole(memory),
            ram_size,
            bank: bank << 20,
            banks,
            map: [NOTHING; 256],
            hmc: 0,
            hmc_at: 0,
            moved: false,
            io,
            ariel: Ariel::new(HZ),
            awacs: Awacs::default(),
            scsi96: Scsi96::new(25_000_000),
            mace: Mace::new(HZ),
            floppy: Swim3::new(),
            scc_ready: 0,
            sounds: 0,
            interrupt_switch: false,
            restart: false,
            control: 0,
            lines: 0,
            via2_lines: 0,
            via2_flags: 0,
            via2_enabled: 0,
            slots_enabled: 0,
            dma_base: 0,
            scsi_dma: Channel::default(),
            floppy_dma: Channel::default(),
            packets: Packets::default(),
            others: [0; 0x100],
        };
        bus.place_banks();
        bus.reschedule();
        Ok(Self { cpu: Ppc::new(Kind::P601), bus })
    }
}

impl Machine for MacPdm {
    fn clock_hz(&self) -> u64 {
        HZ
    }
    fn now(&self) -> u64 {
        self.bus.now
    }
    fn frames(&self) -> u64 {
        self.bus.card.as_ref().map_or(self.bus.ariel.screen.frames, |c| c.frames)
    }
    fn frame_clocks(&self) -> u64 {
        self.bus.card.as_ref().map_or_else(|| self.bus.ariel.frame_clocks(), |c| c.frame_clocks())
    }
    fn instructions(&self) -> u64 {
        self.cpu.instructions
    }
    fn set_pace(&mut self, step: u32) {
        self.bus.pace.set(step);
    }
    #[inline]
    fn step(&mut self) {
        self.cpu.step(&mut self.bus);
        if self.bus.restart {
            self.reset();
        }
    }
    fn run_frame(&mut self) {
        let f = self.frames();
        while self.frames() == f {
            self.cpu.run_free(&mut self.bus);
            if self.bus.restart {
                self.reset();
            }
        }
    }
    fn reset(&mut self) {
        self.bus.reset_devices();
        self.cpu.reset();
    }
    fn powered_off(&self) -> bool {
        self.bus.io.switched_off()
    }
    fn interrupt(&mut self, down: bool) {
        self.bus.interrupt_switch = down;
        self.bus.reschedule();
    }
    fn halted(&self) -> bool {
        false
    }

    fn picture(&self) -> Picture<'_> {
        self.bus.card.as_ref().map_or_else(|| self.bus.ariel.picture(), |c| c.picture())
    }
    fn set_monitor(&mut self, m: Monitor) {
        self.bus.ariel.monitor = m;
    }
    fn install_card(&mut self) -> bool {
        self.set_monitor(Monitor::None);
        self.bus.card = Some(Box::new(Card::new(CARD_SLOT, HZ)));
        self.bus.reschedule();
        true
    }
    fn picture_changed(&mut self) -> bool {
        self.bus.card.as_mut().is_none_or(|c| c.changed())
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
    fn ethernet(&mut self) -> Option<&mut Cable> {
        Some(&mut self.bus.mace.cable)
    }
    fn sound_in(&mut self) -> Option<&mut SoundIn> {
        Some(&mut self.bus.awacs.plug)
    }

    fn ram(&self) -> &[u8] {
        &self.bus.memory[..self.bus.ram_size]
    }
    fn undisturbed(&self) -> bool {
        self.cpu.msr & msr::EE != 0
    }
    fn ram_at_mut(&mut self, addr: u32) -> &mut [u8] {
        let i = self.ram_place(addr);
        let n = self.bus.ram_size;
        &mut self.bus.memory[i..n]
    }
    fn ram_at(&mut self, addr: u32) -> &[u8] {
        let i = self.ram_place(addr);
        &self.bus.memory[i..self.bus.ram_size]
    }
    fn pc(&self) -> u32 {
        match self.emulated() {
            Some(_) => self.cpu.gpr[24].wrapping_sub(2),
            None => self.cpu.pc,
        }
    }
    fn opcode(&mut self) -> Option<u16> {
        self.emulated()
    }
    fn describe(&self) -> String {
        let c = &self.cpu;
        format!(
            "pc {:08x} msr {:04x} lr {:08x} ctr {:08x} cr {:08x}\nr {:08x?}\nscsi {:?}\n{}\ninterrupts {:02x} {:02x} via2 {:02x}&{:02x}",
            c.pc, c.msr, c.lr, c.ctr, c.cr, c.gpr, self.bus.scsi96, self.bus.ariel.describe(),
            self.bus.control, self.bus.lines, self.bus.via2_flags, self.bus.via2_enabled,
        )
    }
}
impl MacPdm {
    /// At the start of an instruction of the 68k emulator in the ROM: which one.
    /// It has two PowerPC instructions for each, and register 24 is its counter.
    fn emulated(&self) -> Option<u16> {
        let pc = self.cpu.pc;
        (pc >> 19 == 0x6808_0000 >> 19 && pc & 7 == 0).then_some((pc >> 3) as u16)
    }
    fn ram_place(&mut self, addr: u32) -> usize {
        let p = self.cpu.peek_translation(&mut self.bus, addr);
        p.and_then(|p| self.bus.ram_index(p)).unwrap_or(0)
    }
}

impl PdmBus {
    // ---- time ------------------------------------------------------------------

    #[inline]
    fn chip_time(&self, now: u64) -> u64 {
        now * CHIPS / 6875
    }
    /// The first processor clock at or after a time of the shared chips.
    fn cpu_time(&self, chips: u64) -> u64 {
        chips.checked_mul(6875).map_or(u64::MAX, |v| v.div_ceil(CHIPS))
    }
    fn slots(&self) -> u8 {
        self.ariel.blanking as u8 * BLANKING | self.card.as_ref().map_or(0, |c| (c.slot_bit() != 0) as u8 * 0x20)
    }
    /// Channels of AMIC that want something: packets, then sound in and out.
    fn dma_requests(&self) -> u16 {
        (self.awacs.irq() as u16) << 8 | self.packets.irq() as u16
    }
    /// See what the chips want from the processor.
    fn look_at_lines(&mut self) {
        let via2 = self.scsi96.request(&self.io.scsi) as u8 * SCSI_DATA
            | (self.slots() & self.slots_enabled != 0) as u8 * SLOTS
            | self.scsi96.irq() as u8 * SCSI_IRQ
            | self.floppy.irq() as u8 * FLOPPY;
        let changed = via2 ^ std::mem::replace(&mut self.via2_lines, via2);
        self.via2_flags = self.via2_flags & !changed | via2 & changed;
        let lines = self.io.via1.irq() as u8 * VIA1
            | (self.via2_flags & self.via2_enabled != 0) as u8 * VIA2
            | self.io.scc.irq() as u8 * SCC
            | self.mace.irq() as u8 * ETHERNET
            | (self.dma_requests() != 0) as u8 * DMA
            | self.interrupt_switch as u8 * BUTTON;
        let was = std::mem::replace(&mut self.lines, lines);
        if lines != was && (self.control & CHANGES != 0 || lines & !was != 0) {
            self.control |= LATCH;
        }
    }
    fn reschedule(&mut self) {
        self.look_at_lines();
        self.due[EV_VIDEO] = self.ariel.due;
        self.due[EV_IO] = self.cpu_time(self.io.next());
        self.due[EV_SCSI] = self.cpu_time(self.scsi96.due);
        self.due[EV_FLOPPY] = self.cpu_time(self.floppy.due());
        self.due[EV_SOUND] = self.cpu_time((self.sounds + 1) * io::SAMPLE);
        self.due[EV_TRANSFER] = match self.due[EV_TRANSFER] {
            _ if !self.can_transfer() => u64::MAX,
            u64::MAX => self.now + PIECE_TIME,
            due => due,
        };
        self.due[EV_CABLE] = self.mace.due();
        self.due[EV_CARD] = self.card.as_ref().map_or(u64::MAX, |c| c.due);
        self.next = *self.due.iter().min().unwrap();
    }
    /// Time goes on, at the original speed.
    #[inline]
    fn wait(&mut self, clocks: u64) {
        self.now += clocks;
        if self.now >= self.next {
            self.events();
        }
    }
    fn hold(&mut self, micros: u64) {
        self.pace.hold(self.now + micros * HZ / 1_000_000);
    }
    #[cold]
    #[inline(never)]
    fn events(&mut self) {
        while self.now >= self.next {
            let (i, &at) = self.due.iter().enumerate().min_by_key(|(_, &t)| t).unwrap();
            match i {
                EV_VIDEO => {
                    let from = if self.hmc >> 33 & 1 != 0 { 0 } else { 0x10_0000 };
                    self.ariel.event(&self.memory[from..from + PICTURE]);
                }
                EV_IO => {
                    self.io.run(self.chip_time(at));
                    self.restart |= self.io.restart();
                }
                EV_SCSI => self.scsi96.event(),
                EV_TRANSFER => {
                    self.due[EV_TRANSFER] = u64::MAX;
                    self.transfer(at);
                }
                EV_CABLE => {
                    self.mace.event(at);
                    self.move_packets(at);
                }
                EV_CARD => self.card.iter_mut().for_each(|c| c.event()),
                EV_FLOPPY => {
                    let mut m = FloppyMemory { dma: &mut self.floppy_dma, memory: &mut self.memory, map: &self.map };
                    self.floppy.event(&mut self.io.swim.iwm.drives, &mut m);
                }
                _ => {
                    self.sounds += 1;
                    let (memory, map, base) = (&self.memory, &self.map, self.dma_base);
                    let v = self.awacs.sample(|a| match place(map, base + a) {
                        Some(i) => i16::from_be_bytes([memory[i], memory[i + 1]]),
                        None => 0,
                    });
                    self.io.push_sample(v);
                    let (memory, map) = (&mut self.memory, &self.map);
                    self.awacs.record(|a, v| {
                        if let Some(i) = place(map, base + a) {
                            memory[i..i + 2].copy_from_slice(&v.to_be_bytes());
                        }
                    });
                    // Most samples change nothing else.
                    if (self.dma_requests() != 0) == (self.lines & DMA != 0) {
                        self.due[EV_SOUND] = self.cpu_time((self.sounds + 1) * io::SAMPLE);
                        self.next = *self.due.iter().min().unwrap();
                        continue;
                    }
                }
            }
            self.reschedule();
        }
    }

    // ---- data from and to SCSI ---------------------------------------------------------

    fn can_transfer(&self) -> bool {
        self.scsi_dma.runs() && self.scsi96.request(&self.io.scsi)
    }
    fn transfer(&mut self, at: u64) {
        let out = self.scsi_dma.control & DMA_TO_DEVICE != 0;
        for _ in 0..PIECE {
            if !self.scsi96.request(&self.io.scsi) {
                break;
            }
            let i = place(&self.map, self.scsi_dma.at);
            if out {
                let v = i.map_or(0xff, |i| self.memory[i]);
                self.scsi96.window_byte(&mut self.io.scsi, Some(v));
            } else {
                let v = self.scsi96.window_byte(&mut self.io.scsi, None);
                if let Some(i) = i {
                    self.memory[i] = v;
                }
            }
            self.scsi_dma.at = self.scsi_dma.at.wrapping_add(1);
        }
        let now = self.chip_time(at);
        self.scsi96.window_done(&mut self.io.scsi, now);
    }

    fn move_packets(&mut self, at: u64) {
        let (memory, map, base) = (&mut self.memory, &self.map, self.dma_base);
        self.packets.go(&mut self.mace, at, |a| place(map, base + a), memory);
    }

    // ---- devices ----------------------------------------------------------------------

    fn via1(&mut self, reg: u8, write: Option<u8>) -> u8 {
        // In step with the E clock.
        let c = self.chip_time(self.now);
        let p = c % io::E;
        let end = c - p + if p <= io::E / 2 { io::E } else { 2 * io::E };
        self.wait(self.cpu_time(end).saturating_sub(self.now));
        let v = self.io.via1(reg, self.chip_time(self.now), 0xff, write);
        self.reschedule();
        v
    }
    /// A byte of a chip.
    fn device(&mut self, a: u32, write: Option<u8>) -> u8 {
        let reg = (a >> 9) as u8 & 15;
        let window = a >> 12;
        self.hold(if window < 2 { pace::after_via(reg, write.is_some()) } else { pace::AFTER_CHIP });
        if window < 2 {
            return self.via1(reg, write);
        }
        self.wait(DEVICE);
        let now = self.chip_time(self.now);
        let slow = (a >> 4) as usize & 31;
        let v = match (window, write) {
            (4, _) => {
                self.wait(self.scc_ready.saturating_sub(self.now));
                self.scc_ready = self.now + SCC_RECOVERY;
                let now = self.chip_time(self.now);
                self.io.scc(a, now, write)
            }
            (8, _) => STATION[slow & 7],
            (0xa, _) => {
                let v = match write {
                    Some(v) => {
                        self.mace.write(slow, v);
                        0
                    }
                    None => self.mace.read(slow),
                };
                self.move_packets(self.now);
                v
            }
            (0x10, Some(v)) => {
                self.scsi96.write(slow as u8, v, &mut self.io.scsi, now);
                0
            }
            (0x10, None) => self.scsi96.read(slow as u8, &mut self.io.scsi, now),
            (0x14, Some(v)) => {
                self.awacs.write(a & 0x1f, v);
                0
            }
            (0x14, None) => self.awacs.read(a & 0x1f),
            (0x16 | 0x17, Some(v)) => {
                self.floppy.write(reg as usize, v, &mut self.io.swim.iwm.drives, now);
                0
            }
            (0x16 | 0x17, None) => self.floppy.read(reg as usize, &self.io.swim.iwm.drives, now),
            (0x24, _) => self.ariel.color(a & 3, write),
            (0x26 | 0x27, _) => self.via2(a & 0x1f, write),
            (0x28, _) => self.ariel.video(a & 3, write),
            (0x2a, _) => self.interrupts(a & 15, write),
            // No tester is plugged in.
            (0x2c, _) => 0xff,
            (0x31 | 0x32, _) => self.dma(a, write),
            _ => 0,
        };
        self.reschedule();
        v
    }
    /// SCSI data without AMIC's help. The chip sees a whole access at once.
    fn scsi_window(&mut self, size: u32, write: Option<u32>) -> u32 {
        self.hold(pace::AFTER_CHIP);
        self.wait(DEVICE);
        let mut all = 0;
        for i in (0..size).rev() {
            let b = write.map(|v| (v >> (8 * i)) as u8);
            let ready = self.scsi96.request(&self.io.scsi);
            let v = match b {
                _ if ready => self.scsi96.window_byte(&mut self.io.scsi, b),
                None => self.scsi96.rest(),
                _ => 0,
            };
            all = all << 8 | v as u32;
        }
        let now = self.chip_time(self.now);
        self.scsi96.window_done(&mut self.io.scsi, now);
        self.reschedule();
        all
    }
    fn via2(&mut self, reg: u32, write: Option<u8>) -> u8 {
        let set = |r: &mut u8, v: u8| *r = if v & 0x80 != 0 { *r | v & 0x7f } else { *r & !v };
        match (reg, write) {
            (2, None) => return !self.slots() & 0x7f,
            (2, Some(v)) => self.ariel.blanking &= v & BLANKING == 0,
            (3, None) => {
                let any = self.via2_flags & self.via2_enabled != 0;
                return self.via2_flags | (any as u8) << 7;
            }
            (3, Some(v)) if v & 0x80 != 0 => self.via2_flags &= !v,
            (0x12, None) => return self.slots_enabled,
            (0x12, Some(v)) => set(&mut self.slots_enabled, v),
            (0x13, None) => return self.via2_enabled,
            (0x13, Some(v)) => set(&mut self.via2_enabled, v),
            _ => {}
        }
        0
    }
    fn interrupts(&mut self, reg: u32, write: Option<u8>) -> u8 {
        match (reg, write) {
            (0, None) => self.control | self.lines,
            (0, Some(v)) => {
                self.control = self.control & !(v & LATCH) & !CHANGES | v & CHANGES;
                0
            }
            (8, None) => self.dma_requests() as u8,
            (0xa, None) => (self.dma_requests() >> 8) as u8,
            _ => 0,
        }
    }
    fn dma(&mut self, a: u32, write: Option<u8>) -> u8 {
        if let Some(reg) = Packets::register(a & 0xffff) {
            let v = self.packets.access(reg, write);
            self.move_packets(self.now);
            return v;
        }
        let other = &mut self.others[a as usize & 0xff];
        let Some(v) = write else {
            return match a & 0xffff {
                0x1000..=0x1003 => self.dma_base.to_be_bytes()[a as usize & 3],
                0x2000..=0x2003 => self.scsi_dma.base.to_be_bytes()[a as usize & 3],
                0x2008 => self.scsi_dma.control,
                0x2010..=0x2013 => self.scsi_dma.at.to_be_bytes()[a as usize & 3],
                0x2060..=0x2063 => self.floppy_dma.at.to_be_bytes()[a as usize & 3],
                0x2064 | 0x2065 => self.floppy_dma.count.to_be_bytes()[a as usize & 1],
                0x2068 => self.floppy_dma.control,
                _ => *other,
            };
        };
        match a & 0xffff {
            0x1000..=0x1003 => {
                set_byte(&mut self.dma_base, a, v);
                self.dma_base &= 0xfffc_0000;
                self.floppy_dma.base = self.dma_base + 0x1_5000;
            }
            0x2000..=0x2003 => {
                set_byte(&mut self.scsi_dma.base, a, v);
                self.scsi_dma.base &= !7;
            }
            0x2008 => {
                self.scsi_dma.control(v);
                self.scsi96.emptied = self.scsi_dma.runs();
            }
            0x2060..=0x2063 => set_byte(&mut self.floppy_dma.at, a, v),
            0x2064 => self.floppy_dma.count = self.floppy_dma.count & 0xff | (v as u16) << 8,
            0x2065 => self.floppy_dma.count = self.floppy_dma.count & 0xff00 | v as u16,
            0x2068 => {
                let at = self.floppy_dma.at;
                self.floppy_dma.control(v);
                if v & DMA_RESET == 0 {
                    self.floppy_dma.at = at;
                }
            }
            0x2088 | 0x2098 | 0x20a8 | 0x20b8 => *other = v & !0x81,
            _ => *other = v,
        }
        0
    }

    // ---- memory -----------------------------------------------------------------------

    /// 35 bits, one at a time.
    fn hmc(&mut self, a: u32, write: Option<u32>) -> u32 {
        if a & 0xf == 8 {
            self.hmc_at = 0;
            return 0;
        }
        let i = self.hmc_at;
        self.hmc_at = (i + 1) % 35;
        let old = (self.hmc >> i & 1) as u32;
        if let Some(v) = write {
            self.hmc = self.hmc & !(1 << i) | (v as u64 & 1) << i;
            if i == 34 {
                self.place_banks();
                self.moved = true;
            }
        }
        old
    }
    fn place_banks(&mut self) {
        self.map = [NOTHING; 256];
        // The ROM looks for its mark in small banks near the end of their space.
        let second = [128, 8 + 2, 8 + 8, 8 + 32][(self.hmc >> 29 & 3) as usize] << 20;
        let bank = |n: usize| BOARD + n * self.bank;
        let parts = [(0x1000_0000, bank(0), 1), (second, bank(1), 2), (BOARD, bank(0), 1), (0, 0, 0)];
        for (to, from, n) in parts {
            let size = if n == 0 { BOARD } else { self.bank };
            if n <= self.banks {
                (0..size / UNIT).for_each(|u| self.map[to / UNIT + u] = (from + u * UNIT) as u32);
            }
        }
    }
    #[inline(always)]
    fn ram_index(&self, addr: u32) -> Option<usize> {
        place(&self.map, addr)
    }
    fn access(&mut self, addr: u32, size: u32, write: Option<u32>) -> u32 {
        if let Some(card) = self.card.as_deref_mut().filter(|c| c.here(addr)) {
            let v = match write {
                Some(v) => {
                    if card.write(addr, size, v) {
                        self.reschedule();
                    }
                    0
                }
                None => card.read(addr, size),
            };
            self.wait(DEVICE);
            return v;
        }
        match addr >> 16 {
            0x50f4 => {
                self.wait(DEVICE);
                self.hmc(addr, write)
            }
            0x50f0..=0x50f3 => {
                let a = addr & 0x3_ffff;
                if a >> 8 == 0x101 {
                    return self.scsi_window(size, write);
                }
                let bytes = a >> 12 == 0x14 || a >> 12 >= 0x24;
                if !bytes {
                    // Chips on eight data lines, all of them at once.
                    let v = self.device(a, write.map(|v| (v >> (8 * (size - 1))) as u8));
                    return v as u32 * (0x0101_0101 >> (8 * (4 - size)));
                }
                (0..size).fold(0, |all, i| {
                    let v = self.device(a + i, write.map(|v| (v >> (8 * (size - 1 - i))) as u8));
                    all << 8 | v as u32
                })
            }
            0x5fff if addr >= 0x5fff_fffc => {
                self.wait(DEVICE);
                0xa55a_3011 >> (8 * (4 - (addr & 3) - size)) & u32::MAX >> (32 - 8 * size)
            }
            _ => {
                self.wait(DEVICE);
                0
            }
        }
    }
    fn reset_devices(&mut self) {
        self.io.reset(self.chip_time(self.now));
        self.io.no_sound_chip();
        self.scsi96.reset();
        self.ariel.reset();
        self.awacs.reset();
        self.packets = Packets::default();
        self.mace.reset();
        self.floppy = Swim3::new();
        (self.control, self.lines, self.via2_lines, self.via2_flags) = (0, 0, 0, 0);
        (self.via2_enabled, self.slots_enabled, self.dma_base) = (0, 0, 0);
        (self.scsi_dma, self.floppy_dma) = Default::default();
        self.others = [0; 0x100];
        (self.hmc, self.hmc_at) = (0, 0);
        self.place_banks();
        self.card.iter_mut().for_each(|c| c.reset());
        self.restart = false;
        self.reschedule();
    }
}

/// Where an address is in memory.
#[inline(always)]
fn place(map: &[u32; 256], addr: u32) -> Option<usize> {
    let base = *map.get((addr >> 21) as usize)?;
    (base != NOTHING).then_some(base as usize + (addr as usize & (UNIT - 1)))
}

/// The floppy controller's way to memory.
struct FloppyMemory<'a> {
    dma: &'a mut Channel,
    memory: &'a mut [u8],
    map: &'a [u32; 256],
}
impl FloppyMemory<'_> {
    fn go(&mut self, out: bool, len: usize, mut each: impl FnMut(usize, &mut u8)) -> (usize, bool) {
        if !self.dma.runs() || (self.dma.control & DMA_TO_DEVICE != 0) != out {
            return (0, false);
        }
        let n = len.min(self.dma.count as usize);
        for i in 0..n {
            if let Some(at) = place(self.map, self.dma.at.wrapping_add(i as u32)) {
                each(i, &mut self.memory[at]);
            }
        }
        self.dma.at = self.dma.at.wrapping_add(n as u32);
        self.dma.count -= n as u16;
        (n, self.dma.count == 0)
    }
}
impl Memory for FloppyMemory<'_> {
    fn put(&mut self, data: &[u8]) -> (usize, bool) {
        self.go(false, data.len(), |i, m| *m = data[i])
    }
    fn get(&mut self, data: &mut [u8]) -> (usize, bool) {
        self.go(true, data.len(), |i, m| data[i] = *m)
    }
}

impl PpcBus for PdmBus {
    #[inline(always)]
    fn memory(&mut self) -> &mut [u8] {
        &mut self.memory
    }
    fn page(&self, addr: u32) -> Page {
        match addr >> 20 {
            0..=0x1ff => self.ram_index(addr & !0xfff).map_or(Page::Device, |i| Page::Ram(i as u32)),
            0x400..=0x4ff | 0xff0..=0xfff => {
                Page::Rom((self.ram_size + (addr as usize & (ROM_SIZE - 1) & !0xfff)) as u32)
            }
            _ => Page::Device,
        }
    }
    fn read(&mut self, addr: u32, size: u32) -> u32 {
        self.access(addr, size, None)
    }
    fn write(&mut self, addr: u32, size: u32, v: u32) {
        self.access(addr, size, Some(v));
    }
    fn take_moved(&mut self) -> bool {
        std::mem::take(&mut self.moved)
    }
    #[inline(always)]
    fn now(&self) -> u64 {
        self.now
    }
    #[inline(always)]
    fn pass(&mut self, clocks: u64) {
        let t = self.pace.time(self.now, clocks);
        self.wait(t);
    }
    fn free(&self, until: u64) -> u64 {
        self.pace.free(self.now, until.min(self.next))
    }
    fn line_time(&self, rom: bool, write_back: bool) -> u64 {
        if rom {
            ROM_LINE
        } else {
            RAM_LINE + write_back as u64 * WRITE_BACK
        }
    }
    fn single_time(&self, rom: bool, write: bool) -> u64 {
        match (rom, write) {
            (true, _) => ROM_READ,
            (_, false) => RAM_READ,
            _ => RAM_WRITE,
        }
    }
    #[inline(always)]
    fn interrupt(&self) -> bool {
        self.control & LATCH != 0
    }
    fn ticks(&self) -> u64 {
        self.chip_time(self.now)
    }
    fn tick_at(&self, tick: u64) -> u64 {
        self.cpu_time(tick)
    }
}

fridge_cpu::state!(Channel { control, base, at, count });
fridge_cpu::state!(PdmBus { now, pace, next, due, memory, ram_size, bank, banks, map, hmc, hmc_at, moved, io, ariel, awacs, scsi96, mace, floppy, scc_ready, sounds, interrupt_switch, restart, control, lines, via2_lines, via2_flags, via2_enabled, slots_enabled, dma_base, scsi_dma, floppy_dma, packets, others; part card });
fridge_cpu::state!(MacPdm { cpu, bus });
