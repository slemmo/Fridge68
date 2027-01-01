//! Macintosh Quadra 840AV.
//!
//! Nothing here is shared with the other Quadras but the processor and the
//! small chips. The YMCA runs the memory, the PSC has the interrupts and moves
//! data between chips and memory, and CIVIC makes the picture. Time is in clocks
//! of the processor.
//!
//! The DSP3210 signal processor shares the memory with the main processor. It
//! runs in short bursts, which the two cannot tell from running at once: they
//! only talk through memory and interrupts.

use crate::card::Card;
use crate::civic::Civic;
use crate::cuda::Cuda;
use crate::ethernet::Cable;
use crate::io::{self, Io};
use crate::iwm::Drive;
use crate::mace::Mace;
use crate::machine::{Machine, Picture};
use crate::manager::Helper;
use crate::newage::{Memory, NewAge};
use crate::pace::{self, Pace};
use crate::psc::{self, Psc};
use crate::rtc::Rtc;
use crate::screen::Monitor;
use crate::scsi::Scsi;
use crate::scsi96::Scsi96;
use crate::se30::{get, put};
use crate::sound_in::SoundIn;
use crate::video_in::Frame;
use fridge_cpu::dsp3210::{Dsp3210, DspBus};
use fridge_cpu::state;
use fridge_cpu::{Bus32, BusError, M68040};

const HZ: u64 = 40_000_000;
/// Clocks of the shared chips in 15625 processor clocks.
const CHIPS: u64 = 3060;

// Clocks per access, from Apple's developer note where it has them.
const RAM_READ: u64 = 6;
const RAM_WRITE: u64 = 6;
const RAM_LINE_READ: u64 = 15;
const RAM_LINE_WRITE: u64 = 12;
const ROM_READ: u64 = 7;
const ROM_LINE: u64 = 28;
const VRAM_READ: u64 = 8;
const VRAM_WRITE: u64 = 5;
const DEVICE: u64 = 14;
const BUS_TIMEOUT: u64 = 640;
/// The SCC wants 2.2 microseconds between accesses.
const SCC_RECOVERY: u64 = 88;
/// SCSI data crosses in pieces, at about 5 MB a second.
const PIECE: u32 = 16;
const PIECE_TIME: u64 = 128;
/// The PSC moves a packet this long after it can: 20 microseconds.
const PACKET_TIME: u64 = 800;
/// The signal processor does one instruction in 4 clocks of 66.6667 MHz, which
/// is 5 in 12 clocks here.
const DSP: (u64, u64) = (5, 12);
/// Clocks between its bursts.
const DSP_BURST: u64 = 2400;
/// Microseconds at the original speed after it was started: the system waits
/// for its answer in a counted loop.
const DSP_START: u64 = 2_000_000;
/// The Ethernet address in Apple's PROM, each byte backwards. The last two
/// make all of them together $FF.
const STATION: [u8; 8] = [0x10, 0, 0xe0, 0x90, 0xe0, 0x40, 0, 0x3f];

const ROM_SIZE: usize = 0x20_0000;
const VRAM_SIZE: usize = 0x20_0000;
/// Memory banks begin at multiples of 1 MB.
const UNIT: usize = 1 << 20;
const NOTHING: u32 = u32::MAX;

const CARD_SLOT: u32 = 14;

const EV_VIDEO: usize = 0;
const EV_IO: usize = 1;
const EV_SCSI: usize = 2;
const EV_TRANSFER: usize = 3;
const EV_CODEC: usize = 4;
const EV_SOUND: usize = 5;
const EV_FLOPPY: usize = 6;
const EV_CABLE: usize = 7;
const EV_PACKET: usize = 8;
const EV_DSP: usize = 9;
const EV_CARD: usize = 10;
const EV_FIELD: usize = 11;

// Flags of the second VIA, of which the PSC has only three registers.
const SCSI_DATA: u8 = 1;
const SLOTS: u8 = 2;
const SCSI_IRQ: u8 = 8;
const FLOPPY: u8 = 0x20;
const SOUND_FRAME: u8 = 0x40;

