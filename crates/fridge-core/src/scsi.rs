//! NCR 5380 and the drives on its bus.
//!
//! The targets answer at once, so REQ is always up when a byte is due.

use crate::cdrom::{Answer, Cdrom};
use crate::disk::Disk;
use fridge_cpu::state;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Free,
    /// A target has answered selection and waits for SEL to drop.
    Selected,
    Command,
    DataIn,
    DataOut,
    Status,
    MessageIn,
    MessageOut,
}
impl Phase {
    /// MSG, C/D, I/O as in the Target Command Register.
    fn lines(self) -> u8 {
        match self {
            Phase::DataIn => 1,
            Phase::Command => 2,
            Phase::Status => 3,
            Phase::MessageOut => 6,
            Phase::MessageIn => 7,
            _ => 0,
        }
    }
    fn transfers(self) -> bool {
        !matches!(self, Phase::Free | Phase::Selected)
    }
}

const ICR_RST: u8 = 0x80;
const ICR_ACK: u8 = 0x10;
const ICR_BSY: u8 = 0x08;
const ICR_SEL: u8 = 0x04;
const ICR_ATN: u8 = 0x02;
const ICR_DATA: u8 = 0x01;
const MR_DMA: u8 = 2;
const MR_ARBITRATE: u8 = 1;

pub struct Target {
    pub disk: Box<dyn Disk>,
    sense: u8,
    asc: u8,
}

pub struct Scsi {
    pub targets: [Option<Target>; 7],
    pub cdroms: [Option<Cdrom>; 7],
    odr: u8,
    icr: u8,
    mr: u8,
    tcr: u8,
    irq: bool,
    dma_started: bool,
    /// A DMA send has emptied the output register, so DRQ stays up even if the
    /// target has moved on. The ROM waits for this after the last byte.
    sent: bool,

    phase: Phase,
    target: usize,
    req: bool,
    cmd: Vec<u8>,
    buf: Vec<u8>,
    pos: usize,
    status: u8,
    /// Another controller holds ATN, so message bytes keep coming.
    more_messages: bool,
    /// Set by each access that moved data, for a drive light.
    pub activity: u64,
}

impl Default for Scsi {
    fn default() -> Self {
        Self {
            targets: Default::default(),
            cdroms: Default::default(),
            odr: 0,
            icr: 0,
            mr: 0,
            tcr: 0,
            irq: false,
            dma_started: false,
            sent: false,
            phase: Phase::Free,
            target: 0,
            req: false,
            cmd: vec![],
            buf: vec![],
            pos: 0,
            status: 0,
            more_messages: false,
            activity: 0,
        }
    }
}

impl Scsi {
    pub fn attach(&mut self, id: usize, disk: Box<dyn Disk>) {
        self.targets[id] = Some(Target { disk, sense: 0, asc: 0 });
    }
    /// Whether a device has this ID.
    pub fn answers(&self, id: usize) -> bool {
        id < 7 && (self.targets[id].is_some() || self.cdroms[id].is_some())
    }
    pub fn reset(&mut self) {
        self.cdroms.iter_mut().flatten().for_each(Cdrom::reset);
        (self.odr, self.icr, self.mr, self.tcr) = (0, 0, 0, 0);
        self.irq = false;
        self.dma_started = false;
        self.sent = false;
        self.bus_free();
    }
    fn bus_free(&mut self) {
        self.phase = Phase::Free;
        self.req = false;
    }
    fn enter(&mut self, p: Phase) {
        self.phase = p;
        self.pos = 0;
        self.req = true;
        if self.mr & MR_DMA != 0 && p.lines() != self.tcr & 7 {
            self.irq = true;
        }
    }

