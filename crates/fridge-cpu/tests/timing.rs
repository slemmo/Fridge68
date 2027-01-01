//! How many clocks loops take, once they are in the instruction cache.
//!
//! The first loop is the one that Linux times at its start (BogoMIPS), so there
//! are numbers of real machines for it, collected in the BogoMips mini-Howto:
//! 3.80 on an SE/30, 4.88 on a IIsi and 22.11 on a Quadra 950. Without the time
//! that interrupts take, 8 clocks on the 68030 give 3.92 and 5.0, and 3 clocks
//! on the 68040 give 22.2.
//!
//! The rest follows from Motorola's manuals. The 68882 overlaps the last clocks
//! of an instruction with the first of the next: FADD takes 53 clocks, less 14. A
//! processor that has to wait asks every 10 clocks.
//! On the 68040 an FADD that needs the last result waits for all three stages, 7
//! clocks, and otherwise for the longest one, 3.

use fridge_cpu::m68030::Cpu;
use fridge_cpu::{Bus32, BusError};

/// Memory, the time, and the clocks of a bus cycle.
struct Ram(Vec<u8>, u64, u64);
impl Bus32 for Ram {
    fn read(&mut self, a: u32, n: u32, _: u8) -> Result<u32, BusError> {
        self.1 += self.2;
        Ok(self.cached_read(a, n))
    }
    fn write(&mut self, a: u32, n: u32, _: u8, v: u32) -> Result<(), BusError> {
        self.1 += self.2;
        self.cached_write(a, n, v);
        Ok(())
    }
    fn cached_read(&mut self, a: u32, n: u32) -> u32 {
        (0..n).fold(0, |v, i| v << 8 | self.0[(a + i) as usize & 0xffff] as u32)
    }
    fn cached_write(&mut self, a: u32, n: u32, v: u32) {
        for i in 0..n {
            self.0[(a + i) as usize & 0xffff] = (v >> (8 * (n - 1 - i))) as u8;
        }
    }
    fn cacheable(&self, _: u32) -> bool {
        true
    }
    fn idle(&mut self, clocks: u32) {
        self.1 += clocks as u64;
    }
    fn now(&self) -> u64 {
        self.1
    }
    fn ipl(&mut self) -> u8 {
        0
    }
}

/// Clocks for one round of `body` and a DBRA, or of `body` alone if it loops.
fn round<const G: u32>(body: &[u16], loops: bool) -> f64 {
    round_with::<G>(body, loops, if G == 40 { 0x8000_8000 } else { 0x101 }, 3)
}
fn round_with<const G: u32>(body: &[u16], loops: bool, cacr: u32, cycle: u64) -> f64 {
    let mut b = Ram(vec![0; 0x10000], 0, cycle);
    b.cached_write(0, 4, 0x8000);
    b.cached_write(4, 4, 0x1000);
    let mut code = body.to_vec();
    if !loops {
        code.extend([0x51cf, (-2 * body.len() as i32 - 2) as u16]); // dbra d7
    }
    for (i, w) in code.iter().enumerate() {
        b.cached_write(0x1000 + 2 * i as u32, 2, *w as u32);
    }
    b.cached_write(0x2000, 2, 0x4e75); // rts
    let mut c = Cpu::<G>::new();
    c.reset(&mut b);
    c.cacr = cacr;
    c.d = [0x7fff_ffff, 3, 5, 7, 9, 11, 13, 0xffff];
    c.fpu.fp = [fridge_cpu::float80::X::from_i32(1); 8];
    b.cached_write(0x4000, 4, 0x3fff_0000);
    b.cached_write(0x4004, 4, 0x8000_0000);
    c.a[0] = 0x4000;
    c.a[1] = 0x5000;
    c.a[2] = 0x2000;
    let mut starts = Vec::new();
    while starts.len() < 80 {
        if c.pc == 0x1000 {
            starts.push(b.1);
            c.a[0] = 0x4000;
            c.a[1] = 0x5000;
        }
        c.step(&mut b);
    }
    (starts[79] - starts[15]) as f64 / 64.0
}