pub struct AvBus {
    pub now: u64,
    pace: Pace,
    next: u64,
    /// Our own graphics card, in place of the built-in video.
    card: Option<Box<Card>>,
    due: [u64; 12],
    /// Fields of video from outside since power-on.
    fields: u64,

    ram: Vec<u8>,
    /// Size of each bank and where it begins in `ram`.
    banks: [(usize, usize); 8],
    /// Where each MB of the first 128 lands in `ram`.
    map: [u32; 128],
    /// Settings of the YMCA, one bit in each long word.
    ymca: [bool; 128],
    muni: [u32; 8],
    rom: Vec<u8>,
    overlay: bool,

    pub io: Io,
    via2_enabled: u8,
    civic: Civic,
    scsi96: Scsi96,
    psc: Psc,
    dsp: Dsp3210,
    mace: Mace,
    floppy: NewAge,
    scc_ready: u64,
    sounds: u64,
    pub interrupt_switch: bool,
    level: u8,
    restart: bool,
}

pub struct MacAv {
    pub cpu: M68040,
    pub bus: AvBus,
}

impl MacAv {
    pub fn new(rom: Vec<u8>, ram_size: usize) -> Result<Self, String> {
        if rom.len() != ROM_SIZE {
            return Err(format!("a Quadra 840AV ROM is 2048 KB, this file is {} KB", rom.len() / 1024));
        }
        // Equal modules with one side in two or four sockets, or with two.
        let (n, size) = match ram_size >> 10 {
            0x2000 => (2, 4 << 20),
            0x4000 => (2, 8 << 20),
            0x8000 => (2, 16 << 20),
            0x1_0000 => (4, 16 << 20),
            0x2_0000 => (8, 16 << 20),
            _ => return Err("a Quadra 840AV takes 8, 16, 32, 64 or 128 MB of memory".into()),
        };
        let mut banks = [(0, 0); 8];
        (0..n).for_each(|b| banks[b] = (size, b * size));
        let mut io = Io::new(true);
        io.no_sound_chip();
        let mut cuda = Cuda::new();
        cuda.manager().video = Some(Box::default());
        io.helper = Some(Box::new(cuda));
        let mut bus = AvBus {
            now: 0,
            pace: Pace::default(),
            next: 0,
            card: None,
            due: [u64::MAX; 12],
            fields: 0,
            ram: vec![0; ram_size],
            banks,
            map: [NOTHING; 128],
            ymca: [false; 128],
            muni: [0; 8],
            rom,
            overlay: true,
            io,
            via2_enabled: 0,
            civic: Civic::new(HZ, VRAM_SIZE),
            scsi96: Scsi96::new(25_000_000),
            psc: Psc::new(HZ),
            dsp: Dsp3210::new(),
            mace: Mace::new(HZ),
            floppy: NewAge::new(),
            scc_ready: 0,
            sounds: 0,
            interrupt_switch: false,
            level: 0,
            restart: false,
        };
        bus.scsi96.emptied = true;
        bus.reset_memory();
        bus.reschedule();
        let mut m = Self { cpu: M68040::new(), bus };
        m.cpu.reset(&mut m.bus);
        Ok(m)
    }
}

impl Machine for MacAv {
    fn clock_hz(&self) -> u64 {
        HZ
    }
    fn now(&self) -> u64 {
        self.bus.now
    }
    fn frames(&self) -> u64 {
        self.bus.card.as_ref().map_or(self.bus.civic.screen.frames, |c| c.frames)
    }
    fn frame_clocks(&self) -> u64 {
        self.bus.card.as_ref().map_or_else(|| self.bus.civic.frame_clocks(), |c| c.frame_clocks())
    }
    fn instructions(&self) -> u64 {
        self.cpu.instructions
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
        self.bus.io.switched_off()
    }
    fn interrupt(&mut self, down: bool) {
        self.bus.interrupt_switch = down;
        self.bus.reschedule();
    }
    fn halted(&self) -> bool {
        self.cpu.is_halted()
    }

