//! Macintosh IIci and IIsi.
//!
//! Time is in clocks of the 25 or 20 MHz processor. The MDU chip runs the memory,
//! the RBV chip makes the picture out of main memory and stands in for VIA2.

use crate::card::Card;
use crate::egret::Egret;
use crate::io::{self, Io};
use crate::iwm::Drive;
use crate::machine::{Machine, Picture};
use crate::manager::Helper;
use crate::model::Model;
use crate::pace::{self, Pace};
use crate::rtc::Rtc;
use crate::scsi::Scsi;
use crate::se30::{get, put};
use fridge_cpu::state;
use fridge_cpu::{Bus32, BusError, M68030};

/// What the two Macs do differently.
struct Board {
    hz: u64,
    /// Time of the shared chips over processor time.
    chips: (u64, u64),
    /// Clocks of a frame. That is exactly 15 ms: the 13" RGB monitor has 864
    /// dots of 30.24 MHz to a line, 525 lines to a frame.
    frame: u64,
    /// Clocks that show a line's 640 pixels.
    active: u64,
    /// The memory controller keeps SCC accesses 2.2 microseconds apart.
    scc_recovery: u64,
    /// The model's identity on PA6, PA4, PA2 and PA1 of VIA1.
    pins_a: u8,
    /// How much memory is in bank A, for a total in megabytes.
    bank_a: fn(usize) -> Option<usize>,
    refusal: &'static str,
    /// Where our graphics card goes. The IIsi has one slot, on an adapter.
    card_slot: u32,
}
static IICI: Board = Board {
    hz: 25_000_000,
    chips: (4896, 15625),
    frame: 375_000,
    active: 529,
    scc_recovery: 55,
    pins_a: 0xef,
    // Apple advises the smaller modules there.
    bank_a: |mb| [1, 4, 16, 64].into_iter().find(|&a| mb == a || (mb > a && matches!(mb - a, 1 | 4 | 16 | 64))),
    refusal: "a Macintosh IIci takes 1, 2, 4, 5, 8, 16, 17, 20, 32, 64, 65, 68, 80 or 128 MB of memory",
    card_slot: 14,
};
static IISI: Board = Board {
    hz: 20_000_000,
    chips: (1224, 3125),
    frame: 300_000,
    active: 423,
    scc_recovery: 44,
    pins_a: 0xbf,
    // Soldered in.
    bank_a: |mb| matches!(mb, 1 | 2 | 3 | 5 | 9 | 17 | 65).then_some(1),
    refusal: "a Macintosh IIsi takes 1, 2, 3, 5, 9, 17 or 65 MB of memory",
    card_slot: 9,
};
const LINES: u64 = 525;
pub const WIDTH: usize = 640;
pub const HEIGHT: usize = 480;
/// What this monitor puts on the three sense lines.
const SENSE: u8 = 6;

/// Clocks of one memory cycle, from Apple's developer note.
const RAM_READ: u64 = 5;
const RAM_WRITE: u64 = 4;
const BURST: u64 = 5 + 3 * 2;
const ROM_READ: u64 = 5;
/// Accesses to the chips. Not published; taken from the IIcx generation.
const DEVICE: u64 = 6;
/// How long an unanswered access lasts. The real time is not published.
const BUS_TIMEOUT: u64 = 400;
/// Clocks in which the RBV takes eight long words out of bank A. Chosen so that
/// the shares of the memory's time come out as in Apple's table.
const VIDEO_FETCH: u64 = 17;

const EV_LINE: usize = 0;
const EV_IO: usize = 1;
const EV_CARD: usize = 2;

const SLOT_IRQ: u8 = 2;
const SLOT0: u8 = 0x40;

