//! Saved states as files: a header, the Mac without the zeros in its memory, and
//! a checksum. The ROM is not in it, and neither are hard disks and CDs.

use crate::machine::Machine;
use fridge_cpu::state::{Reader, State, Unfit};

const MAGIC: &[u8; 8] = b"Fridge68";
/// For changes that the marks of `state!` can't show, such as a field that means
/// something else now.
const LAYOUT: u32 = 1;
const CHUNK: usize = 64;

fn checksum(b: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let (words, rest) = b.as_chunks::<8>();
    for w in words {
        h = (h ^ u64::from_le_bytes(*w)).wrapping_mul(0x0100_0000_01b3).rotate_left(29);
    }
    rest.iter().for_each(|&b| h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    h
}
/// Counts of chunks: zeros, others, and then those.
fn pack(all: &[u8], out: &mut Vec<u8>) {
    (all.len() as u64).save(out);
    let (chunks, rest) = all.as_chunks::<CHUNK>();
    let mut at = 0;
    while at < chunks.len() {
        let zeros = chunks[at..].iter().take_while(|c| **c == [0; CHUNK]).count();
        let from = at + zeros;
        let others = chunks[from..].iter().take_while(|c| **c != [0; CHUNK]).count();
        (zeros as u32).save(out);
        (others as u32).save(out);
        out.extend_from_slice(chunks[from..from + others].as_flattened());
        at = from + others;
    }
    out.extend_from_slice(rest);
}
fn unpack(from: &mut Reader, most: usize) -> Result<Vec<u8>, Unfit> {
    let mut len = 0u64;
    len.load(from)?;
    let len = usize::try_from(len).ok().filter(|&n| n <= most).ok_or(Unfit)?;
    let mut all = Vec::with_capacity(len);
    while len - all.len() >= CHUNK {
        let mut n = (0u32, 0u32);
        n.load(from)?;
        let (zeros, others) = (n.0 as usize * CHUNK, n.1 as usize * CHUNK);
        if zeros + others == 0 || all.len() + zeros + others > len {
            return Err(Unfit);
        }
        all.resize(all.len() + zeros, 0);
        all.extend_from_slice(from.take(others)?);
    }
    all.extend_from_slice(from.take(len - all.len())?);
    Ok(all)
}

/// `rom`: the checksum at its start, which says which Mac this is. `more`: what
/// the program around the Mac wants to remember.
pub fn save(mac: &dyn Machine, rom: u32, more: &[u8]) -> Vec<u8> {
    let mut all = Vec::with_capacity(mac.ram().len() * 5 / 4);
    mac.save(&mut all);
    let mut out = MAGIC.to_vec();
    LAYOUT.save(&mut out);
    rom.save(&mut out);
    (mac.ram().len() as u64).save(&mut out);
    more.to_vec().save(&mut out);
    pack(&all, &mut out);
    checksum(&out).save(&mut out);
    out
}

/// The header of a state.
pub struct Opened<'a> {
    rom: u32,
    ram: usize,
    pub more: Vec<u8>,
    rest: Reader<'a>,
}
pub fn open(file: &[u8]) -> Result<Opened<'_>, String> {
    let damaged = |_: Unfit| "This saved state is damaged.".to_string();
    let Some((body, sum)) = file.split_last_chunk::<8>().filter(|_| file.starts_with(MAGIC)) else {
        return Err("This is not a saved state of Fridge68.".into());
    };
    if checksum(body) != u64::from_le_bytes(*sum) {
        return Err(damaged(Unfit));
    }
    let mut rest = Reader(&body[MAGIC.len()..]);
    let mut n = (0u32, 0u32, 0usize);
    n.load(&mut rest).map_err(damaged)?;
    if n.0 != LAYOUT {
        return Err(OTHER_VERSION.into());
    }
    let mut more = vec![];
    more.load(&mut rest).map_err(damaged)?;
    Ok(Opened { rom: n.1, ram: n.2, more, rest })
}
const OTHER_VERSION: &str = "This state was saved by another version of Fridge68, or with other hardware settings.";

impl Opened<'_> {
    /// Put it in a Mac that was made with the same settings. After an error, that
    /// Mac is of no use any more.
    pub fn load(mut self, mac: &mut dyn Machine, rom: u32) -> Result<(), String> {
        if rom != self.rom {
            return Err("This state was saved with another ROM.".into());
        }
        if mac.ram().len() != self.ram {
            return Err("This state was saved with another amount of memory.".into());
        }
        let all = unpack(&mut self.rest, self.ram * 2 + (64 << 20)).map_err(|_| OTHER_VERSION)?;
        let mut from = Reader(&all);
        match mac.load(&mut from) {
            Ok(()) if from.0.is_empty() => Ok(()),
            _ => Err(OTHER_VERSION.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Model;

    #[test]
    fn packing() {
        for (zeros, rest) in [(0, 0), (0, 5), (200, 0), (64, 64), (1000, 777), (6400, 3)] {
            let mut all = vec![0; zeros];
            all.extend((0..rest).map(|i| i as u8 | 1));
            all.extend(vec![0; zeros / 2]);
            let mut out = vec![];
            pack(&all, &mut out);
            assert_eq!(unpack(&mut Reader(&out), 1 << 20).unwrap(), all);
            assert!(unpack(&mut Reader(&out[..out.len() - 1]), 1 << 20).is_err());
        }
    }
    /// A Mac without a ROM still has all its chips.
    #[test]
    fn every_mac() {
        for m in Model::ALL {
            let build = |kb: u32| {
                let mut mac = m.build(vec![0; m.rom_size()], (kb as usize) << 10).unwrap();
                mac.run_frame();
                mac
            };
            let sizes = m.ram_sizes();
            let mut mac = build(sizes[0]);
            mac.move_mouse(3, 4);
            mac.key(5, true);
            mac.ram_at_mut(0x1000)[..4].copy_from_slice(b"Mac!");
            mac.run_frame();
            let file = save(&*mac, 7, b"more");
            let opened = open(&file).unwrap();
            assert_eq!(opened.more, b"more");
            let mut other = build(sizes[0]);
            opened.load(&mut *other, 7).unwrap();
            assert!(save(&*other, 7, b"more") == file, "{m:?}");
            for _ in 0..5 {
                mac.run_frame();
                other.run_frame();
            }
            assert!(save(&*other, 7, b"") == save(&*mac, 7, b""), "{m:?} goes on in another way");

            assert!(open(&file).unwrap().load(&mut *other, 8).unwrap_err().contains("ROM"));
            assert!(open(&file).unwrap().load(&mut *build(sizes[1]), 7).unwrap_err().contains("memory"));
            let mut bad = file.clone();
            bad[file.len() / 2] ^= 1;
            assert!(open(&bad).is_err());
            let mut with_card = build(sizes[0]);
            // The Macintosh II always has it.
            if m != Model::Ii && with_card.install_card() {
                assert!(open(&file).unwrap().load(&mut *with_card, 7).unwrap_err().contains("settings"));
            }
        }
        assert!(open(b"").is_err() && open(&[0; 99]).is_err());
    }
}