    fn picture(&self) -> Picture<'_> {
        self.bus.card.as_ref().map_or_else(|| self.bus.civic.picture(), |c| c.picture())
    }
    fn set_monitor(&mut self, m: Monitor) {
        self.bus.civic.monitor = m;
    }
    fn picture_changed(&mut self) -> bool {
        self.bus.card.as_mut().is_none_or(|c| c.changed())
    }
    fn install_card(&mut self) -> bool {
        self.set_monitor(Monitor::None);
        self.bus.card = Some(Box::new(Card::new(CARD_SLOT, HZ)));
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

    fn drives(&mut self) -> &mut [Drive; 2] {
        self.bus.io.swim.iwm.drives.first_chunk_mut().unwrap()
    }
    fn scsi(&mut self) -> &mut Scsi {
        &mut self.bus.io.scsi
    }
    fn rtc(&mut self) -> &mut Rtc {
        &mut self.bus.io.rtc
    }
    fn set_video(&mut self, frame: Option<Frame>) -> bool {
        let video = self.bus.io.helper.as_mut().and_then(|h| h.manager().video.as_mut());
        video.map(|v| v.frame = frame).is_some()
    }
    fn sound_in(&mut self) -> Option<&mut SoundIn> {
        Some(&mut self.bus.psc.microphone)
    }
    fn ethernet(&mut self) -> Option<&mut Cable> {
        Some(&mut self.bus.mace.cable)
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
            "pc {:08x} sr {:04x} vbr {:08x} cacr {:x} halted {} stopped {} overlay {}\nd {:08x?}\na {:08x?}\nscsi {:?}\n{}\ndsp {}",
            c.pc,
            c.sr(),
            c.vbr,
            c.cacr,
            c.is_halted(),
            c.is_stopped(),
            self.bus.overlay,
            c.d,
            c.a,
            self.bus.scsi96,
            self.bus.card.as_ref().map_or_else(|| self.bus.civic.describe(), |c| c.describe()),
            self.bus.dsp.describe(),
        )
    }
}

impl AvBus {
    // ---- time ------------------------------------------------------------------