/// The register half of the RBV.
struct Rbv {
    control: u8,
    expansion: u8,
    /// Depth in the low three bits; bit 6 switches the picture off.
    monitor: u8,
    test: u8,
    slot_enable: u8,
    enable: u8,
    /// Sound and SCSI flags, held until the Mac clears them.
    flags: u8,
    /// Vertical blanking of the built-in video, reported as slot 0.
    blanking: bool,
    /// Interrupt lines of the slots 9 to E.
    slots: u8,
    /// What the monitor puts on the three sense lines.
    sense: u8,
}

impl Rbv {
    fn new(sense: u8) -> Self {
        Self {
            control: 0,
            expansion: 0,
            monitor: 0,
            test: 0,
            slot_enable: 0,
            enable: 0,
            flags: 0,
            blanking: false,
            slots: 0,
            sense,
        }
    }
    fn flags(&self, scsi: u8) -> u8 {
        let slot = (self.blanking as u8 * SLOT0 | self.slots) & self.slot_enable != 0;
        self.flags | scsi | slot as u8 * SLOT_IRQ
    }
    fn irq(&self, scsi: u8) -> bool {
        self.flags(scsi) & self.enable != 0
    }
    /// Offsets in the RBV's own spacing, or where a VIA2 has the register.
    fn read(&mut self, a: u32, scsi: u8) -> u8 {
        match a {
            0x00 => self.control | 0x70, // no NuBus error; internal speaker
            0x01 => self.expansion,
            0x02 | 0x1e02 => 0x7f & !(std::mem::take(&mut self.blanking) as u8 * SLOT0 | self.slots),
            0x03 | 0x1a03 => self.flags(scsi) | (self.irq(scsi) as u8) << 7,
            0x10 => self.monitor & !0x38 | self.sense << 3,
            0x11 => self.test,
            0x12 => self.slot_enable,
            0x13 | 0x1c13 => self.enable | 0x80,
            _ => 0xff,
        }
    }
    /// True if the Mac has switched itself off.
    fn write(&mut self, a: u32, v: u8) -> bool {
        let set = |r: &mut u8| if v & 0x80 != 0 { *r |= v & 0x7f } else { *r &= !v };
        match a {
            0x00 => {
                let off = self.control & !v & 4 != 0;
                self.control = v;
                return off;
            }
            0x01 => self.expansion = v,
            0x03 | 0x1a03 if v & 0x80 != 0 => self.flags &= !v,
            0x10 => self.monitor = v,
            0x11 => self.test = v,
            0x12 => set(&mut self.slot_enable),
            0x13 | 0x1c13 => set(&mut self.enable),
            _ => {}
        }
        false
    }
    fn depth(&self) -> usize {
        1 << (self.monitor & 7).min(3)
    }
    fn video_on(&self) -> bool {
        self.monitor & 0x40 == 0
    }
}

/// The colour table and converter, a Bt478.
struct Vdac {
    colors: [[u8; 3]; 256],
    index: u8,
    part: usize,
    next: [u8; 3],
    mask: u8,
}

impl Vdac {
    fn access(&mut self, a: u32, write: Option<u8>) -> u8 {
        match (a >> 2 & 3, write) {
            (0 | 3, Some(v)) => (self.index, self.part) = (v, 0),
            (0 | 3, None) => return self.index,
            (1, w) => {
                let old = self.colors[self.index as usize][self.part];
                if let Some(v) = w {
                    self.next[self.part] = v;
                }
                self.part += 1;
                if self.part == 3 {
                    if w.is_some() {
                        self.colors[self.index as usize] = self.next;
                    }
                    (self.index, self.part) = (self.index.wrapping_add(1), 0);
                }
                return old;
            }
            (_, Some(v)) => self.mask = v,
            (_, None) => return self.mask,
        }
        0
    }
}

pub struct IiciBus {
    board: &'static Board,
    pub now: u64,
    pace: Pace,
    next: u64,
    /// Our own graphics card, in place of the built-in video.
    card: Option<Box<Card>>,
    due: [u64; 3],

    /// Bank A, then bank B.
    ram: Vec<u8>,
    bank_a: usize,
    rom: Vec<u8>,
    overlay: bool,

