//! The chips that every Mac from the II family on has around its VIA1.
//!
//! They keep the time of the 7.8336 MHz clock that the whole family shares,
//! whatever the speed of the processor. The Mac around them converts.

use crate::adb::{Adb, Shift};
use crate::asc::Asc;
use crate::easc::Easc;
use crate::manager::Helper;
use crate::rtc::Rtc;
use crate::scc::Scc;
use crate::scsi::Scsi;
use crate::swim::Swim;
use crate::via::{self, Effect, Via};
use fridge_cpu::state;

pub const HZ: u64 = 7_833_600;
/// Clocks per tick of the VIA timers.
pub const E: u64 = 10;
/// One sound sample, or one scan line of a compact Mac.
pub const SAMPLE: u64 = 352;
/// The tick of the Mac OS clock, 60.15 Hz.
const TICK: u64 = SAMPLE * 370;

const VIA1: usize = 0;
const ADB: usize = 1;
const SECOND: usize = 2;
const SCC: usize = 3;
const SOUND: usize = 4;
const TICK60: usize = 5;

/// Interrupt lines that go on to a second VIA or its replacement. They are
/// numbered like the flags there.
pub const SCSI_DRQ: u8 = via::IRQ_CA2;
pub const SCSI_IRQ: u8 = via::IRQ_CB2;
pub const SOUND_IRQ: u8 = via::IRQ_CB1;

pub struct Io {
    pub via1: Via,
    pub adb: Adb,
    pub scc: Scc,
    pub swim: Swim,
    pub scsi: Scsi,
    pub asc: Asc,
    /// Takes the place of `asc` in a Quadra.
    pub easc: Option<Easc>,
    easc_line: bool,
    pub rtc: Rtc,
    /// Has the bus and the clock in some Macs.
    pub helper: Option<Box<dyn Helper>>,
    /// Signed samples since last taken.
    pub audio: Vec<i16>,
    /// Lines that have become active since last taken.
    edges: u8,
    scsi_lines: u8,
    due: [u64; 6],
}

impl Io {
    /// `ticks`: something other than a VIA2 timer drives the 60.15 Hz input.
    pub fn new(ticks: bool) -> Self {
        let mut due = [u64::MAX; 6];
        due[SECOND] = HZ;
        due[SOUND] = SAMPLE;
        if ticks {
            due[TICK60] = TICK;
        }
        Self {
            via1: Via::new(),
            adb: Adb::default(),
            scc: Scc::default(),
            swim: Swim::new(),
            scsi: Scsi::default(),
            asc: Asc::default(),
            easc: None,
            easc_line: false,
            rtc: Rtc::default(),
            helper: None,
            audio: vec![],
            edges: 0,
            scsi_lines: 0,
            due,
        }
    }
    /// The compact Macs with a 68000 make sound without one.
    pub fn no_sound_chip(&mut self) {
        self.due[SOUND] = u64::MAX;
    }
    pub fn push_sample(&mut self, v: i16) {
        self.audio.push(v);
        if self.audio.len() > 1 << 20 {
            self.audio.clear(); // 47 seconds unread: nobody is listening
        }
    }
    pub fn reset(&mut self, now: u64) {
        self.via1.reset();
        self.scc.reset();
        self.swim.reset();
        self.scsi.reset();
        self.asc.reset();
        self.easc.iter_mut().for_each(Easc::reset);
        match &mut self.helper {
            Some(e) => e.reset(),
            None => self.adb.set_state(3, now),
        }
        self.adb_changed();
        self.via_changed();
    }

