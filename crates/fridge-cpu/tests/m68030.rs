//! Runs the 68030 with a 68882, and the 68040, against github.com/pappadf/m68k-test (MIT).
//! `scripts/get-vectors.sh` fetches it, or set FRIDGE_M68K_TEST to a checkout.
//! FRIDGE_ONLY=add picks files whose names start with that.

use fridge_cpu::float80::X;
use fridge_cpu::m68030::Cpu;
use fridge_cpu::{Bus32, BusError, M68030};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Just enough JSON for the vector files.
#[derive(Debug, Clone)]
enum J {
    S(String),
    A(Vec<J>),
    O(BTreeMap<String, J>),
    Other,
}
fn parse(b: &[u8], i: &mut usize) -> J {
    let skip = |i: &mut usize| {
        while matches!(b[*i], b' ' | b'\n' | b',' | b':') {
            *i += 1
        }
    };
    skip(i);
    match b[*i] {
        b'"' => {
            let start = *i + 1;
            *i = start;
            while b[*i] != b'"' {
                *i += if b[*i] == b'\\' { 2 } else { 1 };
            }
            *i += 1;
            J::S(String::from_utf8_lossy(&b[start..*i - 1]).into_owned())
        }
        b'[' => {
            *i += 1;
            let mut v = Vec::new();
            loop {
                skip(i);
                if b[*i] == b']' {
                    *i += 1;
                    return J::A(v);
                }
                v.push(parse(b, i));
            }
        }
        b'{' => {
            *i += 1;
            let mut v = BTreeMap::new();
            loop {
                skip(i);
                if b[*i] == b'}' {
                    *i += 1;
                    return J::O(v);
                }
                let J::S(k) = parse(b, i) else { panic!() };
                v.insert(k, parse(b, i));
            }
        }
        _ => {
            while !matches!(b[*i], b',' | b'}' | b']' | b'\n') {
                *i += 1;
            }
            J::Other
        }
    }
}
impl J {
    fn get(&self, k: &str) -> Option<&J> {
        match self {
            J::O(m) => m.get(k),
            _ => None,
        }
    }
    fn str(&self) -> &str {
        match self {
            J::S(s) => s,
            _ => panic!("not a string"),
        }
    }
    fn hex(&self) -> u128 {
        u128::from_str_radix(self.str().trim_start_matches("0x"), 16).unwrap()
    }
    fn list(&self) -> &[J] {
        match self {
            J::A(v) => v,
            _ => &[],
        }
    }
}
fn bytes(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

struct Ram(Vec<u8>, u64, u32);
impl Bus32 for Ram {
    fn read(&mut self, a: u32, n: u32, _: u8) -> Result<u32, BusError> {
        assert!((a & 3) + n <= 4);
        self.1 += 3;
        Ok((0..n).fold(0, |v, i| v << 8 | self.0[(a + i) as usize & 0xffff] as u32))
    }
    fn write(&mut self, a: u32, n: u32, _: u8, v: u32) -> Result<(), BusError> {
        assert!((a & 3) + n <= 4);
        self.1 += 3;
        for i in 0..n {
            self.0[(a + i) as usize & 0xffff] = (v >> (8 * (n - 1 - i))) as u8;
        }
        Ok(())
    }
    fn cacheable(&self, _: u32) -> bool {
        true
    }
    fn idle(&mut self, n: u32) {
        self.1 += n as u64;
    }
    fn now(&self) -> u64 {
        self.1
    }
    fn ipl(&mut self) -> u8 {
        0
    }
    fn reset_devices(&mut self) {
        self.2 += 1;
    }
}

/// All state by the names the vectors use.
fn state<const G: u32>(c: &Cpu<G>, bus: &Ram) -> BTreeMap<String, u128> {
    let mut m = BTreeMap::new();
    let mut put = |k: &str, v: u128| m.insert(k.to_string(), v);
    put("pc", c.pc as u128);
    let sr = c.sr() as u128;
    for (k, sh, n) in [
        ("t", 14, 3),
        ("s", 13, 1),
        ("m", 12, 1),
        ("i", 8, 7),
        ("x", 4, 1),
        ("n", 3, 1),
        ("z", 2, 1),
        ("v", 1, 1),
        ("c", 0, 1),
    ] {
        put(&format!("sr.{k}"), sr >> sh & n);
    }
    for i in 0..8 {
        put(&format!("d{i}"), c.d[i] as u128);
        let x = c.fpu.fp[i];
        put(&format!("fp{i}"), (x.se as u128) << 64 | x.m as u128);
        if i < 7 {
            put(&format!("a{i}"), c.a[i] as u128);
        }
    }
    let sp = c.stack_pointers();
    for (k, v) in [
        ("usp", sp[0]),
        ("isp", sp[1]),
        ("msp", sp[2]),
        ("vbr", c.vbr),
        ("cacr", c.cacr),
        ("caar", c.caar),
        ("sfc", c.sfc as u32),
        ("dfc", c.dfc as u32),
        ("fpcr", c.fpu.fpcr),
        ("fpsr", c.fpu.fpsr),
        ("fpiar", c.fpu.fpiar),
        ("pstate", if c.is_halted() { 2 } else { c.is_stopped() as u32 }),
        ("rsto", bus.2),
    ] {
        put(k, v as u128);
    }
    m
}
/// Turn a state object of a vector into flat names. Memory is left out.
fn flat(j: &J) -> BTreeMap<String, u128> {
    let J::O(m) = j else { panic!() };
    let mut out = BTreeMap::new();
    for (k, v) in m {
        match v {
            J::O(inner) => {
                let dot = if k == "sr" { "." } else { "" };
                out.extend(inner.iter().map(|(i, v)| (format!("{k}{dot}{i}"), v.hex())));
            }
            J::S(_) => _ = out.insert(k.clone(), v.hex()),
            _ => {}
        }
    }
    out
}

#[test]
fn m68030_vectors() {
    vectors::<30>("68030");
}
/// The 68020 has no vectors of its own. Apart from a few instructions it does the
/// same as the 68030.
#[test]
fn m68020_vectors() {
    vectors::<20>("68030");
}
#[test]
fn m68040_vectors() {
    vectors::<40>("68040");
}
/// Memory management, and the frames of the 68882.
const ONLY_68030: [&str; 6] = ["pflush", "pload", "pmove", "ptest", "fsave", "frestore"];
fn vectors<const G: u32>(chip: &str) {
    let root = std::env::var("FRIDGE_M68K_TEST")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../vectors/m68k-test"));
    let Ok(dir) = std::fs::read_dir(root.join("vectors/smoke").join(chip)) else {
        eprintln!("no vectors in {root:?}, skipping");
        return;
    };
    let only = std::env::var("FRIDGE_ONLY").unwrap_or_default();
    let mut seed = 0x1234_5678_9abc_def1u64;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let (mut passed, mut failed) = (0, 0);
    let mut files: Vec<_> = dir.map(|e| e.unwrap().path()).collect();
    files.sort();
    for file in files {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        if !name.starts_with(&only) || G == 20 && ONLY_68030.iter().any(|n| name.starts_with(n)) {
            continue;
        }
        let text = std::process::Command::new("gzip").arg("-dc").arg(&file).output().unwrap().stdout;
        let all = parse(&text, &mut 0);
        'vector: for v in all.get("vectors").unwrap().list() {
            // Everything a vector does not mention is random, so that touching
            // it is noticed.
            for _ in 0..8 {
                let mut c = Cpu::<G>::new();
                c.fpu.leave_to_software = true;
                let init = v.get("initial").unwrap();
                let set = flat(init);
                let get = |k: &str, d: u64| set.get(k).copied().unwrap_or(d as u128) as u32;
                let sr = get("sr.t", 0) << 14
                    | get("sr.s", 1) << 13
                    | get("sr.m", 0) << 12
                    | get("sr.i", 7) << 8
                    | get("sr.x", random() & 1) << 4
                    | get("sr.n", random() & 1) << 3
                    | get("sr.z", random() & 1) << 2
                    | get("sr.v", random() & 1) << 1
                    | get("sr.c", random() & 1);
                for i in 0..8 {
                    c.d[i] = get(&format!("d{i}"), random());
                    if i < 7 {
                        c.a[i] = get(&format!("a{i}"), random());
                    }
                    let x = set.get(&format!("fp{i}")).copied().unwrap_or((random() as u128) << 64 | random() as u128);
                    c.fpu.fp[i] = X { se: (x >> 64) as u16, m: x as u64 };
                }
                c.set_sr(sr as u16);
                c.set_stack_pointers([get("usp", random()), get("isp", random()), get("msp", random())]);
                (c.vbr, c.caar, c.cacr) = (get("vbr", 0), get("caar", 0), get("cacr", 0));
                (c.sfc, c.dfc) = (get("sfc", random() & 7) as u8, get("dfc", random() & 7) as u8);
                c.fpu.fpcr = get("fpcr", random() & 0xfff0);
                c.fpu.fpsr = get("fpsr", random() & 0x0fff_fff8);
                c.fpu.fpiar = get("fpiar", random());
                let mut bus = Ram((0..0x10000).map(|_| random() as u8).collect(), 0, 0);
                let put = |ram: &mut Vec<u8>, j: Option<&J>| {
                    for m in j.map_or(&[][..], J::list) {
                        let a = m.get("addr").unwrap().hex() as usize;
                        let b = bytes(m.get("bytes").unwrap().str());
                        ram[a..a + b.len()].copy_from_slice(&b);
                    }
                };
                put(&mut bus.0, init.get("mem"));
                let pc = get("pc", 0);
                let code = bytes(v.get("opcode").unwrap().str());
                bus.0[pc as usize..pc as usize + code.len()].copy_from_slice(&code);
                c.set_pc(pc);

                let mut want = state(&c, &bus);
                let mut want_ram = bus.0.clone();
                want.extend(flat(v.get("final").unwrap()));
                put(&mut want_ram, v.get("final").unwrap().get("mem"));
                c.step(&mut bus);
                let mut got = state(&c, &bus);
                for u in v.get("undefined").unwrap().list() {
                    if let Some(m) = u.str().strip_prefix("mem:0x") {
                        let (a, n) = m.split_once('+').unwrap();
                        let a = usize::from_str_radix(a, 16).unwrap();
                        for i in a..a + n.parse::<usize>().unwrap() {
                            bus.0[i] = want_ram[i];
                        }
                    } else {
                        got.remove(u.str());
                        want.remove(u.str());
                    }
                }
                let mut bad: Vec<String> = want
                    .iter()
                    .filter(|(k, v)| got.get(*k) != Some(v))
                    .map(|(k, v)| format!("{k} is {:x?}, not {v:x}", got.get(k)))
                    .collect();
                bad.extend(
                    (0..0x10000)
                        .filter(|&i| bus.0[i] != want_ram[i])
                        .take(12)
                        .map(|i| format!("[{i:x}] is {:02x}, not {:02x}", bus.0[i], want_ram[i])),
                );
                if !bad.is_empty() {
                    failed += 1;
                    if failed < 400 {
                        println!("{} ({}):", v.get("name").unwrap().str(), v.get("asm").unwrap().str());
                        println!("    {}", bad.join("; "));
                    }
                    continue 'vector;
                }
            }
            passed += 1;
        }
    }
    println!("{passed} passed, {failed} failed");
    assert_eq!(failed, 0, "{chip}");
}