    frame_start: u64,
    line_start: u64,
    line: u64,
    /// 65536 / the clocks between two fetches of picture data; 0 without any.
    fetch_rate: u64,
    screen: Vec<u8>,
    building: Vec<u8>,
    /// Bits per pixel and colours of the last complete picture.
    depth: usize,
    palette: Vec<[u8; 3]>,
    pub frames: u64,

    scc_ready: u64,
    pub io: Io,
    rbv: Rbv,
    vdac: Vdac,
    pub interrupt_switch: bool,
    level: u8,
    pub powered_off: bool,
    restart: bool,
}

pub struct MacIici {
    pub cpu: M68030,
    pub bus: IiciBus,
}

impl MacIici {
    pub fn new(model: Model, rom: Vec<u8>, ram_size: usize) -> Result<Self, String> {
        let iisi = model == Model::Iisi;
        let board = if iisi { &IISI } else { &IICI };
        let a = (ram_size & 0xf_ffff == 0).then(|| (board.bank_a)(ram_size >> 20)).flatten().ok_or(board.refusal)?;
        let mut io = Io::new(true);
        io.helper = iisi.then(|| Box::new(Egret::new()) as Box<dyn Helper>);
        let mut bus = IiciBus {
            board,
            now: 0,
            pace: Pace::default(),
            next: 0,
            card: None,
            due: [board.frame / LINES, u64::MAX, u64::MAX],
            ram: vec![0; ram_size],
            bank_a: a << 20,
            rom,
            overlay: true,
            frame_start: 0,
            line_start: 0,
            line: 0,
            fetch_rate: 0,
            screen: vec![0; WIDTH * HEIGHT],
            building: vec![0; WIDTH * HEIGHT],
            depth: 1,
            palette: vec![[0; 3]; 2],
            frames: 0,
            scc_ready: 0,
            io,
            rbv: Rbv::new(SENSE),
            vdac: Vdac { colors: [[0; 3]; 256], index: 0, part: 0, next: [0; 3], mask: 0xff },
            interrupt_switch: false,
            level: 0,
            powered_off: false,
            restart: false,
        };
        bus.video_changed();
        bus.reschedule();
        let mut m = Self { cpu: M68030::new(), bus };
        m.cpu.reset(&mut m.bus);
        Ok(m)
    }
}

impl Machine for MacIici {
    fn clock_hz(&self) -> u64 {
        self.bus.board.hz
    }
    fn now(&self) -> u64 {
        self.bus.now
    }
    fn frames(&self) -> u64 {
        self.bus.card.as_ref().map_or(self.bus.frames, |c| c.frames)
    }
    fn frame_clocks(&self) -> u64 {
        self.bus.card.as_ref().map_or(self.bus.board.frame, |c| c.frame_clocks())
    }
    fn instructions(&self) -> u64 {
        self.cpu.instructions
    }
    /// An option on the IIsi. The IIci always had one, and its ROM relies on it.
    fn set_fpu(&mut self, present: bool) -> bool {
        let can = present || self.bus.board.hz == IISI.hz;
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
        if let Some(card) = &self.bus.card {
            return card.picture();
        }
        Picture {
            width: WIDTH,
            height: HEIGHT,
            depth: self.bus.depth,
            row_bytes: WIDTH,
            pixels: &self.bus.screen,
            palette: &self.bus.palette,
        }
    }
    fn picture_changed(&mut self) -> bool {
        self.bus.card.as_mut().is_none_or(|c| c.changed())
    }
    fn install_card(&mut self) -> bool {
        self.bus.rbv.sense = 7; // no monitor
        self.bus.card = Some(Box::new(Card::new(self.bus.board.card_slot, self.bus.board.hz)));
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

    fn ram(&self) -> &[u8] {
        &self.bus.ram
    }
    fn undisturbed(&self) -> bool {
        self.cpu.sr() & 0x700 == 0
    }
    fn ram_at_mut(&mut self, addr: u32) -> &mut [u8] {
        self.cpu.forget_data();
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
        // The look at the tables takes no time.
        let (now, saved) = (self.bus.now, self.bus.pace.saved);
        let p = self.cpu.peek_translation(&mut self.bus, self.cpu.pc);
        (self.bus.now, self.bus.pace.saved) = (now, saved);
        let p = p?;
        let v = if p >> 28 == 4 {
            &self.bus.rom[p as usize & 0x7_ffff..]
        } else {
            &self.bus.ram[self.bus.ram_index(p)?..]
        };
        Some(u16::from_be_bytes([*v.first()?, *v.get(1)?]))
    }
    fn describe(&self) -> String {
        let c = &self.cpu;
        format!(
            "pc {:08x} sr {:04x} vbr {:08x} cacr {:x} halted {} stopped {} overlay {}\nd {:08x?}\na {:08x?}\nmmu tc {:08x} crp {:08x?}\nmonitor {:02x} slot enable {:02x} enable {:02x} flags {:02x}",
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
            c.mmu.crp,
            self.bus.rbv.monitor,
            self.bus.rbv.slot_enable,
            self.bus.rbv.enable,
            self.bus.rbv.flags,
        )
    }
}

impl IiciBus {
    /// The time of the shared chips.
    #[inline]
    fn chip_time(&self, now: u64) -> u64 {
        now * self.board.chips.0 / self.board.chips.1
    }
    /// The first processor clock at or after a time of the shared chips.
    fn cpu_time(&self, chips: u64) -> u64 {
        chips.checked_mul(self.board.chips.1).map_or(u64::MAX, |v| v.div_ceil(self.board.chips.0))
    }