    /// The time of the shared chips.
    #[inline]
    fn chip_time(&self, now: u64) -> u64 {
        now * CHIPS / 15625
    }
    /// The first processor clock at or after a time of the shared chips.
    fn cpu_time(&self, chips: u64) -> u64 {
        chips.checked_mul(15625).map_or(u64::MAX, |v| v.div_ceil(CHIPS))
    }
    fn lines(&self) -> psc::Lines {
        let [a, b] = self.io.scc.irqs();
        [a, b, self.mace.irq()]
    }
    /// Decided whenever a chip was touched or an event is over.
    fn interrupt_level(&self) -> u8 {
        if self.interrupt_switch {
            return 7;
        }
        match self.psc.level(self.lines()) {
            0 if self.via2_flags() & self.via2_enabled != 0 => 2,
            0 => self.io.via1.irq() as u8,
            l => l,
        }
    }
    fn reschedule(&mut self) {
        self.level = self.interrupt_level();
        self.due[EV_VIDEO] = self.civic.due;
        self.due[EV_IO] = self.cpu_time(self.io.next());
        self.due[EV_SCSI] = self.cpu_time(self.scsi96.due);
        self.due[EV_FLOPPY] = self.cpu_time(self.floppy.due());
        self.due[EV_CODEC] = self.psc.due;
        self.due[EV_SOUND] = self.cpu_time((self.sounds + 1) * io::SAMPLE);
        self.due[EV_TRANSFER] = match self.due[EV_TRANSFER] {
            _ if !self.can_transfer() => u64::MAX,
            u64::MAX => self.now + PIECE_TIME,
            due => due,
        };
        self.due[EV_DSP] = match self.dsp.idle_for() {
            0 => (self.due[EV_DSP]).min(self.now + DSP_BURST),
            idle => (self.dsp.time().saturating_add(idle).saturating_add(1)).saturating_mul(DSP.1) / DSP.0,
        };
        self.due[EV_CABLE] = self.mace.due();
        self.due[EV_FIELD] = (self.fields + 1) * HZ * 1001 / 60_000;
        self.due[EV_CARD] = self.card.as_ref().map_or(u64::MAX, |c| c.due);
        self.due[EV_PACKET] = match self.due[EV_PACKET] {
            _ if !self.can_receive() && !self.can_send() => u64::MAX,
            u64::MAX => self.now + PACKET_TIME,
            due => due,
        };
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
        self.pace.hold(self.now + micros * HZ / 1_000_000);
    }
    #[cold]
    #[inline(never)]
    fn events(&mut self) {
        while self.now >= self.next {
            let (i, &at) = self.due.iter().enumerate().min_by_key(|(_, &t)| t).unwrap();
            match i {
                EV_VIDEO => self.civic.event(),
                EV_IO => {
                    self.io.run(self.chip_time(at));
                    self.restart |= self.io.restart();
                }
                EV_SCSI => self.scsi96.event(),
                EV_TRANSFER => {
                    self.due[EV_TRANSFER] = u64::MAX;
                    self.transfer(at);
                }
                EV_CABLE => self.mace.event(at),
                EV_FIELD => {
                    self.fields += 1;
                    let video = self.io.helper.as_mut().and_then(|h| h.manager().video.as_mut());
                    if let Some(v) = video {
                        self.civic.field_over(v);
                    }
                }
                EV_CARD => self.card.iter_mut().for_each(|c| c.event()),
                EV_PACKET => {
                    self.due[EV_PACKET] = u64::MAX;
                    self.packets(at);
                }
                EV_CODEC => {
                    let (rom, ram, map) = (&self.rom, &mut self.ram, &self.map);
                    self.psc.event(|a, new| match (a >> 28, place(map, a & !3)) {
                        (4, _) => get(rom, a as usize & (ROM_SIZE - 4), 4),
                        (_, None) => 0,
                        (_, Some(i)) => {
                            if let Some(v) = new {
                                ram[i..i + 4].copy_from_slice(&v.to_be_bytes());
                            }
                            get(ram, i, 4)
                        }
                    });
                    if std::mem::take(&mut self.psc.tick) && !self.dsp.in_reset {
                        self.dsp_run(at);
                        let late = self.dsp.pulse();
                        self.psc.frame_answered(!late);
                    }
                }
                EV_DSP => {
                    self.due[EV_DSP] = u64::MAX;
                    self.dsp_run(at);
                }
                EV_FLOPPY => {
                    let mut m = FloppyMemory { psc: &mut self.psc, ram: &mut self.ram, map: &self.map };
                    self.floppy.event(&mut self.io.swim.iwm.drives, &mut m);
                }
                _ => {
                    self.sounds += 1;
                    let v = self.psc.sample(at);
                    self.io.push_sample(v);
                }
            }
            self.reschedule();
        }
    }

    // ---- data from and to SCSI ---------------------------------------------------------

    fn can_transfer(&self) -> bool {
        self.psc.ready(psc::SCSI).is_some() && self.scsi96.request(&self.io.scsi)
    }
    fn transfer(&mut self, at: u64) {
        let Some((to_memory, addr, count)) = self.psc.ready(psc::SCSI) else { return };
        let mut n = 0;
        while n < count.min(PIECE) && self.scsi96.request(&self.io.scsi) {
            let a = addr.wrapping_add(n);
            let i = place(&self.map, a);
            if to_memory {
                let v = self.scsi96.window_byte(&mut self.io.scsi, None);
                if let Some(i) = i {
                    self.ram[i] = v;
                }
            } else {
                let v = match i {
                    Some(i) => self.ram[i],
                    None if a >> 28 == 4 => self.rom[a as usize & (ROM_SIZE - 1)],
                    None => 0xff,
                };
                self.scsi96.window_byte(&mut self.io.scsi, Some(v));
            }
            n += 1;
        }
        self.psc.moved(psc::SCSI, n);
        let now = self.chip_time(at);
        self.scsi96.window_done(&mut self.io.scsi, now);
    }