/// Pages of 4 KB, two levels. Page 5 is missing until the bus error handler
/// maps it; every instruction that touches it must then finish correctly, and
/// nothing may happen twice.
/// The frame of a 68LC040 tells the software where the operand is and where to
/// go on.
#[test]
fn m68lc040_leaves_floating_point_to_software() {
    let mut ram = vec![0u8; 0x10000];
    ram[..8].copy_from_slice(&[0, 0, 0xf0, 0, 0, 0, 0x10, 0]);
    ram[0x2c..0x30].copy_from_slice(&0x2000u32.to_be_bytes());
    // (code, length, operand)
    for (code, length, operand) in [
        (&[0xf280u16, 0][..], 4, 0),          // fnop
        (&[0xf200, 0x0400], 4, 0),            // fmove.x fp1,fp0
        (&[0xf228, 0x5400, 0x10], 6, 0x5010), // fmove.d 16(a0),fp0
        (&[0xf218, 0x4800], 4, 0x5000),       // fmove.x (a0)+,fp0
        (&[0xf23c, 0x4400, 1, 2], 8, 0x1004), // fmove.s #,fp0
        (&[0xf2c0, 0, 0x20], 6, 0),           // fbf.l
    ] {
        for (i, w) in code.iter().enumerate() {
            ram[0x1000 + 2 * i..][..2].copy_from_slice(&w.to_be_bytes());
        }
        let mut bus = Ram(ram.clone(), 0, 0);
        let mut c = Cpu::<40>::new();
        c.fpu.present = false;
        c.reset(&mut bus);
        c.a[0] = 0x5000;
        c.step(&mut bus);
        assert_eq!((c.pc, c.a[7], c.a[0]), (0x2000, 0xeff0, 0x5000), "{code:x?}");
        let long = |a: usize| u32::from_be_bytes(bus.0[a..a + 4].try_into().unwrap());
        assert_eq!((long(0xeff2), long(0xeff6) & 0xffff_0000), (0x1000 + length, 0x402c_0000), "{code:x?}");
        assert_eq!((long(0xeff8), long(0xeffc)), (operand, 0x1000), "{code:x?}");
    }
}
/// The IIsi's ROM reads a register of the 68882 with MOVES. Without one that is a
/// bus error.
#[test]
fn m68882_can_be_missed() {
    for present in [true, false] {
        let mut bus = Ram(vec![0; 0x10000], 0, 0);
        bus.write(0, 4, 0, 0x8000).unwrap();
        bus.write(4, 4, 0, 0x1000).unwrap();
        bus.write(8, 4, 0, 0x2000).unwrap();
        // moveq #7,d1; movec d1,sfc; moves.w $22000,d1
        for (i, w) in [0x7207, 0x4e7b, 0x1000, 0x0e79, 0x1000, 0x0002, 0x2000].into_iter().enumerate() {
            bus.write(0x1000 + 2 * i as u32, 2, 0, w).unwrap();
        }
        let mut c = Cpu::<30>::new();
        c.fpu.present = present;
        c.reset(&mut bus);
        for _ in 0..3 {
            c.step(&mut bus);
        }
        assert_eq!(c.pc, if present { 0x100e } else { 0x2000 });
    }
}