    // ---- time ------------------------------------------------------------------

    /// Decided whenever a chip was touched or an event is over.
    fn interrupt_level(&self) -> u8 {
        if self.interrupt_switch {
            7
        } else if self.io.scc.irq() {
            4
        } else if self.rbv.irq(self.io.scsi_lines()) {
            2
        } else {
            self.io.via1.irq() as u8
        }
    }
    fn reschedule(&mut self) {
        if let Some(card) = &self.card {
            self.rbv.slots = card.slot_bit();
            self.due[EV_CARD] = card.due;
        }
        self.level = self.interrupt_level();
        self.due[EV_IO] = self.cpu_time(self.io.next());
        self.next = self.due[EV_LINE].min(self.due[EV_IO]).min(self.due[EV_CARD]);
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
            if self.due[EV_CARD] <= self.now {
                self.card.iter_mut().for_each(|c| c.event());
                self.reschedule();
            } else if self.due[EV_LINE] <= self.due[EV_IO] {
                self.end_of_line();
                self.reschedule();
            } else {
                self.io.run(self.chip_time(self.due[EV_IO]));
                self.restart |= self.io.restart();
                self.io_changed();
            }
        }
    }
    /// After anything that touched the shared chips.
    fn io_changed(&mut self) {
        self.rbv.flags |= self.io.take_edges();
        self.reschedule();
    }

