//! Apple 3.5-inch GCR: turning sectors into the bits on a track and back.
use fridge_cpu::state;

pub const SECTOR: usize = 512;
pub const TAG: usize = 12;
/// One bit cell is 16 clocks of the 7.8336 MHz clock, about 2.04 us.
pub const BIT_CLOCKS: u64 = 16;

const CODE: [u8; 64] = [
    0x96, 0x97, 0x9a, 0x9b, 0x9d, 0x9e, 0x9f, 0xa6, 0xa7, 0xab, 0xac, 0xad, 0xae, 0xaf, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6,
    0xb7, 0xb9, 0xba, 0xbb, 0xbc, 0xbd, 0xbe, 0xbf, 0xcb, 0xcd, 0xce, 0xcf, 0xd3, 0xd6, 0xd7, 0xd9, 0xda, 0xdb, 0xdc,
    0xdd, 0xde, 0xdf, 0xe5, 0xe6, 0xe7, 0xe9, 0xea, 0xeb, 0xec, 0xed, 0xee, 0xef, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7,
    0xf9, 0xfa, 0xfb, 0xfc, 0xfd, 0xfe, 0xff,
];
/// Five self-sync groups: 10-bit cells that let a reader find byte boundaries.
const SYNC: [u8; 5] = [0xff, 0x3f, 0xcf, 0xf3, 0xfc];

fn decode_table() -> [u8; 256] {
    let mut t = [0xff; 256];
    for (i, &c) in CODE.iter().enumerate() {
        t[c as usize] = i as u8;
    }
    t
}

pub fn sectors_on(track: usize) -> usize {
    12 - (track / 16).min(4)
}
/// Bits in one revolution; the drive turns slower on outer tracks.
pub fn track_bits(track: usize) -> usize {
    [74558, 68476, 62237, 55954, 49790][(track / 16).min(4)]
}

/// The three rolling checksums shared by both directions.
#[derive(Default)]
struct Sums {
    a: u32,
    b: u32,
    c: u32,
}
impl Sums {
    fn rotate(&mut self) {
        self.c = (self.c & 0xff) << 1;
        if self.c & 0x100 != 0 {
            self.c += 1;
        }
    }
    fn add_a(&mut self, v: u8) {
        self.a += v as u32;
        if self.c & 0x100 != 0 {
            self.a += 1;
            self.c &= 0xff;
        }
    }
    fn add_b(&mut self, v: u8) {
        self.b += v as u32;
        if self.a > 0xff {
            self.b += 1;
            self.a &= 0xff;
        }
    }
    fn add_c(&mut self, v: u8) {
        self.c += v as u32;
        if self.b > 0xff {
            self.c += 1;
            self.b &= 0xff;
        }
    }
}

fn high_bits(a: u8, b: u8, c: u8) -> u8 {
    (a & 0xc0) >> 2 | (b & 0xc0) >> 4 | (c & 0xc0) >> 6
}

pub struct Sector<'a> {
    pub track: usize,
    pub side: usize,
    pub number: usize,
    /// The format byte: $22 for double-sided, $02 for single-sided disks.
    pub format: u8,
    pub tag: &'a [u8],
    pub data: &'a [u8],
}

/// What follows the mark of a sector's data, in 6-bit values: the number of the
/// sector, tags and data, and the checksum.
pub fn body_code(number: usize, tag: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(704);
    out.push(number as u8);
    let mut sums = Sums::default();
    let mut bytes = tag.iter().chain(data).copied();
    while let Some(a) = bytes.next() {
        let b = bytes.next().unwrap();
        sums.rotate();
        sums.add_a(a);
        let a = a ^ sums.c as u8;
        sums.add_b(b);
        let b = b ^ sums.a as u8;
        // 524 bytes do not divide by three: the last group has no C.
        let c = bytes.next().map(|c| {
            sums.add_c(c);
            c ^ sums.b as u8
        });
        out.extend([high_bits(a, b, c.unwrap_or(0)), a & 63, b & 63]);
        out.extend(c.map(|c| c & 63));
    }
    let (a, b, c) = (sums.a as u8, sums.b as u8, sums.c as u8);
    out.extend([high_bits(a, b, c), a & 63, b & 63, c & 63]);
    out
}

fn put_sector(out: &mut Vec<u8>, s: &Sector) {
    let gcr = |v: u8| CODE[v as usize & 63];
    let track = s.track as u8 & 0x3f;
    let side = (s.side as u8) << 5 | (s.track >> 6) as u8;
    let sector = s.number as u8;
    out.extend([0xd5, 0xaa, 0x96]);
    out.extend([track, sector, side, s.format, track ^ sector ^ side ^ s.format].map(gcr));
    out.extend([0xde, 0xaa, 0xff]);
    out.extend(SYNC);
    out.push(0xff);

    out.extend([0xd5, 0xaa, 0xad]);
    out.extend(body_code(s.number, s.tag, s.data).into_iter().map(gcr));
    out.extend([0xde, 0xaa, 0xff]);
}

/// Lay out a whole track, 2:1 interleaved, as packed bits.
/// `get` returns (tag, data) for a sector number.
pub fn encode_track<'a>(
    track: usize,
    side: usize,
    format: u8,
    mut get: impl FnMut(usize) -> (&'a [u8], &'a [u8]),
) -> Track {
    let n = sectors_on(track);
    let bits = track_bits(track);
    let mut body = Vec::with_capacity(n * 740);
    let mut parts = Vec::new();
    for i in 0..n {
        let number = if i % 2 == 0 { i / 2 } else { n.div_ceil(2) + i / 2 };
        let (tag, data) = get(number);
        let start = body.len();
        put_sector(&mut body, &Sector { track, side, number, format, tag, data });
        parts.push(start..body.len());
    }
    let gap = (bits / 8 - body.len()) / n / SYNC.len();
    let mut out = Track::blank(bits);
    let mut at = 0;
    for p in parts {
        for _ in 0..gap {
            SYNC.iter().for_each(|&b| out.put_byte(&mut at, b));
        }
        out.put_byte(&mut at, 0xff);
        body[p].iter().for_each(|&b| out.put_byte(&mut at, b));
    }
    while at + 40 <= bits {
        SYNC.iter().for_each(|&b| out.put_byte(&mut at, b));
    }
    while at < bits {
        out.set(at, true);
        at += 1;
    }
    out
}