#[test]
fn restarts_after_page_faults() {
    let mut ram = vec![0u8; 0x10000];
    let mut long = |a: usize, v: u32| ram[a..a + 4].copy_from_slice(&v.to_be_bytes());
    long(0, 0xf000); // stack
    long(4, 0x1000);
    long(8, 0x1800); // bus error
                     // TC: enable, 4 KB pages, skip 8 bits, then 12 and 0: one table is enough.
    long(0x900, 0x80c8_c000);
    long(0x908, 0x7fff_0002); // CRP
    long(0x90c, 0x3000);
    for i in 0..16 {
        long(0x3000 + 4 * i, if i == 5 { 0 } else { (i as u32) << 12 | 1 });
    }
    for i in 0..8 {
        long(0x4ff0 + 4 * i, 0x1111_1111 * (i as u32 + 1));
    }
    let code: &[u16] = &[
        0xf038, 0x4c00, 0x0908, // pmove $908.w,crp
        0xf038, 0x4000, 0x0900, // pmove $900.w,tc
        0x41f8, 0x4ff8, // lea $4ff8.w,a0
        0x43f8, 0x6000, // lea $6000.w,a1
        0x22d8, // move.l (a0)+,(a1)+
        0x22d8, // move.l (a0)+,(a1)+
        0x22d8, // move.l (a0)+,(a1)+   faults reading $5000
        0x42b8, 0x3014, // clr.l $3014.w      unmap page 5 again
        0xf000, 0x2400, // pflusha
        0x4cf8, 0x0fff, 0x4ff0, // movem.l $4ff0.w,d0-d7/a0-a3
        0x42b8, 0x3014, 0xf000, 0x2400, // unmap
        0x47f8, 0x4ffe, // lea $4ffe.w,a3
        0x26c0, // move.l d0,(a3)+     crosses into page 5
        0x42b8, 0x3014, 0xf000, 0x2400, // unmap
        0x5278, 0x5000, // addq.w #1,$5000.w   read, then write
        0x4e72, 0x2700, // stop
    ];
    for (i, w) in code.iter().enumerate() {
        ram[0x1000 + 2 * i..][..2].copy_from_slice(&w.to_be_bytes());
    }
    // addq.w #1,$800.w; move.l #$5001,$3014.w; rte
    for (i, w) in [0x5278u16, 0x0800, 0x21fc, 0, 0x5001, 0x3014, 0x4e73].iter().enumerate() {
        ram[0x1800 + 2 * i..][..2].copy_from_slice(&w.to_be_bytes());
    }
    let mut bus = Ram(ram, 0, 0);
    let mut c = M68030::new();
    c.reset(&mut bus);
    for _ in 0..200 {
        c.step(&mut bus);
    }
    assert!(c.is_stopped() && c.pc == 0x1000 + 2 * code.len() as u32, "stopped at {:x}", c.pc);
    let long = |a: usize| u32::from_be_bytes(bus.0[a..a + 4].try_into().unwrap());
    assert_eq!([long(0x6000), long(0x6004), long(0x6008), long(0x600c)], [0x3333_3333, 0x4444_4444, 0x5555_5555, 0]);
    assert_eq!(c.d, std::array::from_fn(|i| 0x1111_1111 * (i as u32 + 1)));
    assert_eq!(c.a[..4], [long(0x5010), 0, 0, 0x5002]);
    assert_eq!(bus.0[0x4ffe..0x5000], [0x11; 2]);
    assert_eq!(long(0x5000), 0x1112_5555);
    assert_eq!(&bus.0[0x800..0x802], &[0, 4]);
}