    fn phase_match(&self) -> bool {
        self.phase.lines() == self.tcr & 7
    }
    pub fn irq(&self) -> bool {
        self.irq
    }
    /// A pseudo-DMA access would not have to wait.
    pub fn ready(&self) -> bool {
        self.dma_ready()
    }
    pub fn drq(&self) -> bool {
        self.sent || self.dma_ready()
    }
    /// A pseudo-DMA access now would move a byte across the bus.
    fn dma_ready(&self) -> bool {
        self.mr & MR_DMA != 0 && self.dma_started && self.req && self.phase.transfers() && self.phase_match()
    }
    /// What is on the data lines.
    fn bus_data(&self) -> u8 {
        match self.phase {
            Phase::DataIn => self.buf.get(self.pos).copied().unwrap_or(0),
            Phase::Status => self.status,
            Phase::MessageIn => 0, // COMMAND COMPLETE
            _ if self.icr & ICR_DATA != 0 || self.mr & MR_ARBITRATE != 0 => self.odr,
            _ => 0,
        }
    }

    pub fn read(&mut self, reg: u8, dack: bool) -> u8 {
        if dack {
            let v = self.bus_data();
            if self.dma_ready() {
                self.handshake();
            }
            return v;
        }
        match reg & 7 {
            0 => self.bus_data(),
            1 => {
                let aip = if self.mr & MR_ARBITRATE != 0 && self.phase == Phase::Free { 0x40 } else { 0 };
                self.icr & 0x9f | aip
            }
            2 => self.mr,
            3 => self.tcr,
            4 => {
                // While receiving in DMA mode the chip takes each byte at once and
                // answers the target itself, so its REQ is already gone.
                let taken = self.phase == Phase::DataIn && self.dma_ready();
                let busy = self.phase != Phase::Free || self.icr & ICR_BSY != 0;
                self.icr & ICR_RST
                    | (busy as u8) << 6
                    | ((self.req && !taken) as u8) << 5
                    | self.phase.lines() << 2
                    | (self.icr & ICR_SEL) >> 1
            }
            5 => {
                (self.drq() as u8) << 6
                    | (self.irq as u8) << 4
                    | (self.phase_match() as u8) << 3
                    | (self.icr & ICR_ATN)
                    | (self.icr & ICR_ACK) >> 4
            }
            6 => self.bus_data(),
            _ => {
                self.irq = false;
                0
            }
        }
    }

    pub fn write(&mut self, reg: u8, dack: bool, v: u8) {
        if dack {
            self.odr = v;
            self.sent = self.dma_ready();
            if self.sent {
                self.handshake();
            }
            return;
        }
        match reg & 7 {
            0 => self.odr = v,
            1 => self.write_icr(v),
            2 => {
                self.mr = v;
                if v & MR_DMA == 0 {
                    self.dma_started = false;
                    self.sent = false;
                }
            }
            3 => self.tcr = v,
            4 => {}
            _ => {
                self.dma_started = true;
                self.sent = false;
                if self.mr & MR_DMA != 0 && self.req && !self.phase_match() {
                    self.irq = true;
                }
            }
        }
    }

    fn write_icr(&mut self, v: u8) {
        let was = std::mem::replace(&mut self.icr, v);
        if v & ICR_RST != 0 {
            self.reset();
            self.icr = v & ICR_RST;
            self.irq = true;
            return;
        }
        if self.phase == Phase::Free && v & (ICR_SEL | ICR_DATA | ICR_BSY) == ICR_SEL | ICR_DATA {
            // Selection: the host's own ID (7) is ignored.
            if let Some(id) = (0..7).rev().find(|&i| self.odr >> i & 1 != 0 && self.answers(i)) {
                self.target = id;
                self.phase = Phase::Selected;
            }
        }
        if self.phase == Phase::Selected && v & ICR_SEL == 0 {
            self.cmd.clear();
            self.enter(if v & ICR_ATN != 0 { Phase::MessageOut } else { Phase::Command });
        }
        if self.phase.transfers() {
            if v & !was & ICR_ACK != 0 {
                self.req = false;
            } else if was & !v & ICR_ACK != 0 && !self.req {
                self.handshake();
            }
        }
    }

