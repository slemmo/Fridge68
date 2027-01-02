use super::*;

/// Memory and nothing else.
pub struct Flat {
    pub mem: Vec<u8>,
    pub now: u64,
    pub irq: bool,
}
impl PpcBus for Flat {
    fn memory(&mut self) -> &mut [u8] {
        &mut self.mem
    }
    fn page(&self, a: u32) -> Page {
        if (a as usize) < self.mem.len() {
            Page::Ram(a & !0xfff)
        } else {
            Page::Device
        }
    }
    fn read(&mut self, a: u32, _: u32) -> u32 {
        a
    }
    fn write(&mut self, _: u32, _: u32, _: u32) {}
    fn take_moved(&mut self) -> bool {
        false
    }
    fn now(&self) -> u64 {
        self.now
    }
    fn pass(&mut self, clocks: u64) {
        self.now += clocks;
    }
    fn free(&self, until: u64) -> u64 {
        until.saturating_sub(self.now).max(1)
    }
    fn line_time(&self, _: bool, _: bool) -> u64 {
        20
    }
    fn single_time(&self, _: bool, _: bool) -> u64 {
        10
    }
    fn interrupt(&self) -> bool {
        self.irq
    }
    fn ticks(&self) -> u64 {
        self.now / 8
    }
    fn tick_at(&self, t: u64) -> u64 {
        t * 8
    }
}
impl Flat {
    fn put(&mut self, a: u32, words: &[u32]) {
        for (i, w) in words.iter().enumerate() {
            self.mem[a as usize + 4 * i..][..4].copy_from_slice(&w.to_be_bytes());
        }
    }
    fn get(&self, a: u32) -> u32 {
        u32::from_be_bytes(self.mem[a as usize..][..4].try_into().unwrap())
    }
}
fn start(kind: Kind) -> (Ppc, Flat) {
    let mut c = Ppc::new(kind);
    c.set_msr(msr::FP);
    c.pc = 0x1000;
    (c, Flat { mem: vec![0; 1 << 20], now: 0, irq: false })
}
fn one(c: &mut Ppc, b: &mut Flat, op: u32) {
    c.pc = 0x1000;
    b.put(0x1000, &[op]);
    c.line = u32::MAX;
    c.step(b);
}

/// Results from elsewhere, if they are at hand: lines of
/// `opcode gpr3..gpr8 cr xer fpscr fpr3..6 : gpr3..gpr8 cr xer fpscr fpr3..6`.
#[test]
fn vectors() {
    let Ok(path) = std::env::var("PPC_VECTORS") else { return };
    let text = std::fs::read_to_string(path).unwrap();
    let (mut n, mut bad) = (0, std::collections::BTreeMap::new());
    for line in text.lines() {
        let v: Vec<u64> =
            line.split([' ', ':']).filter(|s| !s.is_empty()).map(|h| u64::from_str_radix(h, 16).unwrap()).collect();
        let op = v[0] as u32;
        let (mut c, mut b) = start(Kind::P604);
        let (before, after) = v[1..].split_at(13);
        (0..6).for_each(|i| c.gpr[3 + i] = before[i] as u32);
        (c.cr, c.xer, c.fpscr) = (before[6] as u32, before[7] as u32, before[8] as u32);
        c.sum_up();
        (0..4).for_each(|i| c.fpr[3 + i] = before[9 + i]);
        one(&mut c, &mut b, op);
        let mut got: Vec<u64> = (0..6).map(|i| c.gpr[3 + i] as u64).collect();
        got.extend([c.cr as u64, c.xer as u64, c.status() as u64]);
        got.extend((0..4).map(|i| c.fpr[3 + i]));
        n += 1;
        // What the books leave open, and what qemu 8.2 gets wrong: FR, the class of tiny singles, NaNs of
        // single operations, the unused half of an integer result, and the sign of a rounding that is negated.
        let (major, x) = (op >> 26, op >> 1 & 0x3ff);
        let directed = before[8] & 2 != 0;
        let negated = matches!(major, 59 | 63) && matches!(x & 31, 30 | 31);
        let soft = major == 63 && x == 38 && matches!(op >> 21 & 31, 3..=12 | 21..=23);
        if negated && directed
            || soft
            || major == 31 && matches!(x & 0x1ff, 459 | 491) && matches!(before[2], 0 | 0xffff_ffff)
        {
            continue;
        }
        let invalid_product = after[8] & (float::VXIMZ as u64) != 0;
        let mask = |v: &[u64]| {
            let mut v = v.to_vec();
            v[8] &= !(float::FR as u64 | 0x804);
            if major == 59 || major == 63 && matches!(x, 12 | 32) {
                v[8] &= !0x1_0000;
            }
            if major == 59 && v[9] >> 52 & 0x7ff == 0x7ff && v[9] << 12 != 0 {
                v[9] &= !0x1fff_ffff;
            }
            if major == 63 && matches!(x, 14 | 15) {
                v[9] &= 0xffff_ffff;
                v[8] &= !0x1_f000;
            }
            if invalid_product {
                v[8] &= !(float::VXSNAN as u64);
            }
            v
        };
        if mask(&got) != mask(after) || c.pc != 0x1004 {
            let e = bad.entry((op >> 26, op >> 1 & 0x3ff, op & 1)).or_insert((0, String::new()));
            e.0 += 1;
            e.1 = format!("{op:08x}\n  from {before:x?}\n  got  {got:x?}\n  want {after:x?}");
        }
    }
    for ((a, x, rc), (k, s)) in &bad {
        println!("{a} {x} {rc}: {k} wrong, {s}");
    }
    assert!(bad.is_empty() && n > 0, "{} kinds of {n}", bad.len());
}