    fn end_of_line(&mut self) {
        let line = self.line as usize;
        if line < HEIGHT && self.rbv.video_on() {
            let n = WIDTH / 8 * self.rbv.depth();
            let from = line * n & (self.bank_a - 1);
            self.building[line * WIDTH..][..n].copy_from_slice(&self.ram[from..][..n]);
        }
        self.line += 1;
        if self.line == HEIGHT as u64 {
            std::mem::swap(&mut self.screen, &mut self.building);
            if self.rbv.video_on() {
                // A shallow pixel leaves the upper index lines high.
                self.depth = self.rbv.depth();
                self.palette = self.vdac.colors[256 - (1 << self.depth)..].to_vec();
            } else {
                self.depth = 1;
                self.palette = vec![[0; 3]; 2];
            }
            self.frames += 1;
            self.rbv.blanking = true;
        } else if self.line == LINES {
            self.line = 0;
            self.frame_start += self.board.frame;
        }
        self.line_start = self.due[EV_LINE];
        self.due[EV_LINE] = self.frame_start + (self.line + 1) * self.board.frame / LINES;
        self.video_changed();
    }
    fn video_changed(&mut self) {
        // 256 bits of picture data at a time.
        let on = self.line < HEIGHT as u64 && self.rbv.video_on();
        self.fetch_rate =
            if on { 65536 * 3024 * self.rbv.depth() as u64 / (256 * (self.board.hz / 10_000)) } else { 0 };
    }
    /// Bank A is taken while the RBV fetches.
    #[inline(always)]
    fn wait_for_video(&mut self) {
        if self.fetch_rate == 0 || self.pace.fast(self.now) {
            return;
        }
        let t = self.now - self.line_start;
        if t < self.board.active {
            let into = t * self.fetch_rate & 0xffff;
            if into < VIDEO_FETCH * self.fetch_rate {
                self.pass(VIDEO_FETCH - into / self.fetch_rate);
            }
        }
    }

    // ---- devices ----------------------------------------------------------------------

    fn via1_access(&mut self, reg: u8, write: Option<u8>) -> u8 {
        // In step with the E clock.
        let c = self.chip_time(self.now);
        let p = c % io::E;
        let end = c - p + if p <= io::E / 2 { io::E } else { 2 * io::E };
        self.pass(self.cpu_time(end) - 1 - self.now);
        let v = self.io.via1(reg, self.chip_time(self.now), self.board.pins_a, write);
        self.io_changed();
        self.pass(1);
        v
    }
    /// A byte across one of the two windows that move SCSI data.
    fn scsi_data(&mut self, wait: bool, write: Option<u8>) -> Result<u8, BusError> {
        self.pass(DEVICE);
        if wait && !self.io.scsi.ready() {
            self.pass(BUS_TIMEOUT);
            return Err(BusError);
        }
        Ok(self.io.scsi(0, true, write))
    }
    /// One byte of the I/O space.
    #[inline(never)]
    fn io(&mut self, addr: u32, write: Option<u8>) -> Result<u8, BusError> {
        let a = addr & 0x3_ffff;
        let reg = (a >> 9) as u8 & 15;
        self.hold(match a >> 13 {
            0 => pace::after_via(reg, write.is_some()),
            11 => pace::AFTER_FLOPPY,
            _ => pace::AFTER_CHIP,
        });
        let window = a >> 13;
        if window == 0 {
            return Ok(self.via1_access(reg, write));
        }
        self.pass(DEVICE);
        let now = self.chip_time(self.now);
        let v = match window {
            2 => {
                self.pass(self.scc_ready.saturating_sub(self.now));
                self.scc_ready = self.now + self.board.scc_recovery;
                self.io.scc(a, self.chip_time(self.now), write)
            }
            3 => self.scsi_data(true, write)?,
            8 => self.io.scsi((a >> 4) as u8 & 7, false, write),
            9 => self.scsi_data(false, write)?,
            10 => self.io.asc(a, write),
            11 => self.io.swim(reg, now, write),
            18 => self.vdac.access(a, write),
            19 => match write {
                Some(v) => {
                    self.powered_off |= self.rbv.write(a & 0x1fff, v);
                    self.video_changed();
                    0
                }
                None => self.rbv.read(a & 0x1fff, self.io.scsi_lines()),
            },
            _ => 0xff,
        };
        self.io_changed();
        Ok(v)
    }

    // ---- memory -----------------------------------------------------------------------