    // ---- signal processor --------------------------------------------------------------

    fn dsp_run(&mut self, at: u64) {
        let slots = at * DSP.0 / DSP.1;
        let mut shared = DspMemory { ram: &mut self.ram, map: &self.map, psc: &self.psc };
        self.dsp.run_until(slots, &mut shared);
        if std::mem::take(&mut self.dsp.rang) {
            self.psc.message();
        }
    }
    /// Its reset line follows the PSC.
    fn dsp_reset(&mut self) {
        let stop = self.psc.dsp_stopped();
        if stop != self.dsp.in_reset {
            self.dsp_run(self.now);
            self.dsp.reset(stop);
            if !stop {
                self.hold(DSP_START);
            }
        }
    }

    // ---- packets to and from Ethernet --------------------------------------------------

    fn can_receive(&self) -> bool {
        self.mace.has_packet() && self.psc.ready(psc::ETHERNET_IN).is_some()
    }
    fn can_send(&self) -> bool {
        self.mace.can_send() && self.psc.ready(psc::ETHERNET_OUT).is_some()
    }
    fn packets(&mut self, at: u64) {
        if let Some((_, addr, count)) = self.psc.ready(psc::ETHERNET_OUT).filter(|_| self.mace.can_send()) {
            let byte = |i| place(&self.map, addr.wrapping_add(i)).map_or(0xff, |i| self.ram[i]);
            // Longer than any packet: the chip would stop by itself.
            let packet = (0..count.min(1518)).map(byte).collect();
            self.mace.send(packet, at);
            self.psc.moved(psc::ETHERNET_OUT, count);
        }
        if let Some((_, addr, _)) = self.psc.ready(psc::ETHERNET_IN) {
            let Some((status, data)) = self.mace.take() else { return };
            // The status comes on both halves of the bus, and data moves in
            // pieces of 16 bytes.
            let head = status.into_iter().flat_map(|b| [b, b]).enumerate();
            let body = data.into_iter().enumerate().map(|(i, b)| (i + 16, b));
            for (i, b) in head.chain(body) {
                if let Some(i) = place(&self.map, addr.wrapping_add(i as u32)) {
                    self.ram[i] = b;
                }
            }
            self.psc.received();
        }
    }

    // ---- devices ----------------------------------------------------------------------