    pub fn switched_off(&self) -> bool {
        self.helper.as_ref().is_some_and(|h| h.manager_ref().powered_off)
    }
    /// The helper wants the whole Mac to be reset.
    pub fn restart(&self) -> bool {
        self.helper.as_ref().is_some_and(|h| h.manager_ref().restart)
    }
    pub fn next(&self) -> u64 {
        *self.due.iter().min().unwrap()
    }
    pub fn take_edges(&mut self) -> u8 {
        std::mem::take(&mut self.edges)
    }
    /// Do whatever is due up to `now`.
    pub fn run(&mut self, now: u64) {
        loop {
            let (i, &at) = self.due.iter().enumerate().min_by_key(|(_, &t)| t).unwrap();
            if at > now {
                return;
            }
            match i {
                VIA1 => {
                    self.via1.advance(at / E);
                    self.via_changed();
                }
                ADB => {
                    let out = (self.via1.shift_mode() == 7).then_some(self.via1.sr);
                    let shift = match &mut self.helper {
                        Some(e) => e.event(at, out, &mut self.adb, &mut self.rtc),
                        None => self.adb.event(at, out),
                    };
                    match shift {
                        Shift::Nothing => {}
                        Shift::Out => self.via1.raise(via::IRQ_SR),
                        Shift::In(b) => {
                            if out.is_none() {
                                self.via1.sr = b;
                            }
                            self.via1.raise(via::IRQ_SR);
                        }
                    }
                    self.adb_changed();
                }
                SECOND => {
                    self.rtc.seconds = self.rtc.seconds.wrapping_add(1);
                    match &mut self.helper {
                        Some(e) => {
                            e.second();
                            self.adb_changed();
                        }
                        None => self.via1.raise(via::IRQ_CA2),
                    }
                    self.due[SECOND] = at + HZ;
                }
                SCC => {
                    self.scc.event(at);
                    self.due[SCC] = self.scc.next_event();
                }
                SOUND => {
                    let s = match &mut self.easc {
                        Some(e) => e.sample((HZ / SAMPLE) as u32),
                        None => self.asc.sample(),
                    };
                    self.push_sample(s);
                    self.asc_changed();
                    self.due[SOUND] = at + SAMPLE;
                }
                _ => {
                    self.via1.raise(via::IRQ_CA1);
                    self.due[TICK60] = at + TICK;
                }
            }
        }
    }
    fn adb_changed(&mut self) {
        self.due[ADB] = self.helper.as_ref().map_or(self.adb.deadline, |e| e.deadline());
    }
    fn via_changed(&mut self) {
        self.due[VIA1] = self.via1.next_tick().saturating_mul(E);
    }
    fn asc_changed(&mut self) {
        let line = self.easc.as_ref().is_some_and(Easc::irq);
        if self.asc.take_irq() || line & !std::mem::replace(&mut self.easc_line, line) {
            self.edges |= SOUND_IRQ;
        }
    }
    /// The interrupt and data request lines of the SCSI chip.
    pub fn scsi_lines(&self) -> u8 {
        self.scsi.irq() as u8 * SCSI_IRQ | self.scsi.drq() as u8 * SCSI_DRQ
    }
    fn scsi_changed(&mut self) {
        let lines = self.scsi_lines();
        self.edges |= lines & !std::mem::replace(&mut self.scsi_lines, lines);
    }

    /// `pins_a` is what the board puts on port A.
    pub fn via1(&mut self, reg: u8, now: u64, pins_a: u8, write: Option<u8>) -> u8 {
        let tick = now / E;
        let mut result = 0;
        match write {
            Some(v) => {
                if matches!(reg, 1 | 3 | 15) {
                    let sel = self.sel();
                    self.swim.before_select_change(sel, now);
                }
                match (self.via1.write(reg, tick, v), &mut self.helper) {
                    (Effect::PortB, Some(e)) => e.set_lines(self.via1.port_b(e.undriven()), now),
                    (Effect::PortB, None) => {
                        let b = self.via1.port_b(0xff);
                        self.rtc.lines(b & 1 != 0, b & 2 != 0, b & 4 != 0);
                        self.adb.set_state(b >> 4 & 3, now);
                    }
                    (Effect::ShiftOut, Some(e)) => e.byte_ready(now),
                    _ => {}
                }
                self.adb_changed();
            }
            None => {
                let pins_b = match &self.helper {
                    Some(e) => (e.line_high() as u8) << 3 | 0xf7,
                    None => self.rtc.data_out as u8 | (self.adb.int_high as u8) << 3 | 0xf6,
                };
                result = self.via1.read(reg, tick, pins_a, pins_b);
            }
        }
        self.via_changed();
        result
    }
    fn sel(&self) -> bool {
        self.via1.port_a(0xff) & 0x20 != 0
    }
    pub fn scc(&mut self, a: u32, now: u64, write: Option<u8>) -> u8 {
        let (ch, data) = ((a >> 1 & 1) as usize, a & 4 != 0);
        let mut result = 0;
        match write {
            Some(v) => self.scc.write(ch, data, v, now),
            None => result = self.scc.read(ch, data),
        }
        self.due[SCC] = self.scc.next_event();
        result
    }
    pub fn scsi(&mut self, reg: u8, dma: bool, write: Option<u8>) -> u8 {
        let mut result = 0;
        match write {
            Some(v) => self.scsi.write(reg, dma, v),
            None => result = self.scsi.read(reg, dma),
        }
        self.scsi_changed();
        result
    }
    pub fn asc(&mut self, a: u32, write: Option<u8>) -> u8 {
        let mut result = 0;
        match (&mut self.easc, write) {
            (Some(e), Some(v)) => e.write(a, v),
            (Some(e), None) => result = e.read(a),
            (None, Some(v)) => self.asc.write(a, v),
            (None, None) => result = self.asc.read(a),
        }
        self.asc_changed();
        result
    }
    pub fn swim(&mut self, reg: u8, now: u64, write: Option<u8>) -> u8 {
        let sel = self.sel();
        match write {
            Some(v) => {
                self.swim.write(reg, sel, now, v);
                0
            }
            None => self.swim.read(reg, sel, now),
        }
    }
}

state!(Io { via1, adb, scc, swim, scsi, asc, easc_line, rtc, audio, edges, scsi_lines, due; part easc, helper });