#[test]
fn loops() {
    for (name, code, own, clocks_030, clocks_040) in [
        ("subq.l d0; bne (BogoMIPS)", &[0x5380u16, 0x66fc][..], true, 8.0, 3.0),
        ("dbra", &[], false, 6.0, 3.0),
        ("move.l d0,d1", &[0x2200], false, 8.0, 4.0),
        ("4 x move.l d0,d1", &[0x2200, 0x2200, 0x2200, 0x2200], false, 14.0, 7.0),
        ("add.l d1,d2 x4", &[0xd481, 0xd481, 0xd481, 0xd481], false, 14.0, 7.0),
        ("move.l (a0),d1", &[0x2210], false, 10.0, 4.0),
        ("move.l (a0)+,(a1)+", &[0x22d8], false, 12.0, 5.0),
        ("move.l d0,(a1)", &[0x2280], false, 8.0, 4.0),
        ("jsr (a2) + rts", &[0x4e92], false, 31.0, 11.0),
        ("mulu.w d1,d2", &[0xc4c1], false, 34.0, 17.0),
        ("muls.w d1,d2", &[0xc5c1], false, 34.0, 19.0),
        ("divu.w d1,d3", &[0x7607, 0x86c1], false, 52.0, 31.0),
        ("lsl.l #1,d2", &[0xe38a], false, 10.0, 5.0),
        ("lsl.l #8,d2", &[0xe18a], false, 10.0, 5.0),
        ("lsl.l d1,d2", &[0xe3aa], false, 12.0, 6.0),
        ("lea 4(a0),a3", &[0x47e8, 4], false, 10.0, 5.0),
        ("tst.b (a0); bne not taken", &[0x4a10, 0x6602, 0x4e71], false, 16.0, 6.0),
        ("btst #3,d2", &[0x0802, 3], false, 10.0, 4.0),
        ("movem.l (a0),d1-d4", &[0x4cd0, 0x1e], false, 32.0, 10.0),
        (
            "fadd.x fp0,fp1, one after the other",
            &[0xf200, 0x00a2, 0xf200, 0x00a2, 0xf200, 0x00a2, 0xf200, 0x00a2],
            false,
            188.0,
            28.0,
        ),
        ("fadd.x fp0 to fp1-4", &[0xf200, 0x00a2, 0xf200, 0x0122, 0xf200, 0x01a2, 0xf200, 0x0222], false, 188.0, 15.0),
        ("fmul.x fp0,fp1", &[0xf200, 0x00a3], false, 64.0, 9.0),
        ("fadd.s (a0),fp1", &[0xf210, 0x44a2], false, 43.0, 7.0),
        ("fadd.x (a0),fp1", &[0xf210, 0x48a2], false, 39.0, 8.0),
        ("fmove.x fp1,(a1)", &[0xf211, 0x6880], false, 57.0, 13.0),
        (
            "fdiv.x fp0,fp1; 9 x move.l",
            &[0xf200, 0x00a0, 0x2200, 0x2200, 0x2200, 0x2200, 0x2200, 0x2200, 0x2200, 0x2200, 0x2200],
            false,
            92.0,
            41.0,
        ),
        ("move.l a0,a3; move.l (a3),d1", &[0x2648, 0x2213], false, 12.0, 7.0),
        ("move.l a0,a3; another; move.l (a3),d1", &[0x2648, 0x2400, 0x2213], false, 14.0, 7.0),
        ("lea (a0),a3; move.l (a3),d1", &[0x47d0, 0x2213], false, 14.0, 5.0),
        ("move.l 4(a0),4(a1)", &[0x2368, 4, 4], false, 12.0, 5.0),
        ("move.l (a0,d1.l),d2", &[0x2430, 0x1800], false, 14.0, 7.0),
        ("swap; ext", &[0x4842, 0x48c2], false, 14.0, 6.0),
    ] {
        assert_eq!((round::<30>(code, own), round::<40>(code, own)), (clocks_030, clocks_040), "{name}");
    }
}