    /// One byte has crossed the bus.
    fn handshake(&mut self) {
        self.req = true;
        self.pos += 1;
        match self.phase {
            Phase::Command => {
                self.cmd.push(self.odr);
                let want = match self.cmd[0] >> 5 {
                    0 => 6,
                    5 => 12,
                    _ => 10,
                };
                if self.cmd.len() == want {
                    self.execute();
                }
            }
            Phase::DataIn if self.pos >= self.buf.len() => self.enter(Phase::Status),
            Phase::DataOut => {
                self.buf[self.pos - 1] = self.odr;
                if self.pos == self.buf.len() {
                    self.finish_write();
                    self.enter(Phase::Status);
                }
            }
            Phase::Status => self.enter(Phase::MessageIn),
            Phase::MessageIn => self.bus_free(),
            Phase::MessageOut if self.more_messages => {}
            Phase::MessageOut => self.enter(Phase::Command),
            _ => {}
        }
    }

    // ---- the bus as another controller drives it -------------------------------

    /// Select a target; true if one answers. `attention` makes it ask for
    /// messages first.
    pub fn connect(&mut self, id: usize, attention: bool) -> bool {
        self.bus_free();
        if !self.answers(id) {
            return false;
        }
        self.target = id;
        self.cmd.clear();
        self.more_messages = false;
        self.enter(if attention { Phase::MessageOut } else { Phase::Command });
        true
    }
    pub fn connected(&self) -> bool {
        self.phase.transfers()
    }
    /// The MSG, C/D and I/O lines.
    pub fn phase_lines(&self) -> u8 {
        self.phase.lines()
    }
    /// Bytes that the target will still send in a data phase.
    pub fn data_left(&self) -> usize {
        if self.phase == Phase::DataIn {
            self.buf.len() - self.pos
        } else {
            0
        }
    }
    /// The byte that the target has put on the bus.
    pub fn peek(&self) -> u8 {
        self.bus_data()
    }
    /// Acknowledge it.
    pub fn accept(&mut self) {
        self.handshake();
    }
    /// Send a byte; `last` ends a message.
    pub fn send(&mut self, v: u8, last: bool) {
        self.more_messages = !last;
        self.odr = v;
        self.handshake();
    }

    fn good(&mut self) {
        self.status = 0;
        self.enter(Phase::Status);
    }
    fn check(&mut self, sense: u8, asc: u8) {
        if let Some(t) = &mut self.targets[self.target] {
            (t.sense, t.asc) = (sense, asc);
        }
        self.status = 2;
        self.enter(Phase::Status);
    }
    fn reply(&mut self, mut data: Vec<u8>, limit: usize) {
        data.truncate(limit);
        self.status = 0;
        if data.is_empty() {
            return self.enter(Phase::Status);
        }
        self.buf = data;
        self.enter(Phase::DataIn);
    }
    /// Block address and count of the current READ/WRITE.
    fn extent(&self) -> (u32, u32) {
        let c = &self.cmd;
        if c[0] & 0xe0 == 0 {
            let n = if c[4] == 0 { 256 } else { c[4] as u32 };
            ((c[1] as u32 & 0x1f) << 16 | (c[2] as u32) << 8 | c[3] as u32, n)
        } else {
            (u32::from_be_bytes([c[2], c[3], c[4], c[5]]), (c[7] as u32) << 8 | c[8] as u32)
        }
    }