/// What tells a 68020 from a 68030: no memory management, a cache of 64 long words,
/// and other bits in its control register.
#[test]
fn m68020_differs() {
    let run = |code: &[u16], steps: usize| {
        let mut ram = vec![0u8; 0x10000];
        ram[..8].copy_from_slice(&[0, 0, 0xf0, 0, 0, 0, 0x10, 0]);
        ram[0x08..0x0c].copy_from_slice(&0x1800u32.to_be_bytes());
        ram[0x2c..0x30].copy_from_slice(&0x2000u32.to_be_bytes());
        for (i, w) in code.iter().enumerate() {
            ram[0x1000 + 2 * i..][..2].copy_from_slice(&w.to_be_bytes());
        }
        let mut bus = Ram(ram, 0, 0);
        let mut c = Cpu::<20>::new();
        c.reset(&mut bus);
        (0..steps).for_each(|_| c.step(&mut bus));
        (c, bus)
    };
    // pflusha; nothing answers as coprocessor 0
    assert_eq!(run(&[0xf000, 0x2400], 1).0.pc, 0x2000);
    // move.l #-1,d0; movec d0,cacr; movec cacr,d1: only two bits can be read
    let (c, _) = run(&[0x70ff, 0x4e7b, 0x0002, 0x4e7a, 0x1002], 3);
    assert_eq!(c.d[1], 3);
    // moveq #7,d0; movec d0,sfc; moves.w (a0),d1 with A0 = $20000 and $22000: only
    // the floating-point unit is there
    for (low, pc) in [(0, 0x1800), (0x2000, 0x1010)] {
        let code = [0x7007, 0x4e7b, 0, 0x41f9, 2, low, 0x0e50, 0x1000];
        assert_eq!(run(&code, 4).0.pc, pc);
    }
    // The cache keeps an instruction that memory no longer has, until it is emptied:
    // moveq #1,d0; movec d0,cacr; moveq #5,d2; move.w #$7406,$1006.w; bra back
    let code = [0x7001, 0x4e7b, 2, 0x7405, 0x31fc, 0x7406, 0x1006, 0x60f6];
    assert_eq!(run(&code, 6).0.d[2], 5);
    // The same with moveq #9,d0, which empties it each time.
    let code = [0x7009, 0x4e7b, 2, 0x7405, 0x31fc, 0x7406, 0x1006, 0x60f0];
    assert_eq!(run(&code, 9).0.d[2], 6);
    // movea.w #$1234,a2; callm #4,$1040.w; the module gets its data in A2 and its
    // arguments above a frame of 24 bytes; rtm a2 undoes that, and drops the arguments
    let mut code = vec![0u16; 0x34];
    code[..5].copy_from_slice(&[0x347c, 0x1234, 0x06f8, 4, 0x1040]);
    code[0x20..0x26].copy_from_slice(&[0, 0, 0, 0x1060, 0, 0x5678]);
    code[0x30..0x32].copy_from_slice(&[0xa000, 0x06ca]);
    let (c, bus) = run(&code, 2);
    assert_eq!((c.pc, c.a[2], c.a[7]), (0x1062, 0x5678, 0xf000 - 24));
    assert_eq!(bus.0[0xf000 - 12..0xf000], [0, 0, 0x10, 0x0a, 0, 0, 0x12, 0x34, 0, 0, 0xf0, 0]);
    let (c, _) = run(&code, 3);
    assert_eq!((c.pc, c.a[2], c.a[7]), (0x100a, 0x1234, 0xf004));
}