/// Without the cache. A jump waits for the bus; straight code is fetched beside
/// the work.
#[test]
fn outside_the_cache() {
    let time = |body: &[u16]| round_with::<30>(body, false, 0, 3);
    assert_eq!(time(&[]), 9.0);
    assert_eq!(time(&[0x2200, 0x2200, 0x2200, 0x2200]), 17.0);
    assert_eq!(time(&[0x6002, 0x4e71, 0x6002, 0x4e71]), 27.0);
}

/// Four of a kind without the caches and without waits, less the DBRA, against the
/// "No-Cache Case" of the MC68030 User's Manual, section 11.6, which is rounded up
/// for each step and has no overlap.
#[test]
fn manual_without_caches() {
    for (name, code, manual) in [
        ("move.l d0,d1", &[0x2200u16][..], 2.0),
        ("move.l d0,(a1)", &[0x2280], 4.0),
        ("move.l (a0),d1", &[0x2210], 5.0),
        ("move.l (a0)+,(a1)+", &[0x22d8], 8.0),
        ("move.l 4(a0),d1", &[0x2228, 4], 6.0),
        ("move.l 4(a0),4(a1)", &[0x2368, 4, 4], 9.0),
        ("move.l $4000.l,d1", &[0x2239, 0, 0x4000], 7.0),
        ("move.l d0,$5000.l", &[0x23c0, 0, 0x5000], 7.0),
        ("move.w #1,d1", &[0x323c, 1], 4.0),
        ("move.l 5(a0,d1.w),d2", &[0x2430, 0x1005], 8.0),
        ("add.l d1,(a1)", &[0xd391], 7.0),
        ("addi.w #1,4(a1)", &[0x0669, 1, 4], 9.0),
        ("cmpi.w #1,(a0)", &[0x0c50, 1], 6.0),
        ("btst #1,4(a0)", &[0x0828, 1, 4], 9.0),
        ("lea 4(a0),a3", &[0x47e8, 4], 4.0),
        ("pea 4(a0)", &[0x4868, 4], 6.0),
        ("bra to the next", &[0x6000, 2], 8.0),
        ("bsr to the next", &[0x6100, 2], 9.0),
        ("jmp 2(pc)", &[0x4efa, 2], 10.0),
        ("link a6,#-4; unlk a6", &[0x4e56, 0xfffc, 0x4e5e], 10.0),
        ("movem.l (a0),d1-d4", &[0x4cd0, 0x1e], 26.0),
        ("movem.l d1-d4,(a1)", &[0x48d1, 0x1e], 14.0),
        ("lsl.l #1,d2", &[0xe38a], 4.0),
        ("asl.l #1,d2", &[0xe382], 6.0),
        ("clr.w (a1)", &[0x4251], 6.0),
    ] {
        let got = (round_with::<30>(&code.repeat(4), false, 0, 2) - round_with::<30>(&[], false, 0, 2)) / 4.0;
        assert!((manual - 2.0..=manual + 1.0).contains(&got), "{name}: {got}, manual {manual}");
    }
}

