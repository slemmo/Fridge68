//! An AppleCD 300i: a Sony CDU-8003A on the SCSI bus, for discs with one data
//! track. The disc image holds only the data, 2048 bytes for each sector.

use crate::disk::{Disk, FileDisk};
use fridge_cpu::state;
use std::io::{Read, Seek, SeekFrom};

/// Open a disc image: the data alone, or raw sectors of 2352 bytes (.bin), of
/// which the first track must be data.
pub fn open(path: &std::path::Path) -> std::io::Result<Box<dyn Disk>> {
    let mut file = std::fs::File::open(path)?;
    let mut start = [0; 16];
    let n = file.read(&mut start)?;
    if n == 16 && start[..12] == SYNC {
        let sectors = (file.metadata()?.len() / RAW) as u32;
        // Mode 2 has 8 more bytes before the data.
        return Ok(Box::new(RawDisc { file, sectors, skip: if start[15] == 2 { 24 } else { 16 } }));
    }
    Ok(Box::new(FileDisk::open(path, true)?))
}
const RAW: u64 = 2352;
const SYNC: [u8; 12] = [0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0];
struct RawDisc {
    file: std::fs::File,
    sectors: u32,
    skip: u64,
}
impl Disk for RawDisc {
    fn blocks(&self) -> u32 {
        self.sectors * 4
    }
    fn read(&mut self, block: u32, out: &mut [u8]) -> std::io::Result<()> {
        for (i, o) in out.chunks_exact_mut(512).enumerate() {
            let b = block as u64 + i as u64;
            self.file.seek(SeekFrom::Start(b / 4 * RAW + self.skip + b % 4 * 512))?;
            self.file.read_exact(o)?;
        }
        Ok(())
    }
    fn write(&mut self, _: u32, _: &[u8]) -> std::io::Result<()> {
        Err(std::io::ErrorKind::PermissionDenied.into())
    }
    fn read_only(&self) -> bool {
        true
    }
}

/// What a drive does with a command.
pub enum Answer {
    Good,
    Send(Vec<u8>),
    /// It wants this many bytes, and `Cdrom::taken` gets them.
    Take(usize),
    Error,
}

// Sense keys with their additional codes.
const NO_DISC: (u8, u8) = (2, 0xb0);
const UNREADABLE: (u8, u8) = (3, 0x11);
const UNKNOWN: (u8, u8) = (5, 0x20);
const OUT_OF_RANGE: (u8, u8) = (5, 0x21);
const BAD_FIELD: (u8, u8) = (5, 0x24);
const LOCKED: (u8, u8) = (5, 0x80);
const NOT_AUDIO: (u8, u8) = (5, 0x84);
const NEW_DISC: (u8, u8) = (6, 0x28);
const WRITE_PROTECTED: (u8, u8) = (7, 0x27);

/// Data track, digital copy prohibited.
const CONTROL: u8 = 0x14;

pub struct Cdrom {
    disc: Option<Box<dyn Disk>>,
    /// Bytes in a block, as the Mac has set it.
    block: u32,
    sense: (u8, u8),
    /// To report before the next command.
    news: Option<(u8, u8)>,
    locked: bool,
    /// The Mac ejected the disc, which lies in the open drive. The next reset
    /// of the bus takes it in again, unless the host has collected it with
    /// `remove`: a Mac that restarts may eject the disc it is to start from.
    pub ejected: bool,
}

/// Minutes, seconds and frames, from two seconds before the first sector.
fn msf(sector: u32) -> [u8; 3] {
    let f = sector + 150;
    [(f / 4500) as u8, (f / 75 % 60) as u8, (f % 75) as u8]
}
fn bcd(v: u8) -> u8 {
    v / 10 << 4 | v % 10
}