#[test]
fn power_instructions() {
    let (mut c, mut b) = start(Kind::P601);
    let op = |d: u32, a: u32, r: u32, x: u32| 31 << 26 | d << 21 | a << 16 | r << 11 | x << 1;
    (c.gpr[4], c.gpr[5]) = (0x8000_0001, 4);
    one(&mut c, &mut b, op(4, 3, 5, 153)); // sle
    assert_eq!((c.gpr[3], c.sprs[0]), (0x10, 0x18));
    one(&mut c, &mut b, op(4, 3, 5, 665)); // sre
    assert_eq!((c.gpr[3], c.sprs[0]), (0x0800_0000, 0x1800_0000));
    c.sprs[0] = 0xffff_ffff;
    one(&mut c, &mut b, op(4, 3, 5, 729)); // sreq
    assert_eq!((c.gpr[3], c.sprs[0]), (0xf800_0000, 0x1800_0000));
    one(&mut c, &mut b, op(4, 3, 5, 920)); // sraq
    assert_eq!((c.gpr[3], c.xer & xer::CA), (0xf800_0000, xer::CA));
    (c.gpr[6], c.gpr[7]) = (0xffff_fffe, 3);
    one(&mut c, &mut b, op(3, 6, 7, 107)); // mul
    assert_eq!((c.gpr[3], c.sprs[0]), (0xffff_ffff, 0xffff_fffa));
    c.gpr[6] = 0xffff_ffff;
    one(&mut c, &mut b, op(3, 6, 7, 331)); // div
    assert_eq!((c.gpr[3], c.sprs[0]), (0xffff_fffe, 0));
    (c.gpr[6], c.gpr[7]) = (4, 9);
    one(&mut c, &mut b, op(6, 3, 7, 29)); // maskg
    assert_eq!(c.gpr[3], 0x0fc0_0000);
    c.gpr[6] = (-5i32) as u32;
    one(&mut c, &mut b, op(3, 6, 0, 360)); // abs
    assert_eq!(c.gpr[3], 5);
    one(&mut c, &mut b, op(3, 6, 7, 264)); // doz
    assert_eq!(c.gpr[3], 14);
    // Only the 601 has them.
    let (mut c, mut b) = start(Kind::P604);
    one(&mut c, &mut b, op(4, 3, 5, 153));
    assert_eq!((c.pc, c.sprs[spr::SRR0], c.sprs[spr::SRR1] & 0xf_0000), (0x700, 0x1000, why::ILLEGAL));
}

#[test]
fn pages() {
    let (mut c, mut b) = start(Kind::P601);
    // A table of 64 KB at $10000. Segment 5 is number $123.
    c.sprs[spr::SDR1] = 0x1_0000;
    c.sr[5] = 0x6000_0123;
    let hash = 0x123 ^ 0x45;
    let at = 0x1_0000 + (hash & 0x3ff) * 64 + 8;
    b.put(at, &[1 << 31 | 0x123 << 7, 0x2_0002]);
    // Code stays where it is, through a block of 128 KB.
    c.sprs[spr::BATS] = 2;
    c.sprs[spr::BATS + 1] = 0x40;
    c.set_msr(msr::FP | msr::IR | msr::DR);
    c.gpr[4] = 0x5004_5678;
    b.put(0x2_0678, &[0xcafe_f00d]);
    one(&mut c, &mut b, 32 << 26 | 3 << 21 | 4 << 16);
    assert_eq!((c.gpr[3], b.get(at + 4)), (0xcafe_f00d, 0x2_0102));
    one(&mut c, &mut b, 36 << 26 | 3 << 21 | 4 << 16 | 4);
    assert_eq!((b.get(0x2_067c), b.get(at + 4)), (0xcafe_f00d, 0x2_0182));
    // Read only now, and the old one is forgotten.
    b.put(at, &[1 << 31 | 0x123 << 7, 0x2_0003]);
    one(&mut c, &mut b, 31 << 26 | 4 << 11 | 306 << 1);
    one(&mut c, &mut b, 36 << 26 | 3 << 21 | 4 << 16);
    assert_eq!((c.pc, c.sprs[spr::DSISR], c.sprs[spr::DAR]), (0x300, 0x0a00_0000, 0x5004_5678));
    assert_eq!((c.msr, c.sprs[spr::SRR1]), (0, msr::FP | msr::IR | msr::DR));
    // Across two pages, the second missing: nothing is written.
    c.set_msr(msr::IR | msr::DR);
    b.put(at, &[1 << 31 | 0x123 << 7, 0x2_0002]);
    c.gpr[4] = 0x5004_5ffe;
    c.gpr[3] = 0x1234_5678;
    one(&mut c, &mut b, 36 << 26 | 3 << 21 | 4 << 16);
    assert_eq!((c.pc, c.sprs[spr::DSISR], b.get(0x2_0ffc)), (0x300, 0x4200_0000, 0));
}

#[test]
fn decrementer() {
    for (kind, size) in [(Kind::P601, 128), (Kind::P604, 1)] {
        let (mut c, mut b) = start(kind);
        b.put(0x1000, &[0x4800_0000]); // loops
        b.put(0x900, &[0x4800_0000]);
        c.set_msr(msr::EE);
        c.set_dec(10 * size, &b);
        while c.pc == 0x1000 {
            c.step(&mut b);
        }
        assert_eq!((c.pc & !0xff, c.sprs[spr::SRR0]), (0x900, 0x1000));
        assert!((88..200).contains(&b.now), "{}", b.now);
    }
}