/// The MC68020 User's Manual, section 8: its worked examples with the cache, and
/// "cache case" times of single instructions. A NOP
/// after each keeps them from overlapping.
#[test]
fn manual_of_the_68020() {
    let time = |code: &[u16], cacr, cycle| {
        round_with::<20>(&code.repeat(4), false, cacr, cycle) / 4.0 - round_with::<20>(&[], false, cacr, cycle) / 4.0
    };
    // The examples start after something without a write, here a NOP.
    let example = [0x4e71, 0x22c4, 0xda84, 0x2511, 0xdc85, 0x4e71];
    assert_eq!((time(&example, 1, 3), time(&example, 1, 4)), (12.0 + 4.0, 13.0 + 4.0));
    let mut wrong = Vec::new();
    for (name, code, clocks) in [
        ("move.l d0,d1", &[0x2200u16][..], 2.0),
        ("move.l (a0),d1", &[0x2210], 6.0),
        ("move.l (a0)+,(a1)+", &[0x22d8], 7.0),
        ("move.l 4(a0),4(a1)", &[0x2368, 4, 4], 8.0),
        ("move.l $4000.l,d1", &[0x2239, 0, 0x4000], 6.0),
        ("move.l #1,$5000.l", &[0x23fc, 0, 1, 0, 0x5000], 10.0),
        ("move.w 5(a0,d1.w),d2", &[0x3430, 0x1005], 9.0),
        ("move.l 5(a0,d1.w),d2, long form", &[0x2430, 0x1120, 5], 9.0),
        ("move.l ([5,a0,d1.w],8),d2", &[0x2430, 0x1122, 5, 8], 18.0),
        ("add.l (a0),d2", &[0xd490], 6.0),
        ("add.l d1,(a1)", &[0xd391], 8.0),
        ("addi.l #1,d2", &[0x0682, 0, 1], 6.0),
        ("lsl.l #8,d2", &[0xe18a], 4.0),
        ("asl.l #1,d2", &[0xe382], 8.0),
        ("mulu.w d1,d2", &[0xc4c1], 27.0),
        ("divs.l d1,d2", &[0x4c41, 0x2802], 92.0),
        ("bra to the next", &[0x6000, 2], 6.0),
        ("bne.b not taken; tst", &[0x4a80, 0x6602, 0x4e71], 2.0 + 6.0),
        ("jmp 2(pc)", &[0x4efa, 2], 8.0),
        ("lea 4(a0),a3", &[0x47e8, 4], 4.0),
        ("pea 4(a0)", &[0x4868, 4], 7.0),
        ("link a6,#-4; unlk a6", &[0x4e56, 0xfffc, 0x4e5e], 5.0 + 6.0 - 1.0),
        ("movem.l (a0),d1-d4", &[0x4cd0, 0x1e], 2.0 + 8.0 + 16.0),
        ("movem.l d1-d4,(a1)", &[0x48d1, 0x1e], 2.0 + 4.0 + 12.0),
        ("btst #1,4(a0)", &[0x0828, 1, 4], 9.0),
        ("bfextu (a0){4:8},d1", &[0xe9d0, 0x1108], 15.0),
    ] {
        let ours = time(&[code, &[0x4e71]].concat(), 1, 3) - 2.0;
        if ours != clocks {
            wrong.push(format!("{name}: {ours}, not {clocks}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    // Without the cache: its first two examples, which differ in where they start.
    println!("{} {}", time(&example, 0, 3), time(&[&example[..], &[0x4e71]].concat(), 0, 3));
}

/// The MC68881, MC68881/MC68882 User's Manual, table 8-2: a row of instructions
/// takes the sum, and other ones can run beside the end of it.
#[test]
fn manual_of_the_68881() {
    let time = |code: &[u16]| round_with::<20>(code, false, 1, 3) - round_with::<20>(&[], false, 1, 3);
    let (fadd, fmul, fnop) = ([0xf200, 0x0422], [0xf200, 0x0423], [0xf280, 0]);
    // The fetch of the first word, which the cache saves, takes 3 of the clocks.
    for (name, code, clocks) in [
        ("fadd.x x2", &[fadd, fadd, fnop].concat()[..], 48.0 * 2.0 + 18.0),
        ("fmul.x x2", &[fmul, fmul, fnop].concat(), 68.0 * 2.0 + 18.0),
        ("fadd.s (a0)", &[&[0xf210, 0x4422], &fnop[..]].concat(), 69.0 + 2.0 + 18.0),
        ("fmove.x fp0,(a1)", &[&[0xf211, 0x6800], &fnop[..]].concat(), 69.0 + 2.0 + 18.0),
        // 30 clocks are free, and 15 x 2 fit in.
        ("fadd.x + 15 x move.l d0,d3", &[&fadd[..], &[0x2600; 15], &fnop].concat(), 48.0 + 18.0),
    ] {
        assert_eq!(time(code), clocks, "{name}");
    }
}
