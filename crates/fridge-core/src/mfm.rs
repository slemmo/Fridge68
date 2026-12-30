//! MFM tracks of 720K and 1.44 MB disks, one entry per byte cell.

pub const SECTOR: usize = 512;
/// Set on bytes written with a missing clock pulse.
pub const MARK: u16 = 0x100;
const A1: u16 = MARK | 0xa1;
const C2: u16 = MARK | 0xc2;

pub fn crc(crc: u16, byte: u8) -> u16 {
    (0..8).fold(crc ^ (byte as u16) << 8, |c, _| c << 1 ^ if c & 0x8000 != 0 { 0x1021 } else { 0 })
}
fn field_crc(cells: &[u16]) -> u16 {
    cells.iter().fold(0xffff, |c, &b| crc(c, b as u8))
}

/// Byte cells in one revolution (300 rpm at 500 or 250 kbit/s).
pub fn track_bytes(sectors: usize) -> usize {
    if sectors == 18 { 12_500 } else { 6_250 }
}

pub fn encode_track<'a>(track: usize, side: usize, sectors: usize, data: impl Fn(usize) -> &'a [u8]) -> Vec<u16> {
    let gap3 = if sectors == 18 { 101 } else { 84 };
    let mut t = vec![0x4e; 80];
    t.extend([0; 12]);
    t.extend([C2, C2, C2, 0xfc]);
    t.extend([0x4e; 50]);
    let field = |t: &mut Vec<u16>, body: &mut dyn Iterator<Item = u8>| {
        t.extend([0; 12]);
        let from = t.len();
        t.extend([A1; 3]);
        t.extend(body.map(u16::from));
        let c = field_crc(&t[from..]);
        t.extend([c >> 8, c & 0xff]);
    };
    for s in 0..sectors {
        field(&mut t, &mut [0xfe, track as u8, side as u8, s as u8 + 1, 2].into_iter());
        t.extend([0x4e; 22]);
        field(&mut t, &mut std::iter::once(0xfb).chain(data(s).iter().copied()));
        t.extend(std::iter::repeat_n(0x4e, gap3));
    }
    t.resize(track_bytes(sectors), 0x4e);
    t
}

/// Every readable sector: track, side, number from 1, data.
pub fn decode_track(t: &[u16]) -> Vec<(u8, u8, u8, Vec<u8>)> {
    let n = t.len();
    let at = |i: usize| t[i % n];
    let mark = |i: usize, id: u16| (0..3).all(|k| at(i + k) == A1) && at(i + 3) == id;
    let good = |i: usize, len: usize| (i..i + len).fold(0xffff, |c, k| crc(c, at(k) as u8)) == 0;
    let mut out = vec![];
    for i in 0..n {
        if !mark(i, 0xfe) || !good(i, 10) || at(i + 7) != 2 {
            continue;
        }
        if let Some(d) = (i + 10..i + 80).find(|&d| mark(d, 0xfb)).filter(|&d| good(d, 4 + SECTOR + 2)) {
            let data = (d + 4..d + 4 + SECTOR).map(|k| at(k) as u8).collect();
            out.push((at(i + 4) as u8, at(i + 5) as u8, at(i + 6) as u8, data));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        assert_eq!(field_crc(&[A1, A1, A1]), 0xcdb4);
        for sectors in [9, 18] {
            let data: Vec<Vec<u8>> = (0..sectors).map(|s| (0..512).map(|i| (i * 5 + s * 77) as u8).collect()).collect();
            let mut t = encode_track(61, 1, sectors, |s| &data[s]);
            assert_eq!(t.len(), track_bytes(sectors));
            t.rotate_left(300);
            let mut got = decode_track(&t);
            got.sort_by_key(|s| s.2);
            assert_eq!(got.len(), sectors);
            for (i, s) in got.iter().enumerate() {
                assert_eq!((s.0, s.1, s.2 as usize), (61, 1, i + 1));
                assert_eq!(s.3, data[i]);
            }
        }
    }
}