    /// Where a physical address below $08000000 lands in `ram`. Small modules
    /// repeat through the 64 MB of their bank.
    #[inline(always)]
    fn ram_index(&self, addr: u32) -> Option<usize> {
        let a = addr as usize & 0x3ff_ffff;
        if addr >> 26 == 0 {
            return Some(a & (self.bank_a - 1));
        }
        let b = self.ram.len() - self.bank_a;
        (addr >> 26 == 1 && b != 0).then(|| self.bank_a + (a & (b - 1)))
    }
    #[cold]
    fn unanswered<T>(&mut self) -> Result<T, BusError> {
        self.pass(BUS_TIMEOUT);
        Err(BusError)
    }
    #[inline(never)]
    fn slow_read(&mut self, addr: u32, size: u32) -> Result<u32, BusError> {
        if let Some(card) = self.card.as_deref().filter(|c| c.here(addr)) {
            let v = card.read(addr, size);
            self.cpu(RAM_READ);
            return Ok(v);
        }
        match addr >> 24 {
            0..=0x3f => {
                self.pass(RAM_READ);
                Ok(u32::MAX >> (32 - 8 * size)) // empty bank
            }
            0x50..=0x52 => {
                let mut v = 0;
                for i in 0..size {
                    v = v << 8 | self.io(addr + i, None)? as u32;
                }
                Ok(v)
            }
            _ => self.unanswered(),
        }
    }
    #[inline(never)]
    fn slow_write(&mut self, addr: u32, size: u32, data: u32) -> Result<(), BusError> {
        if let Some(card) = self.card.as_deref_mut().filter(|c| c.here(addr)) {
            if card.write(addr, size, data) {
                self.reschedule();
            }
            self.cpu(RAM_WRITE);
            return Ok(());
        }
        match addr >> 24 {
            0..=0x3f => self.pass(RAM_WRITE),
            0x40..=0x4f => {
                self.overlay = false;
                self.pass(ROM_READ);
            }
            0x50..=0x52 => {
                for i in 0..size {
                    self.io(addr + i, Some((data >> (8 * (size - 1 - i))) as u8))?;
                }
            }
            _ => return self.unanswered(),
        }
        Ok(())
    }
}

impl Bus32 for IiciBus {
    #[inline]
    fn read(&mut self, addr: u32, size: u32, _fc: u8) -> Result<u32, BusError> {
        let rom = addr >> 28 == 4;
        if rom || self.overlay && addr < 0x4000_0000 {
            // The first access to the ROM's own place ends the overlay.
            self.overlay &= !rom;
            self.cpu(ROM_READ);
            return Ok(get(&self.rom, addr as usize & 0x7_ffff, size));
        }
        if addr < 0x4000_0000 {
            if let Some(i) = self.ram_index(addr) {
                if i < self.bank_a {
                    self.wait_for_video();
                }
                self.cpu(RAM_READ);
                return Ok(get(&self.ram, i, size));
            }
        }
        self.slow_read(addr, size)
    }
    #[inline]
    fn write(&mut self, addr: u32, size: u32, _fc: u8, data: u32) -> Result<(), BusError> {
        if addr < 0x4000_0000 && !self.overlay {
            if let Some(i) = self.ram_index(addr) {
                if i < self.bank_a {
                    self.wait_for_video();
                }
                self.cpu(RAM_WRITE);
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
    fn read_burst(&mut self, addr: u32, _fc: u8) -> Option<[u32; 4]> {
        if self.overlay {
            return None;
        }
        let i = self.ram_index(addr)? & !15;
        if i < self.bank_a {
            self.wait_for_video();
        }
        self.cpu(BURST);
        Some([0, 4, 8, 12].map(|o| get(&self.ram, i + o, 4)))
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
        self.rbv = Rbv::new(self.rbv.sense);
        self.card.iter_mut().for_each(|c| c.reset());
        self.overlay = true;
        self.restart = false;
        self.video_changed();
        self.reschedule();
    }
}

state!(Rbv { control, expansion, monitor, test, slot_enable, enable, flags, blanking, slots, sense });
state!(Vdac { colors, index, part, next, mask });
state!(IiciBus { now, pace, next, due, bank_a, overlay, frame_start, line_start, line, fetch_rate, screen, building, depth, palette, frames, scc_ready, io, rbv, vdac, interrupt_switch, level, powered_off, restart; part card, ram; skip board, rom });
state!(MacIici { cpu, bus });