/// Raw bits of one side of one track, a closed loop.
#[derive(Clone, Debug, Default)]
pub struct Track {
    words: Vec<u8>,
    pub len: usize,
}
impl Track {
    pub fn blank(len: usize) -> Self {
        Self { words: vec![0; len.div_ceil(8)], len }
    }
    #[inline]
    pub fn get(&self, i: usize) -> bool {
        self.words[i >> 3] << (i & 7) & 0x80 != 0
    }
    #[inline]
    pub fn set(&mut self, i: usize, v: bool) {
        let m = 0x80 >> (i & 7);
        if v {
            self.words[i >> 3] |= m
        } else {
            self.words[i >> 3] &= !m
        }
    }
    pub fn put_byte(&mut self, at: &mut usize, b: u8) {
        for k in (0..8).rev() {
            self.set(*at % self.len, b >> k & 1 != 0);
            *at += 1;
        }
    }

    /// Find every readable sector.
    pub fn decode(&self) -> Vec<Decoded> {
        // Read twice around so that a sector across the seam is seen whole.
        let mut bytes = Vec::with_capacity(self.len / 4);
        let mut shift = 0u8;
        for i in 0..self.len * 2 {
            shift = shift << 1 | self.get(i % self.len) as u8;
            if shift & 0x80 != 0 {
                bytes.push(shift);
                shift = 0;
            }
        }
        let table = decode_table();
        let mut found: Vec<Decoded> = vec![];
        let mut header = None;
        let mut i = 0;
        while i + 3 < bytes.len() {
            match bytes[i..i + 3] {
                [0xd5, 0xaa, 0x96] if i + 8 <= bytes.len() => {
                    let h: Vec<u8> = bytes[i + 3..i + 8].iter().map(|&b| table[b as usize]).collect();
                    header = (h.iter().all(|&v| v < 64) && h[0] ^ h[1] ^ h[2] ^ h[3] == h[4])
                        .then(|| ((h[0] | (h[2] & 1) << 6) as usize, (h[2] >> 5) as usize, h[1] as usize, h[3]));
                    i += 8;
                }
                [0xd5, 0xaa, 0xad] => {
                    if let (Some((track, side, number, format)), true) = (header.take(), i + 4 + 703 <= bytes.len()) {
                        if !found.iter().any(|s| s.number == number) {
                            if let Some(body) = decode_body(&table, &bytes[i + 4..i + 4 + 703]) {
                                found.push(Decoded { track, side, number, format, body });
                            }
                        }
                    }
                    i += 3;
                }
                _ => i += 1,
            }
        }
        found
    }
}

pub struct Decoded {
    pub track: usize,
    pub side: usize,
    pub number: usize,
    pub format: u8,
    /// 12 tag bytes, then 512 data bytes.
    pub body: Vec<u8>,
}

fn decode_body(table: &[u8; 256], code: &[u8]) -> Option<Vec<u8>> {
    let n: Vec<u8> = code.iter().map(|&c| table[c as usize]).collect();
    read_code(&n)
}
/// Tags and data from 703 6-bit values, if the checksum is right.
pub fn read_code(n: &[u8]) -> Option<Vec<u8>> {
    if n.len() < 703 || n.iter().any(|&v| v > 63) {
        return None;
    }
    let mut out = Vec::with_capacity(SECTOR + TAG + 1);
    let mut sums = Sums::default();
    for g in n[..699].chunks(4) {
        let a = g[1] | g[0] << 2 & 0xc0;
        let b = g[2] | g[0] << 4 & 0xc0;
        sums.rotate();
        let a = a ^ sums.c as u8;
        sums.add_a(a);
        let b = b ^ sums.a as u8;
        sums.add_b(b);
        out.extend([a, b]);
        if g.len() == 4 {
            let c = (g[3] | g[0] << 6) ^ sums.b as u8;
            sums.add_c(c);
            out.push(c);
        }
    }
    let k = &n[699..703];
    let want = [k[1] | k[0] << 2 & 0xc0, k[2] | k[0] << 4 & 0xc0, k[3] | k[0] << 6];
    (want == [sums.a as u8, sums.b as u8, sums.c as u8]).then_some(out)
}

state!(Track { words, len });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_every_zone() {
        for track in [0, 16, 40, 63, 64, 79] {
            let n = sectors_on(track);
            let data: Vec<Vec<u8>> =
                (0..n).map(|s| (0..512).map(|i| (i * 7 + s * 31 + track) as u8 ^ (i >> 3) as u8).collect()).collect();
            let tag = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
            let t = encode_track(track, 1, 0x22, |s| (&tag, &data[s]));
            let mut got = t.decode();
            got.sort_by_key(|s| s.number);
            assert_eq!(got.len(), n, "track {track}");
            for (i, s) in got.iter().enumerate() {
                assert_eq!((s.track, s.side, s.number, s.format), (track, 1, i, 0x22));
                assert_eq!(s.body[..12], tag);
                assert_eq!(s.body[12..], data[i][..]);
            }
        }
    }
}