    fn via1(&mut self, reg: u8, write: Option<u8>) -> u8 {
        // In step with the E clock.
        let c = self.chip_time(self.now);
        let p = c % io::E;
        let end = c - p + if p <= io::E / 2 { io::E } else { 2 * io::E };
        self.pass(self.cpu_time(end).saturating_sub(self.now + 1));
        let v = self.io.via1(reg, self.chip_time(self.now), 0xff, write);
        self.reschedule();
        self.pass(1);
        v
    }
    /// Interrupt lines of the slots, active low; the picture is bit 6.
    fn slots(&self) -> u8 {
        !((self.civic.irq() as u8) << 6 | self.card.as_ref().map_or(0, |c| c.slot_bit()))
    }
    fn via2_flags(&self) -> u8 {
        self.scsi96.request(&self.io.scsi) as u8 * SCSI_DATA
            | (self.slots() != 0xff) as u8 * SLOTS
            | self.scsi96.irq() as u8 * SCSI_IRQ
            | self.floppy.irq() as u8 * FLOPPY
            | self.psc.sound_frame as u8 * SOUND_FRAME
    }
    fn via2(&mut self, reg: u8, write: Option<u8>) -> u8 {
        let flags = self.via2_flags();
        match (reg, write) {
            (13, None) => flags | ((flags & self.via2_enabled != 0) as u8) << 7,
            (13, Some(v)) => {
                self.psc.sound_frame &= v & SOUND_FRAME == 0;
                0
            }
            (14, None) => self.via2_enabled | 0x80,
            (14, Some(v)) => {
                self.via2_enabled = if v & 0x80 != 0 { self.via2_enabled | v & 0x7f } else { self.via2_enabled & !v };
                0
            }
            (15, None) => self.slots(),
            _ => 0,
        }
    }
    fn io(&mut self, addr: u32, size: u32, write: Option<u32>) -> Result<u32, BusError> {
        let a = addr & 0x3_ffff;
        // Chips on eight data lines take the first byte of an access, and put
        // theirs on all four lanes.
        let byte = write.map(|v| (v >> (8 * (size - 1))) as u8);
        let lanes = 0x0101_0101 >> (8 * (4 - size));
        let reg = (a >> 9) as u8 & 15;
        let window = a >> 12;
        self.hold(if window < 2 { pace::after_via(reg, write.is_some()) } else { pace::AFTER_CHIP });
        if window < 2 {
            return Ok(self.via1(reg, byte) as u32 * lanes);
        }
        self.pass(DEVICE);
        let now = self.chip_time(self.now);
        let v = match window {
            2 | 3 => self.via2(reg, byte),
            4 | 5 => {
                self.pass(self.scc_ready.saturating_sub(self.now));
                self.scc_ready = self.now + SCC_RECOVERY;
                self.io.scc(a, self.chip_time(self.now), byte)
            }
            8 => STATION[(a >> 4) as usize & 7],
            0x1c => {
                let reg = (a >> 4) as usize & 31;
                match byte {
                    Some(v) => {
                        self.mace.write(reg, v);
                        0
                    }
                    None => self.mace.read(reg),
                }
            }
            0x18 | 0x19 => match byte {
                Some(v) => {
                    self.scsi96.write((a >> 4) as u8, v, &mut self.io.scsi, now);
                    0
                }
                None => self.scsi96.read((a >> 4) as u8, &mut self.io.scsi, now),
            },
            0x2a => match (a & 0xfff, byte) {
                (0x101, None) => self.floppy.status(),
                (0x101, Some(v)) => {
                    self.floppy.control(v);
                    0
                }
                (0x141, None) => self.floppy.read(),
                (0x141, Some(v)) => {
                    self.floppy.write(v, &mut self.io.swim.iwm.drives, now);
                    0
                }
                _ => 0,
            },
            0x2e => {
                if let Some(v) = byte {
                    self.civic.synth(a, v);
                }
                0
            }
            0x30 if a & 0xc00 == 0 => {
                let r = (a >> 2) as usize & 7;
                match write {
                    Some(v) => self.muni[r] = v,
                    None => return Ok(self.muni[r]),
                }
                0
            }
            0x30 if a & 0xc00 == 0x400 => {
                let r = (a >> 2) as usize & 127;
                match write {
                    Some(v) => {
                        self.ymca[r] = v >> (8 * size - 1) & 1 != 0;
                        self.ymca_changed();
                    }
                    // The identity of the board: all ones in the 840AV.
                    None => {
                        return Ok(if self.ymca[r] || (14..18).contains(&r) { u32::MAX >> (32 - 8 * size) } else { 0 })
                    }
                }
                0
            }
            0x30 if a & 0xc00 == 0x800 => match byte {
                Some(v) => {
                    self.civic.color_write(a, v);
                    0
                }
                None => self.civic.color_read(a),
            },
            0x31 | 0x32 => {
                let a = a - 0x3_1000;
                let v = match write {
                    Some(v) => {
                        self.psc.write(a, size, v, self.now);
                        self.dsp_reset();
                        0
                    }
                    None => self.psc.read(a, size, self.lines()),
                };
                self.reschedule();
                return Ok(v);
            }
            0x36 => {
                let v = match write {
                    Some(v) => {
                        self.civic.write(a, v);
                        0
                    }
                    None => self.civic.read(a),
                };
                self.reschedule();
                return Ok(v);
            }
            _ => 0,
        };
        self.reschedule();
        Ok(v as u32 * lanes)
    }