impl Cdrom {
    pub fn new(disc: Option<Box<dyn Disk>>) -> Self {
        Self { disc, block: 2048, sense: (0, 0), news: None, locked: false, ejected: false }
    }
    pub fn insert(&mut self, disc: Box<dyn Disk>) {
        self.disc = Some(disc);
        self.news = Some(NEW_DISC);
        self.ejected = false;
    }
    pub fn remove(&mut self) {
        (self.disc, self.ejected) = (None, false);
    }
    pub fn has_disc(&self) -> bool {
        self.disc.is_some()
    }
    pub fn reset(&mut self) {
        (self.block, self.locked, self.sense, self.news) = (2048, false, (0, 0), None);
        self.ejected = false;
    }

    fn fail(&mut self, sense: (u8, u8)) -> Answer {
        self.sense = sense;
        Answer::Error
    }
    /// The size of the disc in sectors of 2048 bytes.
    fn sectors(&self) -> u32 {
        self.disc.as_ref().map_or(0, |d| d.blocks() / 4)
    }

    pub fn command(&mut self, c: &[u8]) -> Answer {
        let short = c[4] as usize;
        let long = || (c[7] as usize) << 8 | c[8] as usize;
        let cut = |mut d: Vec<u8>, n: usize| {
            d.truncate(n);
            if d.is_empty() {
                Answer::Good
            } else {
                Answer::Send(d)
            }
        };
        match c[0] {
            0x03 => {
                let (key, code) = self.news.take().unwrap_or(std::mem::take(&mut self.sense));
                let mut d = vec![0; 18];
                (d[0], d[2], d[7], d[12]) = (0x70, key, 10, code);
                return cut(d, if short == 0 { 4 } else { short });
            }
            0x12 => {
                let mut d = vec![if c[1] >> 5 == 0 { 5 } else { 0x7f }, 0x80, 2, 1, 31, 0, 0, 0x18];
                d.extend(b"SONY    CD-ROM CDU-8003A1.9a");
                return cut(d, short);
            }
            _ => {}
        }
        if c[1] >> 5 != 0 {
            return self.fail((5, 0x25));
        }
        if let Some(news) = self.news.take() {
            return self.fail(news);
        }
        match c[0] {
            // Reserve, release, diagnostics
            0x16 | 0x17 | 0x1d => return Answer::Good,
            0x1e => {
                self.locked = c[4] & 1 != 0;
                return Answer::Good;
            }
            0x15 => return if short == 0 { Answer::Good } else { Answer::Take(short) },
            0x1a => {
                return match self.mode_sense(c) {
                    Some(d) => cut(d, short),
                    None => self.fail(BAD_FIELD),
                }
            }
            0x0a | 0x2a | 0x04 => return self.fail(WRITE_PROTECTED),
            _ => {}
        }
        let sectors = self.sectors();
        let block = self.block;
        let Some(disc) = self.disc.as_mut().filter(|_| !self.ejected) else { return self.fail(NO_DISC) };
        match c[0] {
            // Test unit ready, rezero, seek, verify
            0x00 | 0x01 | 0x0b | 0x2b | 0x2f => Answer::Good,
            0x1b => {
                if c[4] & 3 == 2 {
                    if self.locked {
                        return self.fail(LOCKED);
                    }
                    self.ejected = true;
                }
                Answer::Good
            }
            0x08 | 0x28 => {
                let (at, n) = if c[0] == 8 {
                    let n = if c[4] == 0 { 256 } else { c[4] as u32 };
                    ((c[1] as u32 & 0x1f) << 16 | (c[2] as u32) << 8 | c[3] as u32, n)
                } else {
                    (u32::from_be_bytes([c[2], c[3], c[4], c[5]]), long() as u32)
                };
                if (at as u64 + n as u64) * block as u64 > sectors as u64 * 2048 {
                    return self.fail(OUT_OF_RANGE);
                }
                if n == 0 {
                    return Answer::Good;
                }
                let mut d = vec![0; n as usize * block as usize];
                match disc.read(at * (block / 512), &mut d) {
                    Ok(()) => Answer::Send(d),
                    Err(_) => self.fail(UNREADABLE),
                }
            }
            0x25 => {
                let mut d = (sectors * (2048 / block)).wrapping_sub(1).to_be_bytes().to_vec();
                d.extend(block.to_be_bytes());
                Answer::Send(d)
            }
            0x43 => {
                // Table of contents: track 1 and the end of the disc.
                let place = |s: u32| {
                    let m = msf(s);
                    if c[1] & 2 != 0 {
                        [0, m[0], m[1], m[2]]
                    } else {
                        s.to_be_bytes()
                    }
                };
                let mut d = vec![0, 0, 1, 1];
                if c[6] <= 1 {
                    d.extend([0, CONTROL, 1, 0]);
                    d.extend(place(0));
                } else if c[6] != 0xaa {
                    return self.fail(BAD_FIELD);
                }
                d.extend([0, CONTROL, 0xaa, 0]);
                d.extend(place(sectors));
                d[1] = d.len() as u8 - 2;
                cut(d, long())
            }
            0x42 => {
                let mut d = vec![0, 0x15, 0, 0]; // no sound is playing
                if c[2] & 0x40 != 0 {
                    if c[3] != 1 {
                        // No catalogue number or ISRC
                        d.extend([0; 20]);
                        (d[4], d[5], d[6]) = (c[3], CONTROL, 1);
                    } else {
                        d.extend([1, CONTROL, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
                    }
                    d[3] = d.len() as u8 - 4;
                }
                cut(d, long())
            }
            0x44 => {
                let at = u32::from_be_bytes([c[2], c[3], c[4], c[5]]);
                let m = msf(at / (2048 / block));
                let place = if c[1] & 2 != 0 { [0, m[0], m[1], m[2]] } else { at.to_be_bytes() };
                let mut d = vec![1, 0, 0, 0];
                d.extend(place);
                cut(d, long())
            }
            0xc1 => {
                // Sony's own way to ask for the table of contents, in decimal.
                let at = |s: u32| msf(s).map(bcd);
                let end = at(sectors);
                let n = long();
                match c[9] >> 6 {
                    0 => cut(vec![1, 1, 0, 0], n),
                    1 => cut(vec![end[0], end[1], end[2], 0], n),
                    2 => {
                        let s = at(0);
                        cut([CONTROL, s[0], s[1], s[2]].repeat(n.div_ceil(4)), n)
                    }
                    _ => self.fail(BAD_FIELD),
                }
            }
            // Playing sound
            0x45 | 0x47 | 0x48 | 0x4b | 0xc2..=0xc9 => self.fail(NOT_AUDIO),
            _ => self.fail(UNKNOWN),
        }
    }

    /// The bytes of a MODE SELECT: a size of blocks can come with it.
    pub fn taken(&mut self, d: &[u8]) {
        if d.len() >= 12 && d[3] >= 8 {
            let n = u32::from_be_bytes([0, d[9], d[10], d[11]]);
            if matches!(n, 512 | 1024 | 2048) {
                self.block = n;
            }
        }
    }
    fn mode_sense(&self, c: &[u8]) -> Option<Vec<u8>> {
        let (page, kind) = (c[2] & 0x3f, c[2] >> 6);
        let changeable = kind == 1;
        let mut d = vec![0; 4];
        if c[1] & 8 == 0 {
            d[3] = 8;
            let block = if kind == 0 { self.block } else { 2048 };
            d.extend((self.sectors() * (2048 / block)).min(0xff_ffff).to_be_bytes());
            d.extend(if changeable { 0xff_ffff } else { block }.to_be_bytes());
        }
        let fixed = d.len();
        let mut add = |code: u8, body: &[u8], mask: &[u8]| {
            if page == code || page == 0x3f {
                d.extend([code, body.len() as u8]);
                d.extend(if changeable { mask } else { body });
            }
        };
        add(1, &[0; 6], &[0xff, 0xff, 0, 0, 0, 0]);
        add(2, &[0; 14], &[0; 14]);
        add(8, &[0; 6], &[0; 6]);
        add(9, &[0, 0, 0, 0, 1, 0xff, 2, 0xff, 0, 0, 0, 0, 0, 0], &[0; 14]);
        let mut name = [0; 30];
        name[..22].copy_from_slice(b"APPLE COMPUTER, INC   ");
        add(0x30, &name, &[0; 30]);
        if d.len() == fixed && page != 0 {
            return None;
        }
        d[0] = d.len() as u8 - 1;
        Some(d)
    }
}

state!(Cdrom { block, sense, news, locked, ejected; skip disc });

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::MemDisk;

    fn drive() -> Cdrom {
        let data = (0..2048 * 100).map(|i| (i / 512) as u8).collect();
        Cdrom::new(Some(Box::new(MemDisk(data))))
    }
    fn sent(a: Answer) -> Vec<u8> {
        match a {
            Answer::Send(d) => d,
            _ => panic!("no data"),
        }
    }

    #[test]
    fn blocks_of_both_sizes() {
        let mut d = drive();
        assert_eq!(sent(d.command(&[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0])), [0, 0, 0, 99, 0, 0, 8, 0]);
        let r = sent(d.command(&[0x28, 0, 0, 0, 0, 3, 0, 0, 1, 0]));
        assert_eq!((r.len(), r[0], r[2047]), (2048, 12, 15));
        assert!(matches!(d.command(&[0x15, 0x10, 0, 0, 12, 0]), Answer::Take(12)));
        d.taken(&[0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 2, 0]);
        assert_eq!(sent(d.command(&[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0])), [0, 0, 1, 0x8f, 0, 0, 2, 0]);
        assert_eq!(sent(d.command(&[0x08, 0, 0, 13, 1, 0])), [13; 512]);
        assert!(matches!(d.command(&[0x08, 0, 1, 0x90, 1, 0]), Answer::Error));
        assert_eq!(sent(d.command(&[3, 0, 0, 0, 18, 0]))[12], 0x21);
    }

    #[test]
    fn raw_sectors() {
        let path = std::env::temp_dir().join(format!("fridge68-raw-{}", std::process::id()));
        for (mode, skip) in [(1, 16), (2, 24)] {
            let mut image = vec![];
            for s in 0..3u8 {
                let mut d = vec![0xee; 2352];
                d[..12].copy_from_slice(&SYNC);
                d[15] = mode;
                (0..2048).for_each(|i| d[skip + i] = s * 4 + (i / 512) as u8);
                image.extend(d);
            }
            std::fs::write(&path, image).unwrap();
            let mut d = open(&path).unwrap();
            let mut out = [0; 5 * 512];
            d.read(3, &mut out).unwrap();
            assert_eq!(d.blocks(), 12);
            assert!(out.chunks(512).enumerate().all(|(i, b)| b.iter().all(|v| *v == i as u8 + 3)));
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn eject_and_insert() {
        let mut d = drive();
        d.command(&[0x1e, 0, 0, 0, 1, 0]);
        assert!(matches!(d.command(&[0x1b, 0, 0, 0, 2, 0]), Answer::Error));
        d.command(&[0x1e, 0, 0, 0, 0, 0]);
        assert!(matches!(d.command(&[0x1b, 0, 0, 0, 2, 0]), Answer::Good));
        assert!(d.ejected && matches!(d.command(&[0; 6]), Answer::Error));
        d.insert(Box::new(MemDisk(vec![0; 2048])));
        assert!(matches!(d.command(&[0; 6]), Answer::Error));
        assert_eq!(sent(d.command(&[3, 0, 0, 0, 18, 0]))[2], 6);
        assert!(matches!(d.command(&[0; 6]), Answer::Good));
    }
}