    fn execute(&mut self) {
        self.activity += 1;
        let c = self.cmd.clone();
        if let Some(cd) = &mut self.cdroms[self.target] {
            self.status = 0;
            return match cd.command(&c) {
                Answer::Good => self.good(),
                Answer::Send(d) => self.reply(d, usize::MAX),
                Answer::Take(n) => {
                    self.buf = vec![0; n];
                    self.enter(Phase::DataOut);
                }
                Answer::Error => {
                    self.status = 2;
                    self.enter(Phase::Status);
                }
            };
        }
        // Only LUN 0 exists.
        if c[1] >> 5 != 0 && !matches!(c[0], 0x03 | 0x12) {
            return self.check(5, 0x25);
        }
        let Some(t) = &mut self.targets[self.target] else { return self.bus_free() };
        let blocks = t.disk.blocks();
        match c[0] {
            0x1b => {
                if c[4] & 3 == 3 {
                    t.disk.reload();
                }
                self.good();
            }
            // Test unit ready, rezero, reassign, seek, diagnostics, prevent
            // removal, seek(10), verify
            0x00 | 0x01 | 0x0b | 0x1d | 0x1e | 0x2b | 0x2f => self.good(),
            0x04 => self.good(), // FORMAT UNIT: the image is already "formatted"
            0x03 => {
                let mut d = vec![0; 18];
                d[0] = 0x70;
                d[2] = std::mem::take(&mut t.sense);
                d[7] = 10;
                d[12] = std::mem::take(&mut t.asc);
                self.reply(d, if c[4] == 0 { 4 } else { c[4] as usize });
            }
            0x08 | 0x28 => {
                let (at, n) = self.extent();
                if at as u64 + n as u64 > blocks as u64 {
                    return self.check(5, 0x21);
                }
                let mut d = vec![0; n as usize * 512];
                let t = self.targets[self.target].as_mut().unwrap();
                match t.disk.read(at, &mut d) {
                    Ok(()) => self.reply(d, usize::MAX),
                    Err(_) => self.check(3, 0x11),
                }
            }
            0x0a | 0x2a => {
                if t.disk.read_only() {
                    return self.check(7, 0x27);
                }
                let (at, n) = self.extent();
                if at as u64 + n as u64 > blocks as u64 {
                    return self.check(5, 0x21);
                }
                if n == 0 {
                    return self.good();
                }
                self.status = 0;
                self.buf = vec![0; n as usize * 512];
                self.enter(Phase::DataOut);
            }
            0x12 => {
                // Identify as a drive Apple shipped, so that Apple's own
                // formatting software accepts it.
                let mut d = vec![0u8; 36];
                d[0] = if c[1] >> 5 != 0 { 0x7f } else { 0 };
                d[2] = 1;
                d[4] = 31;
                d[8..16].copy_from_slice(b" SEAGATE");
                d[16..32].copy_from_slice(b"          ST225N");
                d[32..36].copy_from_slice(b"1.00");
                self.reply(d, c[4] as usize);
            }
            0x15 => {
                if c[4] == 0 {
                    return self.good();
                }
                self.status = 0;
                self.buf = vec![0; c[4] as usize];
                self.enter(Phase::DataOut);
            }
            0x1a => {
                let d = mode_sense(blocks, t.disk.read_only(), c[2] & 0x3f, c[1] & 8 != 0);
                match d {
                    Some(d) => self.reply(d, c[4] as usize),
                    None => self.check(5, 0x24),
                }
            }
            0x25 => {
                let mut d = blocks.wrapping_sub(1).to_be_bytes().to_vec();
                d.extend(512u32.to_be_bytes());
                self.reply(d, 8);
            }
            _ => self.check(5, 0x20),
        }
    }
    fn finish_write(&mut self) {
        if let Some(cd) = &mut self.cdroms[self.target] {
            return cd.taken(&self.buf);
        }
        if matches!(self.cmd[0], 0x0a | 0x2a) {
            let (at, _) = self.extent();
            let t = self.targets[self.target].as_mut().unwrap();
            if t.disk.write(at, &self.buf).is_err() {
                (t.sense, t.asc) = (3, 0x03);
                self.status = 2;
            }
        }
    }
}