    // ---- memory -----------------------------------------------------------------------

    fn reset_memory(&mut self) {
        self.ymca = [false; 128];
        for b in 0..8 {
            (0..7).for_each(|i| self.ymca[20 + 10 * b + i] = (16 * b) >> i & 1 != 0);
            (0..3).for_each(|i| self.ymca[27 + 10 * b + i] = 5 >> i & 1 != 0);
        }
        self.ymca_changed();
    }
    /// For each bank there are seven bits of where it begins in MB, and three
    /// of its size: 5 is 16 MB, 4 is 8 MB and so on.
    fn ymca_changed(&mut self) {
        self.civic.ntsc = self.ymca[18];
        self.map = [NOTHING; 128];
        for (b, &(size, at)) in self.banks.iter().enumerate().filter(|(_, b)| b.0 != 0) {
            let field =
                |first: usize, n: usize| (0..n).fold(0, |v, i| v | (self.ymca[first + 10 * b + i] as usize) << i);
            let (from, code) = (field(20, 7), field(27, 3));
            let units = if code == 0 { 0 } else { 1 << (code - 1).min(4) };
            for u in 0..units.min(128 - from) {
                self.map[from + u] = (at + u * UNIT % size) as u32;
            }
        }
    }
    #[inline(always)]
    fn ram_index(&self, addr: u32) -> Option<usize> {
        place(&self.map, addr)
    }
    #[cold]
    fn unanswered<T>(&mut self) -> Result<T, BusError> {
        self.pass(BUS_TIMEOUT);
        Err(BusError)
    }
    #[inline(never)]
    fn slow(&mut self, addr: u32, size: u32, write: Option<u32>) -> Result<u32, BusError> {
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
            self.cpu(if write.is_some() { RAM_WRITE } else { RAM_READ });
            return Ok(v);
        }
        match addr >> 20 {
            0..=0x3ff => {
                self.pass(RAM_READ);
                Ok(u32::MAX >> (32 - 8 * size)) // empty bank
            }
            0x400..=0x4ff => {
                self.overlay = false;
                self.pass(ROM_READ);
                Ok(0)
            }
            0x500 | 0x50f => self.io(addr, size, write),
            0x501 | 0x502 => {
                let i = addr as usize & (VRAM_SIZE - 1) ^ 0x10_0000;
                self.pass(if write.is_some() { VRAM_WRITE } else { VRAM_READ });
                Ok(match write {
                    Some(v) => {
                        put(&mut self.civic.vram, i, size, v);
                        0
                    }
                    None => get(&self.civic.vram, i, size),
                })
            }
            // Read-only: the ROM checks that a write changes nothing.
            0x5ff if addr >= 0x5fff_f000 => {
                self.pass(DEVICE);
                Ok(0xa55a_2830 >> (8 * (4 - (addr & 3) - size)) & u32::MAX >> (32 - 8 * size))
            }
            _ => self.unanswered(),
        }
    }
}

/// What the signal processor finds outside of itself: the memory of the Mac, and
/// Apple's devices at $F0000000.
struct DspMemory<'a> {
    ram: &'a mut [u8],
    map: &'a [u32; 128],
    psc: &'a Psc,
}
impl DspBus for DspMemory<'_> {
    fn read(&mut self, addr: u32, size: u32) -> Result<u32, BusError> {
        if let Some(i) = place(self.map, addr) {
            return Ok(get(self.ram, i, size));
        }
        match addr {
            0xf073_1000..=0xf073_2fff => Ok(self.psc.read(addr - 0xf073_1000, size, [false; 3])),
            0xf000_0000..=0xf07f_ffff => Ok(0),
            _ => Err(BusError),
        }
    }
    fn write(&mut self, addr: u32, size: u32, v: u32) -> Result<(), BusError> {
        let i = place(self.map, addr).ok_or(BusError)?;
        put(self.ram, i, size, v);
        Ok(())
    }
}