/// The same on the 68040, with copy-back caches on, and MOVE16.
#[test]
fn m68040_restarts_after_page_faults() {
    let mut ram = vec![0u8; 0x10000];
    let mut long = |a: usize, v: u32| ram[a..a + 4].copy_from_slice(&v.to_be_bytes());
    long(0, 0xf000);
    long(4, 0x1000);
    long(8, 0x1800);
    long(0x2000, 0x2202); // root
    long(0x2200, 0x3002); // pointers
    for i in 0..16 {
        long(0x3000 + 4 * i, if i == 5 { 0 } else { (i as u32) << 12 | 0x21 });
    }
    for i in 0..8 {
        long(0x4ff0 + 4 * i, 0x1111_1111 * (i as u32 + 1));
    }
    let code: &[u16] = &[
        0x203c, 0x8000, 0x8000, 0x4e7b, 0x0002, // cacr
        0x203c, 0, 0x2000, 0x4e7b, 0x0807, // srp
        0x203c, 0, 0x8000, 0x4e7b, 0x0003, // tc
        0x41f8, 0x4ff8, 0x43f8, 0x6000, // lea $4ff8.w,a0; lea $6000.w,a1
        0x22d8, 0x22d8, 0x22d8, // move.l (a0)+,(a1)+ three times
        0x42b8, 0x3014, 0xf518, // clr.l $3014.w; pflusha
        0x4cf8, 0x0fff, 0x4ff0, // movem.l $4ff0.w,d0-d7/a0-a3
        0x42b8, 0x3014, 0xf518, 0x47f8, 0x4ffe, // lea $4ffe.w,a3
        0x26c0, // move.l d0,(a3)+
        0x42b8, 0x3014, 0xf518, 0x5278, 0x5000, // addq.w #1,$5000.w
        0x42b8, 0x3014, 0xf518, 0x41f8, 0x4ff4, 0x43f8, 0x5023, // lea $4ff4.w,a0; lea $5023.w,a1
        0xf620, 0x9000, // move16 (a0)+,(a1)+
        0x4e72, 0x2700,
    ];
    for (i, w) in code.iter().enumerate() {
        ram[0x1000 + 2 * i..][..2].copy_from_slice(&w.to_be_bytes());
    }
    for (i, w) in [0x5278u16, 0x0800, 0x21fc, 0, 0x5021, 0x3014, 0x4e73].iter().enumerate() {
        ram[0x1800 + 2 * i..][..2].copy_from_slice(&w.to_be_bytes());
    }
    let mut bus = Ram(ram, 0, 0);
    let mut c = Cpu::<40>::new();
    c.reset(&mut bus);
    for _ in 0..200 {
        c.step(&mut bus);
    }
    assert!(c.is_stopped() && c.pc == 0x1000 + 2 * code.len() as u32, "stopped at {:x}", c.pc);
    let long = |a: usize| u32::from_be_bytes(bus.0[a..a + 4].try_into().unwrap());
    assert_eq!([long(0x6000), long(0x6004), long(0x6008), long(0x600c)], [0x3333_3333, 0x4444_4444, 0x5555_5555, 0]);
    assert_eq!(c.d, std::array::from_fn(|i| 0x1111_1111 * (i as u32 + 1)));
    assert_eq!((c.a[0], c.a[1], c.a[3]), (0x5004, 0x5033, 0x5002));
    assert_eq!(long(0x5000), 0x1112_5555);
    for i in 0..4 {
        assert_eq!(long(0x5020 + 4 * i), long(0x4ff0 + 4 * i));
    }
    assert_eq!(&bus.0[0x800..0x802], &[0, 5]);
    // Used and modified are marked in the tables.
    assert_eq!((long(0x2000), long(0x3014), long(0x3010)), (0x220a, 0x5039, 0x4039));
}