fn mode_sense(blocks: u32, read_only: bool, page: u8, no_descriptor: bool) -> Option<Vec<u8>> {
    let (heads, sectors) = (4u32, 17u32);
    let cylinders = blocks.div_ceil(heads * sectors);
    let mut d = vec![0, 0, if read_only { 0x80 } else { 0 }, if no_descriptor { 0 } else { 8 }];
    if !no_descriptor {
        d.extend(blocks.min(0xff_ffff).to_be_bytes());
        d.extend(512u32.to_be_bytes());
    }
    let fixed = d.len();
    let mut add = |code: u8, body: &[u8]| {
        if page == code || page == 0x3f {
            d.extend([code, body.len() as u8]);
            d.extend(body);
        }
    };
    add(1, &[0, 8, 0, 0, 0, 0]);
    let mut format = [0u8; 22];
    format[1] = heads as u8;
    format[8..10].copy_from_slice(&(sectors as u16).to_be_bytes());
    format[10..12].copy_from_slice(&512u16.to_be_bytes());
    format[13] = 1;
    add(3, &format);
    let mut geometry = [0u8; 22];
    geometry[..3].copy_from_slice(&cylinders.to_be_bytes()[1..]);
    geometry[3] = heads as u8;
    geometry[18..20].copy_from_slice(&3600u16.to_be_bytes());
    add(4, &geometry);
    add(0x30, b"APPLE COMPUTER, INC   ");
    if d.len() == fixed && page != 0 {
        return None;
    }
    d[0] = (d.len() - 1) as u8;
    Some(d)
}

state!(
    enum Phase {
        Free,
        Selected,
        Command,
        DataIn,
        DataOut,
        Status,
        MessageIn,
        MessageOut,
    }
);
state!(Target { sense, asc; skip disk });
state!(Scsi { odr, icr, mr, tcr, irq, dma_started, sent, phase, target, req, cmd, buf, pos, status, more_messages, activity; part targets, cdroms });

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::MemDisk;

    fn start(s: &mut Scsi, id: usize, cmd: &[u8]) {
        s.write(0, false, 1 << id | 0x80);
        s.write(1, false, ICR_SEL | ICR_DATA);
        assert!(s.read(4, false) & 0x40 != 0, "target answers with BSY");
        s.write(1, false, ICR_DATA);
        for &b in cmd {
            put(s, b);
        }
    }
    fn put(s: &mut Scsi, b: u8) {
        assert!(s.read(4, false) & 0x20 != 0);
        s.write(0, false, b);
        s.write(1, false, ICR_DATA | ICR_ACK);
        s.write(1, false, ICR_DATA);
    }
    fn get(s: &mut Scsi) -> u8 {
        assert!(s.read(4, false) & 0x20 != 0);
        let b = s.read(0, false);
        s.write(1, false, ICR_ACK);
        s.write(1, false, 0);
        b
    }

    #[test]
    fn write_then_read_back() {
        let mut s = Scsi::default();
        s.attach(3, Box::new(MemDisk(vec![0; 512 * 100])));
        start(&mut s, 3, &[0x0a, 0, 0, 7, 1, 0]);
        s.write(2, false, MR_DMA);
        s.write(3, false, 0);
        s.write(5, false, 0);
        for i in 0..512 {
            assert!(s.read(5, false) & 0x40 != 0);
            s.write(0, true, (i * 3) as u8);
        }
        assert_eq!(s.read(5, false) & 0x58, 0x50, "phase mismatch, output register empty");
        s.write(2, false, 0);
        assert_eq!(s.read(5, false) & 0x40, 0);
        assert_eq!((get(&mut s), get(&mut s)), (0, 0));
        assert_eq!(s.read(4, false) & 0x40, 0, "bus free");

        start(&mut s, 3, &[0x08, 0, 0, 7, 1, 0]);
        for i in 0..512 {
            assert_eq!(get(&mut s), (i * 3) as u8);
        }
        assert_eq!((get(&mut s), get(&mut s)), (0, 0));
    }

    #[test]
    fn absent_target_stays_silent() {
        let mut s = Scsi::default();
        s.write(0, false, 0x81);
        s.write(1, false, ICR_SEL | ICR_DATA);
        assert_eq!(s.read(4, false) & 0x40, 0);
    }
}