/// The floppy controller's way to memory.
struct FloppyMemory<'a> {
    psc: &'a mut Psc,
    ram: &'a mut [u8],
    map: &'a [u32; 128],
}
impl FloppyMemory<'_> {
    fn go(&mut self, to_memory: bool, len: usize, mut each: impl FnMut(usize, Option<&mut u8>)) -> (usize, bool) {
        match self.psc.ready(psc::FLOPPY) {
            Some((to, addr, count)) if to == to_memory => {
                let n = count.min(len as u32);
                for i in 0..n {
                    let at = place(self.map, addr.wrapping_add(i));
                    each(i as usize, at.map(|at| &mut self.ram[at]));
                }
                self.psc.moved(psc::FLOPPY, n);
                (n as usize, n == count)
            }
            _ => (0, false),
        }
    }
}
impl Memory for FloppyMemory<'_> {
    fn put(&mut self, data: &[u8]) -> (usize, bool) {
        self.go(true, data.len(), |i, m| {
            if let Some(m) = m {
                *m = data[i];
            }
        })
    }
    fn get(&mut self, data: &mut [u8]) -> (usize, bool) {
        self.go(false, data.len(), |i, m| data[i] = m.map_or(0xff, |m| *m))
    }
}

/// Where an address is in memory.
#[inline(always)]
fn place(map: &[u32; 128], addr: u32) -> Option<usize> {
    let base = *map.get((addr >> 20) as usize)?;
    (base != NOTHING).then_some(base as usize + (addr as usize & (UNIT - 1)))
}

fn is_vram(addr: u32) -> bool {
    matches!(addr >> 20, 0x501 | 0x502)
}

impl Bus32 for AvBus {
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
        addr < 0x5000_0000 || is_vram(addr)
    }
    #[inline]
    fn cached_read(&mut self, addr: u32, size: u32) -> u32 {
        if addr >> 28 == 4 || self.overlay && addr < 0x4000_0000 {
            return get(&self.rom, addr as usize & (ROM_SIZE - 1), size);
        }
        match self.ram_index(addr) {
            Some(i) => get(&self.ram, i, size),
            None if is_vram(addr) => get(&self.civic.vram, addr as usize & (VRAM_SIZE - 1) ^ 0x10_0000, size),
            None => u32::MAX >> (32 - 8 * size),
        }
    }
    #[inline]
    fn cached_write(&mut self, addr: u32, size: u32, data: u32) {
        match self.ram_index(addr) {
            Some(i) if !self.overlay => put(&mut self.ram, i, size, data),
            None if is_vram(addr) => put(&mut self.civic.vram, addr as usize & (VRAM_SIZE - 1) ^ 0x10_0000, size, data),
            _ => {}
        }
    }
    #[inline]
    fn line_burst(&mut self, addr: u32, write: bool) {
        let clocks = match (addr >> 28, write) {
            (0..=3, false) => RAM_LINE_READ,
            (0..=3, true) => RAM_LINE_WRITE,
            (4, _) => {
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
        self.io.no_sound_chip();
        self.scsi96.reset();
        self.civic.reset();
        // What is plugged in stays plugged in.
        let microphone = std::mem::take(&mut self.psc.microphone);
        self.psc = Psc::new(HZ);
        self.psc.microphone = microphone;
        self.dsp.reset(true);
        self.mace.reset();
        self.floppy = NewAge::new();
        self.via2_enabled = 0;
        self.muni = [0; 8];
        self.reset_memory();
        self.card.iter_mut().for_each(|c| c.reset());
        self.overlay = true;
        self.restart = false;
        self.reschedule();
    }
}

state!(AvBus { now, pace, next, due, fields, banks, map, ymca, muni, overlay, io, via2_enabled, civic, scsi96, psc, dsp, mace, floppy, scc_ready, sounds, interrupt_switch, level, restart; part card, ram; skip rom });
state!(MacAv { cpu, bus });
